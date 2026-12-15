//! Regras do atendimento em arquivo, com vigência (história 09, S-18, S-20, S-25
//! e S-26): prazos, alçadas, horário, motivos e textos regulatórios.
//!
//! O arquivo é `domains/support/config/regras.yaml`. Nenhum prazo nem alçada mora
//! no código: aqui só ficam os **limites da lei**, que a configuração não pode
//! piorar para quem compra.
//!
//! - [`RuleBook`]: as versões de um arquivo, já conferidas. Escolhe a vigente num
//!   dia e a de um atendimento aberto antes.
//! - [`RuleStore`]: o arquivo em uso. Relê do disco no máximo a cada
//!   [`RELOAD_EVERY`], sem reiniciar; arquivo inválido mantém a versão anterior.
//!
//! ```
//! use saci_support_api::rules::RuleBook;
//! let book = RuleBook::embedded()?;
//! let day = saci_commerce_kit::clock::parse_date("2026-12-15").ok_or("data")?;
//! assert!(book.in_force(day).max_steps > 0);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use saci_commerce_kit::business_days::BRASILIA;
use saci_commerce_kit::clock::parse_date;
use serde::{Deserialize, Deserializer, Serialize};
use time::{Date, OffsetDateTime, Time, Weekday};

/// O arquivo do repositório, embutido no binário (a nuvem usa este até o
/// AppConfig entrar, P-13).
const EMBEDDED: &str = include_str!("../../config/regras.yaml");

/// De quanto em quanto tempo o arquivo do disco é conferido (a S-26 pede até 60 s).
pub const RELOAD_EVERY: Duration = Duration::from_secs(5);

/// Máximo da lei para responder uma demanda comum, em horas (Decreto 11.034/2022,
/// art. 13: 7 dias corridos).
const LEGAL_COMMON_HOURS: u32 = 7 * 24;
/// Máximo para cobrança indevida, em horas (critério 6.3).
const LEGAL_BILLING_HOURS: u32 = 48;
/// Mínimo da lei para o arrependimento, em dias (CDC, art. 49).
const LEGAL_WITHDRAWAL_DAYS: u32 = 7;
/// Mínimos da lei para reclamar, em dias (CDC, art. 26).
const LEGAL_DURABLE_DAYS: u32 = 90;
const LEGAL_NON_DURABLE_DAYS: u32 = 30;

/// Por que um arquivo de regras foi recusado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesError(pub String);

impl std::fmt::Display for RulesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "regras.yaml: {}", self.0)
    }
}

impl std::error::Error for RulesError {}

fn refuse<T>(why: impl Into<String>) -> Result<T, RulesError> {
    Err(RulesError(why.into()))
}

/// Uma duração do arquivo: `7d` ou `48h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Hours(pub u32);

impl<'de> Deserialize<'de> for Hours {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        let parse = |n: &str, factor: u32| n.parse::<u32>().ok()?.checked_mul(factor);
        text.strip_suffix('d')
            .and_then(|n| parse(n, 24))
            .or_else(|| text.strip_suffix('h').and_then(|n| parse(n, 1)))
            .filter(|n| *n > 0)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom(format!("duração inválida: {text}")))
    }
}

/// Prazo de resposta de um tipo de demanda.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deadline {
    /// O prazo informado a quem compra.
    pub legal_max: Hours,
    /// O prazo de trabalho da equipe.
    pub internal: Hours,
}

/// Prazos de resposta (S-18).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deadlines {
    /// Demanda comum.
    pub common: Deadline,
    /// Cobrança indevida.
    pub billing: Deadline,
    /// Avisos à equipe, em porcentagem do prazo, em ordem crescente.
    pub alerts_percent: Vec<u8>,
}

/// Quem paga a etiqueta de volta (Q-4). Nunca quem comprou.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaidBy {
    /// A Saci.
    Saci,
    /// O artesão.
    Artisan,
}

/// Quando o estorno de uma devolução é pedido (Q-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefundTrigger {
    /// Na postagem.
    Posted,
    /// Na conferência pela vitrine.
    Received,
}

/// Arrependimento (S-4).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Withdrawal {
    /// Dias corridos depois da entrega.
    pub days: u32,
    /// Dias corridos para postar a peça (vale também para a reclamação).
    pub post_within_days: u32,
    /// Quando estornar.
    pub refund_trigger: RefundTrigger,
    /// Quem paga a etiqueta.
    pub label_paid_by: PaidBy,
}

/// Reclamação (S-5).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claims {
    /// Dias para reclamar de bem durável.
    pub durable_days: u32,
    /// Dias para reclamar de bem não durável.
    pub non_durable_days: u32,
    /// Quem paga a etiqueta.
    pub label_paid_by: PaidBy,
    /// Dias úteis (ANBIMA) que a vitrine tem para contestar com a equipe (Q-6).
    pub contest_business_days: u32,
}

/// Limite de casos com dinheiro e sem devolução.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frequency {
    /// Quantos.
    pub max: u32,
    /// Em quantos dias.
    pub window_days: u32,
}

/// Alçada da Caipora, em centavos.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaiporaLimits {
    /// Devolução com estorno, por venda.
    pub refund_with_return: i64,
    /// Reembolso parcial: porcentagem do preço da peça.
    pub partial_percent: u8,
    /// Reembolso parcial: teto.
    pub partial_max: i64,
    /// Reenvio: teto do preço da peça.
    pub replacement_max: i64,
    /// Casos com dinheiro e sem devolução, por conta.
    pub money_without_return: Frequency,
}

/// Alçada do atendente, em centavos (usada pelo Painel, em outra história).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentLimits {
    /// Devolução com estorno, por venda.
    pub refund_with_return: i64,
    /// Reembolso parcial: porcentagem do preço da peça.
    pub partial_percent: u8,
    /// Reembolso parcial: teto.
    pub partial_max: i64,
}

/// Alçadas.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// A da Caipora.
    pub caipora: CaiporaLimits,
    /// A do atendente.
    pub atendente: AgentLimits,
}

/// Dias da semana com equipe.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Days {
    /// `all`.
    Word(String),
    /// Uma lista (`mon`, `tue`, ...).
    List(Vec<String>),
}

/// Horário da equipe (S-14), sempre no horário de Brasília.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceHours {
    /// Só `America/Sao_Paulo`.
    pub timezone: String,
    /// Abre (`HH:MM`).
    pub from: String,
    /// Fecha (`HH:MM`).
    pub to: String,
    /// Dias da semana.
    pub days: Days,
    /// Datas sem equipe (`AAAA-MM-DD`).
    pub closed_dates: Vec<String>,
    /// Minutos estimados por atendimento à frente na fila.
    pub minutes_per_case: u32,
}

/// Lê `HH:MM`.
fn parse_time(text: &str) -> Option<Time> {
    let (h, m) = text.split_once(':')?;
    (h.len() == 2 && m.len() == 2)
        .then(|| Time::from_hms(h.parse().ok()?, m.parse().ok()?, 0).ok())
        .flatten()
}

/// A abreviação de um dia da semana no arquivo.
fn day_key(day: Weekday) -> &'static str {
    match day {
        Weekday::Monday => "mon",
        Weekday::Tuesday => "tue",
        Weekday::Wednesday => "wed",
        Weekday::Thursday => "thu",
        Weekday::Friday => "fri",
        Weekday::Saturday => "sat",
        Weekday::Sunday => "sun",
    }
}

impl ServiceHours {
    fn works(&self, date: Date) -> bool {
        let weekday = match &self.days {
            Days::Word(_) => true,
            Days::List(list) => list.iter().any(|d| d == day_key(date.weekday())),
        };
        weekday
            && !self
                .closed_dates
                .iter()
                .any(|d| parse_date(d) == Some(date))
    }

    /// Há equipe neste instante? Das 8h (inclusive) às 20h (exclusive), na
    /// configuração inicial.
    #[must_use]
    pub fn is_open(&self, at: OffsetDateTime) -> bool {
        let local = at.to_offset(BRASILIA);
        let (Some(from), Some(to)) = (parse_time(&self.from), parse_time(&self.to)) else {
            return false;
        };
        self.works(local.date()) && local.time() >= from && local.time() < to
    }

    /// Quando a equipe volta: agora, se está aberta, ou a próxima abertura.
    /// `None` se nenhum dos próximos 366 dias tem equipe.
    #[must_use]
    pub fn next_open(&self, at: OffsetDateTime) -> Option<OffsetDateTime> {
        if self.is_open(at) {
            return Some(at);
        }
        let local = at.to_offset(BRASILIA);
        let from = parse_time(&self.from)?;
        let mut date = local.date();
        if local.time() >= from {
            date = date.next_day()?;
        }
        for _ in 0..366 {
            if self.works(date) {
                return Some(date.with_time(from).assume_offset(BRASILIA));
            }
            date = date.next_day()?;
        }
        None
    }

    fn validate(&self) -> Result<(), RulesError> {
        if self.timezone != "America/Sao_Paulo" {
            return refuse("service_hours.timezone só aceita America/Sao_Paulo");
        }
        match (parse_time(&self.from), parse_time(&self.to)) {
            (Some(from), Some(to)) if from < to => {}
            _ => return refuse("service_hours: horário inválido"),
        }
        match &self.days {
            Days::Word(w) if w != "all" => return refuse("service_hours.days: use all ou a lista"),
            Days::List(l)
                if l.is_empty()
                    || l.iter().any(|d| {
                        !["mon", "tue", "wed", "thu", "fri", "sat", "sun"].contains(&d.as_str())
                    }) =>
            {
                return refuse("service_hours.days: dia inválido");
            }
            _ => {}
        }
        if self.closed_dates.iter().any(|d| parse_date(d).is_none()) {
            return refuse("service_hours.closed_dates: data inválida");
        }
        Ok(())
    }
}

/// Os textos que o servidor mostra, com os campos permitidos em cada um.
const TEXTS: &[(&str, &[&str])] = &[
    ("human_queue", &["prazo"]),
    ("human_priority", &["retorno", "prazo"]),
    ("withdrawal_expired", &["dias", "data"]),
    ("use_cancellation", &[]),
    ("not_delivered_yet", &["dias"]),
    ("in_production", &["dias"]),
    ("not_cancellable", &[]),
    ("not_late_yet", &["data"]),
    ("claim_expired", &["dias", "data"]),
    ("team_decides", &["prazo"]),
    ("cancellation_receipt", &[]),
    ("refund_pix", &[]),
    ("refund_debito", &[]),
    ("refund_credito", &[]),
    ("refund_after_post", &["dias"]),
    ("refund_after_receipt", &["dias"]),
    ("replacement", &[]),
];

/// Os motivos, todos obrigatórios no arquivo.
pub const REASONS: &[&str] = &[
    "changed_mind",
    "not_as_described",
    "defective",
    "not_received",
    "missing_item",
    "wrong_charge",
    "other",
];

/// Uma versão das regras.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// Identificação, gravada em cada decisão (S-27).
    pub version: String,
    /// Primeiro dia de vigência, em Brasília (`AAAA-MM-DD`).
    pub effective_from: String,
    /// Vale também para os atendimentos já abertos.
    pub applies_to_open: bool,
    /// Prazos de resposta.
    pub deadlines: Deadlines,
    /// Arrependimento.
    pub withdrawal: Withdrawal,
    /// Reclamação.
    pub claims: Claims,
    /// Alçadas.
    pub limits: Limits,
    /// Horário da equipe.
    pub service_hours: ServiceHours,
    /// Etapas até passar para a equipe (S-17).
    pub max_steps: u32,
    /// Dias para responder "Não resolveu" (S-11).
    pub reopen_days: u32,
    /// Horas de silêncio até encerrar uma dúvida (S-11).
    pub idle_question_hours: u32,
    /// Tentativas de executar uma solução aceita (S-6).
    pub execution_attempts: u32,
    /// Nome de cada motivo.
    pub reasons: BTreeMap<String, String>,
    /// Textos regulatórios e do servidor.
    pub texts: BTreeMap<String, String>,
}

impl Rules {
    fn validate(&self) -> Result<(), RulesError> {
        let v = &self.version;
        if v.trim().is_empty() {
            return refuse("versão sem nome");
        }
        if parse_date(&self.effective_from).is_none() {
            return refuse(format!("{v}: effective_from inválido"));
        }
        for (name, deadline, max) in [
            ("common", &self.deadlines.common, LEGAL_COMMON_HOURS),
            ("billing", &self.deadlines.billing, LEGAL_BILLING_HOURS),
        ] {
            if deadline.legal_max.0 > max {
                return refuse(format!(
                    "{v}: deadlines.{name}.legal_max passa do máximo da lei ({max}h)"
                ));
            }
            if deadline.internal > deadline.legal_max {
                return refuse(format!("{v}: deadlines.{name}.internal passa de legal_max"));
            }
        }
        let alerts = &self.deadlines.alerts_percent;
        if alerts.iter().any(|p| !(1..100).contains(p)) || !alerts.is_sorted_by(|a, b| a < b) {
            return refuse(format!("{v}: alerts_percent de 1 a 99, em ordem"));
        }
        if self.withdrawal.days < LEGAL_WITHDRAWAL_DAYS
            || self.claims.durable_days < LEGAL_DURABLE_DAYS
            || self.claims.non_durable_days < LEGAL_NON_DURABLE_DAYS
        {
            return refuse(format!(
                "{v}: prazo de devolução ou reclamação abaixo do CDC"
            ));
        }
        if !(1..=60).contains(&self.withdrawal.post_within_days) {
            return refuse(format!("{v}: post_within_days de 1 a 60"));
        }
        let c = &self.limits.caipora;
        let a = &self.limits.atendente;
        if [
            c.refund_with_return,
            c.partial_max,
            c.replacement_max,
            a.refund_with_return,
            a.partial_max,
        ]
        .iter()
        .any(|n| *n < 0)
            || c.partial_percent > 100
            || a.partial_percent > 100
        {
            return refuse(format!("{v}: alçada fora da faixa"));
        }
        if c.refund_with_return > a.refund_with_return || c.partial_max > a.partial_max {
            return refuse(format!("{v}: alçada da Caipora maior que a do atendente"));
        }
        if self.max_steps == 0 || self.max_steps > 5 {
            return refuse(format!("{v}: max_steps de 1 a 5 (critério 6.2)"));
        }
        if self.execution_attempts == 0 || self.idle_question_hours == 0 || self.reopen_days == 0 {
            return refuse(format!("{v}: número que não pode ser zero"));
        }
        self.service_hours.validate()?;
        if !self.reasons.keys().map(String::as_str).eq({
            let mut all = REASONS.to_vec();
            all.sort_unstable();
            all
        }) || self.reasons.values().any(|t| t.trim().is_empty())
        {
            return refuse(format!(
                "{v}: reasons precisa de todos os motivos, e só deles"
            ));
        }
        for (key, fields) in TEXTS {
            let Some(text) = self.texts.get(*key).filter(|t| !t.trim().is_empty()) else {
                return refuse(format!("{v}: falta o texto {key}"));
            };
            let left = fields
                .iter()
                .fold(text.clone(), |t, f| t.replace(&format!("{{{f}}}"), ""));
            if left.contains(['{', '}']) {
                return refuse(format!("{v}: o texto {key} usa um campo desconhecido"));
            }
        }
        if let Some(extra) = self
            .texts
            .keys()
            .find(|k| !TEXTS.iter().any(|(known, _)| known == k))
        {
            return refuse(format!("{v}: texto desconhecido {extra}"));
        }
        Ok(())
    }

    /// Um texto com os campos preenchidos.
    #[must_use]
    pub fn text(&self, key: &str, fields: &[(&str, &str)]) -> String {
        fields.iter().fold(
            self.texts.get(key).cloned().unwrap_or_default(),
            |text, (field, value)| text.replace(&format!("{{{field}}}"), value),
        )
    }

    /// O nome de um motivo.
    #[must_use]
    pub fn reason<'a>(&'a self, key: &'a str) -> &'a str {
        self.reasons.get(key).map_or(key, String::as_str)
    }

    /// O prazo de um tipo de atendimento (`billing` tem o próprio).
    #[must_use]
    pub fn deadline(&self, kind: &str) -> &Deadline {
        if kind == "billing" {
            &self.deadlines.billing
        } else {
            &self.deadlines.common
        }
    }
}

/// As versões de um arquivo, conferidas e em ordem de vigência.
#[derive(Debug, Clone)]
pub struct RuleBook {
    versions: Vec<Arc<Rules>>,
}

impl RuleBook {
    /// Lê e confere um arquivo.
    ///
    /// # Errors
    /// [`RulesError`] com o motivo: YAML inválido, campo desconhecido, prazo
    /// pior que o da lei, versão ou vigência repetida.
    pub fn parse(text: &str) -> Result<Self, RulesError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            versions: Vec<Rules>,
        }
        let mut file: File = serde_saphyr::from_str(text).map_err(|e| RulesError(e.to_string()))?;
        if file.versions.is_empty() {
            return refuse("nenhuma versão");
        }
        for rules in &file.versions {
            rules.validate()?;
        }
        // AAAA-MM-DD ordena como texto.
        file.versions
            .sort_by(|a, b| a.effective_from.cmp(&b.effective_from));
        for (i, rules) in file.versions.iter().enumerate() {
            if file.versions[..i]
                .iter()
                .any(|r| r.version == rules.version || r.effective_from == rules.effective_from)
            {
                return refuse(format!("{}: versão ou vigência repetida", rules.version));
            }
        }
        Ok(Self {
            versions: file.versions.into_iter().map(Arc::new).collect(),
        })
    }

    /// O arquivo do repositório.
    ///
    /// # Errors
    /// [`RulesError`] se ele for inválido (o teste do serviço garante que não é).
    pub fn embedded() -> Result<Self, RulesError> {
        Self::parse(EMBEDDED)
    }

    /// As mesmas versões com outro horário da equipe (simulação local de "fora
    /// do horário").
    ///
    /// # Errors
    /// [`RulesError`] com um horário inválido.
    pub fn with_service_hours(&self, hours: &ServiceHours) -> Result<Self, RulesError> {
        hours.validate()?;
        Ok(Self {
            versions: self
                .versions
                .iter()
                .map(|r| {
                    let mut rules = Rules::clone(r);
                    rules.service_hours = hours.clone();
                    Arc::new(rules)
                })
                .collect(),
        })
    }

    fn started(rules: &Rules, day: Date) -> bool {
        parse_date(&rules.effective_from).is_some_and(|from| from <= day)
    }

    /// A versão vigente num dia de Brasília. Antes da primeira vigência, vale a
    /// primeira versão: nunca há atendimento sem regra.
    #[must_use]
    pub fn in_force(&self, day: Date) -> Arc<Rules> {
        let found = self.versions.iter().rfind(|r| Self::started(r, day));
        Arc::clone(found.unwrap_or(&self.versions[0]))
    }

    /// A versão de um atendimento: a da abertura, ou a mais recente já vigente e
    /// posterior a ela com `applies_to_open`. Versão que saiu do arquivo cai na
    /// vigente.
    #[must_use]
    pub fn for_case(&self, opened_with: &str, day: Date) -> Arc<Rules> {
        let Some(at) = self.versions.iter().position(|r| r.version == opened_with) else {
            return self.in_force(day);
        };
        let newer = self.versions[at + 1..]
            .iter()
            .rfind(|r| r.applies_to_open && Self::started(r, day));
        Arc::clone(newer.unwrap_or(&self.versions[at]))
    }
}

/// O dia de Brasília de um instante.
#[must_use]
pub fn local_day(at: OffsetDateTime) -> Date {
    at.to_offset(BRASILIA).date()
}

#[derive(Debug)]
struct Watched {
    path: PathBuf,
    /// Próxima leitura permitida e o último conteúdo visto.
    seen: Mutex<(Instant, String)>,
}

/// O arquivo de regras em uso, com recarga sem reinício (S-26).
#[derive(Debug)]
pub struct RuleStore {
    current: RwLock<Arc<RuleBook>>,
    watched: Option<Watched>,
}

impl RuleStore {
    /// Um conjunto fixo (a nuvem, até a P-13, e os testes).
    #[must_use]
    pub fn fixed(book: RuleBook) -> Self {
        Self {
            current: RwLock::new(Arc::new(book)),
            watched: None,
        }
    }

    /// O arquivo embutido no binário.
    ///
    /// # Errors
    /// Como [`RuleBook::embedded`].
    pub fn embedded() -> Result<Self, RulesError> {
        RuleBook::embedded().map(Self::fixed)
    }

    /// Um arquivo do disco, relido quando muda.
    ///
    /// # Errors
    /// Arquivo ausente ou inválido já na partida: não há versão anterior a manter.
    pub fn watching(path: &Path) -> Result<Self, RulesError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| RulesError(format!("{}: {e}", path.display())))?;
        Ok(Self {
            current: RwLock::new(Arc::new(RuleBook::parse(&text)?)),
            watched: Some(Watched {
                path: path.to_owned(),
                seen: Mutex::new((Instant::now() + RELOAD_EVERY, text)),
            }),
        })
    }

    /// As regras em uso agora. Confere o disco no máximo a cada [`RELOAD_EVERY`].
    #[must_use]
    pub fn book(&self) -> Arc<RuleBook> {
        self.refresh(Instant::now());
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Troca as regras em uso. O arquivo vigiado volta a valer quando mudar.
    pub fn replace(&self, book: RuleBook) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(book);
    }

    fn refresh(&self, now: Instant) {
        let Some(watched) = &self.watched else { return };
        // Outra chamada já está conferindo: esta usa a versão em uso.
        let Ok(mut seen) = watched.seen.try_lock() else {
            return;
        };
        if now < seen.0 {
            return;
        }
        seen.0 = now + RELOAD_EVERY;
        let text = match std::fs::read_to_string(&watched.path) {
            Ok(text) if text != seen.1 => text,
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(error = %e, "regras ilegíveis: a versão anterior continua");
                return;
            }
        };
        match RuleBook::parse(&text) {
            Ok(book) => {
                *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(book);
                tracing::info!("regras do atendimento recarregadas");
            }
            Err(e) => tracing::warn!(error = %e, "regras inválidas: a versão anterior continua"),
        }
        // O conteúdo recusado também é lembrado: o aviso sai uma vez só.
        seen.1 = text;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    type Res = Result<(), Box<dyn std::error::Error>>;

    fn day(text: &str) -> Date {
        parse_date(text).unwrap_or(Date::MIN)
    }

    /// Uma segunda versão, com as trocas dadas, depois da do repositório.
    fn with_second(changes: &[(&str, &str)]) -> String {
        let first = EMBEDDED.split_once("versions:\n").map_or("", |x| x.1);
        let second = changes
            .iter()
            .fold(first.to_owned(), |t, (a, b)| t.replace(a, b));
        format!("versions:\n{first}{second}")
    }

    #[test]
    fn the_service_hours_can_be_replaced_for_a_simulation() -> Res {
        let store = RuleStore::embedded()?;
        let mut hours = store
            .book()
            .in_force(day("2026-12-15"))
            .service_hours
            .clone();
        hours.closed_dates = vec!["2026-12-15".into()];
        store.replace(store.book().with_service_hours(&hours)?);
        let noon = day("2026-12-15").midnight().assume_utc() + time::Duration::hours(15);
        assert!(
            !store
                .book()
                .in_force(day("2026-12-15"))
                .service_hours
                .is_open(noon)
        );
        hours.from = "25:00".into();
        assert!(store.book().with_service_hours(&hours).is_err());
        Ok(())
    }

    #[test]
    fn the_repository_file_is_valid() -> Res {
        let rules = RuleBook::embedded()?.in_force(day("2026-12-15"));
        assert_eq!(rules.deadline("complaint").legal_max, Hours(168));
        assert_eq!(rules.deadline("billing").legal_max, Hours(48));
        assert_eq!(rules.withdrawal.refund_trigger, RefundTrigger::Posted);
        assert_eq!(rules.reason("defective"), "Veio com defeito ou quebrada");
        assert!(
            rules
                .text("not_delivered_yet", &[("dias", "7")])
                .contains("7 dias")
        );
        Ok(())
    }

    #[test]
    fn refuses_what_the_law_forbids_and_what_is_malformed() {
        for (from, to, why) in [
            ("legal_max: 7d", "legal_max: 8d", "máximo da lei"),
            ("legal_max: 48h", "legal_max: 49h", "máximo da lei"),
            ("internal: 3d", "internal: 8d", "internal"),
            ("\n      days: 7 ", "\n      days: 6 ", "CDC"),
            ("durable_days: 90", "durable_days: 89", "CDC"),
            ("[50, 80]", "[80, 50]", "alerts_percent"),
            ("max_steps: 5", "max_steps: 6", "max_steps"),
            ("to: \"20:00\"", "to: \"07:00\"", "horário"),
            ("days: all", "days: [seg]", "dia inválido"),
            (
                "closed_dates: []",
                "closed_dates: [2027-02-30]",
                "data inválida",
            ),
            ("{retorno}", "{nome}", "campo desconhecido"),
            ("      other: Outro problema\n", "", "reasons"),
            ("America/Sao_Paulo", "America/Manaus", "timezone"),
            (
                "refund_with_return: 50000",
                "refund_with_return: 900000",
                "alçada",
            ),
            ("legal_max: 7d", "legal_max: sete", "duração"),
            ("    max_steps: 5", "    max_stepz: 5", "max_stepz"),
            (
                "effective_from: 2026-12-01",
                "effective_from: amanhã",
                "effective_from",
            ),
        ] {
            let text = EMBEDDED.replacen(from, to, 1);
            assert_ne!(text, EMBEDDED, "{from} não está no arquivo");
            let error = RuleBook::parse(&text)
                .err()
                .map(|e| e.0)
                .unwrap_or_default();
            assert!(error.contains(why), "{to}: {error}");
        }
        assert!(RuleBook::parse("versions: []").is_err());
        assert!(RuleBook::parse("").is_err());
        assert!(
            RuleBook::parse(&with_second(&[])).is_err(),
            "versão repetida"
        );
    }

    #[test]
    fn a_version_starts_on_its_day() -> Res {
        let book = RuleBook::parse(&with_second(&[
            ("version: 2026-12-15.1", "version: nova"),
            ("2026-12-01", "2026-12-16"),
            ("partial_max: 10000", "partial_max: 20000"),
        ]))?;
        assert_eq!(book.in_force(day("2026-12-15")).version, "2026-12-15.1");
        assert_eq!(book.in_force(day("2026-12-16")).version, "nova");
        assert_eq!(book.in_force(day("2020-01-01")).version, "2026-12-15.1");
        // O atendimento aberto antes fica com a versão da abertura.
        let open = book.for_case("2026-12-15.1", day("2026-12-20"));
        assert_eq!(open.limits.caipora.partial_max, 10_000);
        assert_eq!(book.for_case("sumiu", day("2026-12-20")).version, "nova");
        Ok(())
    }

    #[test]
    fn applies_to_open_reaches_open_cases_only_when_in_force() -> Res {
        let book = RuleBook::parse(&with_second(&[
            ("version: 2026-12-15.1", "version: nova"),
            ("2026-12-01", "2026-12-16"),
            ("applies_to_open: false", "applies_to_open: true"),
        ]))?;
        let version = |d| book.for_case("2026-12-15.1", day(d)).version.clone();
        assert_eq!(version("2026-12-15"), "2026-12-15.1");
        assert_eq!(version("2026-12-16"), "nova");
        Ok(())
    }

    #[test]
    fn the_day_turns_at_brasilia_midnight() -> Res {
        let at = |s| OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339);
        assert_eq!(local_day(at("2026-12-16T02:59:59Z")?), day("2026-12-15"));
        assert_eq!(local_day(at("2026-12-16T03:00:00Z")?), day("2026-12-16"));
        Ok(())
    }

    #[test]
    fn service_hours_open_and_reopen() -> Res {
        let at = |s| OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339);
        let mut hours = RuleBook::embedded()?
            .in_force(day("2026-12-15"))
            .service_hours
            .clone();
        // Domingo também tem equipe.
        assert!(hours.is_open(at("2026-12-20T08:00:00-03:00")?));
        assert!(hours.is_open(at("2026-12-20T19:59:59-03:00")?));
        assert!(!hours.is_open(at("2026-12-20T20:00:00-03:00")?));
        assert_eq!(
            hours.next_open(at("2026-12-20T23:00:00-03:00")?),
            Some(at("2026-12-21T08:00:00-03:00")?)
        );
        assert_eq!(
            hours.next_open(at("2026-12-20T03:00:00-03:00")?),
            Some(at("2026-12-20T08:00:00-03:00")?)
        );
        // Feriado configurado, e depois um fim de semana sem equipe.
        hours.closed_dates = vec!["2026-12-25".into()];
        hours.days = Days::List(
            ["mon", "tue", "wed", "thu", "fri"]
                .map(str::to_owned)
                .to_vec(),
        );
        assert!(!hours.is_open(at("2026-12-25T10:00:00-03:00")?));
        assert_eq!(
            hours.next_open(at("2026-12-25T10:00:00-03:00")?),
            Some(at("2026-12-28T08:00:00-03:00")?)
        );
        Ok(())
    }

    #[test]
    fn reloads_without_restart_and_keeps_the_last_valid() -> Res {
        let dir = std::env::temp_dir().join(format!("saci-regras-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("regras.yaml");
        std::fs::write(&path, EMBEDDED)?;
        let store = RuleStore::watching(&path)?;
        let limit = |s: &RuleStore| {
            let book = Arc::clone(&s.current.read().unwrap_or_else(PoisonError::into_inner));
            book.in_force(day("2026-12-15")).limits.caipora.partial_max
        };
        std::fs::write(
            &path,
            EMBEDDED.replace("partial_max: 10000", "partial_max: 12000"),
        )?;
        // Antes do intervalo nada muda; depois dele, sim, e bem antes dos 60 s.
        store.refresh(Instant::now());
        assert_eq!(limit(&store), 10_000);
        assert!(RELOAD_EVERY < Duration::from_secs(60));
        store.refresh(Instant::now() + RELOAD_EVERY);
        assert_eq!(limit(&store), 12_000);
        std::fs::write(&path, "versions: [quebrado")?;
        store.refresh(Instant::now() + RELOAD_EVERY * 3);
        assert_eq!(limit(&store), 12_000);
        std::fs::remove_dir_all(&dir)?;
        store.refresh(Instant::now() + RELOAD_EVERY * 9);
        assert_eq!(limit(&store), 12_000);
        assert!(RuleStore::watching(&path).is_err());
        Ok(())
    }

    /// O esquema JSON (para o editor e o CI) descreve exatamente os campos que o
    /// serviço lê.
    #[test]
    fn the_schema_matches_the_structs() -> Res {
        let schema: Value = serde_json::from_str(include_str!("../../config/regras.schema.json"))?;
        let version = &schema["properties"]["versions"]["items"];
        let rules = serde_json::to_value(&*RuleBook::embedded()?.in_force(day("2026-12-15")))?;
        fn compare(path: &str, schema: &Value, value: &Value) {
            let (Some(fields), Some(properties)) =
                (value.as_object(), schema["properties"].as_object())
            else {
                return;
            };
            let keys = |m: &serde_json::Map<String, Value>| {
                m.keys().cloned().collect::<std::collections::BTreeSet<_>>()
            };
            assert_eq!(keys(fields), keys(properties), "{path}");
            assert_eq!(schema["additionalProperties"], false, "{path}");
            assert_eq!(
                schema["required"].as_array().map(Vec::len),
                Some(fields.len()),
                "{path}: todos são obrigatórios"
            );
            for (key, value) in fields {
                compare(&format!("{path}.{key}"), &properties[key], value);
            }
        }
        compare("versions[]", version, &rules);
        Ok(())
    }
}
