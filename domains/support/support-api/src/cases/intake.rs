//! Abertura, avaliação, escalada e contexto: o que o `assistant` chama.
//!
//! Nada daqui executa uma solução. O aceite só existe na rota do botão
//! ([`super::execution`]).

use std::collections::BTreeSet;

use saci_commerce_kit::Problem;
use saci_commerce_kit::clock::{parse_rfc3339, rfc3339};
use saci_commerce_kit::cursor::{constant_time_eq, sha256_hex};
use saci_commerce_kit::internal;
use saci_commerce_kit::problem::{invalid, not_found, problem};
use saci_commerce_kit::random::eight_digits;
use saci_commerce_kit::store::{Item, StoreError, StoreExt, WriteOp};
use saci_commerce_kit::text::{first_name, redact, redact_address};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, OffsetDateTime};

use super::draft::Draft;
use super::eligibility::{Explanation, Facts, OrderFacts, Verdict, assess, complete};
use super::record::{
    Author, CaseItem, CaseRecord, IndexEntry, Kind, META, Offer, Reason, ReceiptKind, SolutionType,
    Status, Trigger, protocol_pk, queue, queue_pk,
};
use crate::Support;
use crate::rules::local_day;

/// Escopo do HMAC que gera o código de acompanhamento.
const CLAIM_SCOPE: &str = "support-case-claim";
/// Letras e números do código, sem os que se confundem (0/O, 1/I).
const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
/// Protocolos tentados antes de desistir.
const PROTOCOL_TRIES: usize = 20;
/// Repetições de uma avaliação disputada.
const RETRIES: usize = 6;

/// A prova de posse que quem chama já conferiu.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    /// Conta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Pedido de um acesso de visitante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_order_id: Option<String>,
    /// Código de acompanhamento, conferido aqui.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_code: Option<String>,
}

impl Owner {
    /// A conta.
    #[must_use]
    pub fn account(id: &str) -> Self {
        Self {
            account_id: Some(id.to_owned()),
            ..Self::default()
        }
    }

    /// O código.
    #[must_use]
    pub fn claim(code: &str) -> Self {
        Self {
            claim_code: Some(code.to_owned()),
            ..Self::default()
        }
    }

    fn count(&self) -> usize {
        [&self.account_id, &self.guest_order_id, &self.claim_code]
            .into_iter()
            .flatten()
            .count()
    }

    /// Esta prova vale para o atendimento?
    #[must_use]
    pub fn proves(&self, case: &CaseRecord) -> bool {
        if let Some(code) = &self.claim_code {
            return case.claim_hash.as_deref().is_some_and(|hash| {
                constant_time_eq(hash.as_bytes(), claim_hash(&case.id, code).as_bytes())
            });
        }
        match (&self.account_id, &self.guest_order_id) {
            (Some(account), _) => case.account_id.as_ref() == Some(account),
            (None, Some(order)) => {
                case.account_id.is_none() && case.guest_order_id.as_ref() == Some(order)
            }
            (None, None) => false,
        }
    }
}

/// O resumo guardado: preso ao atendimento, sem caixa nem hífen.
fn claim_hash(case_id: &str, code: &str) -> String {
    let code: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    sha256_hex(format!("{case_id}#{code}").as_bytes())
}

/// Pedido de `open_case`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenCase {
    /// Escolhido por quem chama.
    pub case_id: String,
    /// Gerado pelo `assistant` quando o `support` estava fora.
    #[serde(default)]
    pub protocol: Option<String>,
    /// Conversa.
    pub conversation_id: String,
    /// Posse.
    pub owner: Owner,
    /// Assunto.
    pub kind: Kind,
    /// Pedido, se já se sabe.
    #[serde(default)]
    pub order_id: Option<String>,
    /// Configuração da Caipora.
    pub config_version: String,
    /// Diretivas da Caipora.
    pub context_version: String,
}

/// O relato.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// Assunto.
    pub kind: Kind,
    /// Motivo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    /// Pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// Venda.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sale_id: Option<String>,
    /// Peças.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<ReportItem>>,
    /// Descrição.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Fotos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_ids: Option<Vec<String>>,
    /// Não consegue enviar foto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo_unavailable: Option<bool>,
}

/// Uma peça do relato.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReportItem {
    /// Anúncio.
    pub listing_id: String,
    /// Quantidade.
    pub quantity: u32,
}

/// Pedido de `evaluate`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evaluate {
    /// Atendimento.
    pub case_id: String,
    /// Posse.
    pub owner: Owner,
    /// Relato até aqui.
    pub report: Report,
    /// Etapas contadas.
    pub steps: u32,
    /// Configuração da Caipora.
    pub config_version: String,
    /// Diretivas da Caipora.
    pub context_version: String,
}

/// Pedido de `request_human`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestHuman {
    /// O atendimento, ou um id novo.
    pub case_id: String,
    /// Como em [`OpenCase`].
    #[serde(default)]
    pub protocol: Option<String>,
    /// Conversa.
    pub conversation_id: String,
    /// Posse, quando há.
    pub owner: Owner,
    /// Por quê.
    pub trigger: Trigger,
    /// Resumo da Caipora.
    #[serde(default)]
    pub summary: Option<String>,
    /// Etapas contadas.
    pub steps: u32,
    /// Configuração da Caipora.
    pub config_version: String,
    /// Diretivas da Caipora.
    pub context_version: String,
}

/// Pedido de `case_context`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseContext {
    /// Atendimento.
    pub case_id: String,
    /// Posse.
    pub owner: Owner,
    /// A conversa nova.
    pub conversation_id: String,
}

struct Opening<'a> {
    case_id: &'a str,
    protocol: Option<&'a str>,
    conversation_id: &'a str,
    owner: &'a Owner,
    kind: Kind,
    config_version: &'a str,
    context_version: &'a str,
}

/// Tipos de id do contrato: prefixo minúsculo e corpo alfanumérico.
fn checked_id<'a>(field: &str, prefix: &str, id: &'a str) -> Result<&'a str, Problem> {
    let ok = id
        .strip_prefix(prefix)
        .and_then(|r| r.strip_prefix('_'))
        .is_some_and(|r| {
            !r.is_empty() && r.len() <= 40 && r.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    if ok {
        Ok(id)
    } else {
        Err(invalid(field, "Identificador inválido."))
    }
}

fn valid_protocol(value: &str) -> bool {
    value.len() == 17
        && value.bytes().enumerate().all(|(i, b)| {
            if i == 8 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// `aaaammdd-` e 8 dígitos (S-7).
fn format_protocol(day: Date, digits: u32) -> String {
    format!(
        "{:04}{:02}{:02}-{digits:08}",
        day.year(),
        u8::from(day.month()),
        day.day()
    )
}

/// Texto livre, mascarado e com tamanho máximo.
pub(crate) fn clean(text: &str, max: usize) -> Option<String> {
    let t = redact_address(&redact(text.trim()));
    let t: String = t.chars().take(max).collect();
    (!t.is_empty()).then_some(t)
}

impl Support {
    /// O código de acompanhamento: `7K2M-9QXR-4TBD`. Refeito do id com a chave
    /// do serviço, para a repetição devolver o mesmo sem guardá-lo.
    #[must_use]
    pub(crate) fn claim_code(&self, case_id: &str) -> String {
        let tag = self.cursors.tag(CLAIM_SCOPE, case_id);
        let mut out = String::with_capacity(14);
        for (i, pair) in tag.as_bytes().chunks(2).take(12).enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push('-');
            }
            let byte = std::str::from_utf8(pair)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .unwrap_or(0);
            out.push(char::from(ALPHABET[usize::from(byte % 32)]));
        }
        out
    }

    /// Registra um atendimento novo com protocolo único. `next` gera os dígitos.
    async fn create<F>(
        &self,
        o: &Opening<'_>,
        next: F,
        fill: impl Fn(&mut Draft) -> Result<(), Problem>,
    ) -> Result<CaseRecord, Problem>
    where
        F: Fn() -> Result<u32, Problem>,
    {
        checked_id("case_id", "cas", o.case_id)?;
        let now = self.clock.now();
        let day = local_day(now);
        let rules = self.rules.book().in_force(day);
        let mut protocol = match o.protocol {
            Some(p) if !valid_protocol(p) => {
                return Err(invalid("protocol", "Protocolo inválido."));
            }
            Some(p) => p.to_owned(),
            None => format_protocol(day, next()?),
        };
        for _ in 0..PROTOCOL_TRIES {
            // Um em cada dez números passa no dígito verificador de cartão, e a
            // máscara o apagaria das mensagens e dos eventos: sorteia outro.
            if redact(&protocol) != protocol {
                protocol = format_protocol(day, next()?);
                continue;
            }
            let at = rfc3339(now);
            let case = CaseRecord {
                id: o.case_id.to_owned(),
                protocol: protocol.clone(),
                account_id: o.owner.account_id.clone(),
                guest_order_id: o.owner.guest_order_id.clone(),
                claim_hash: o
                    .owner
                    .account_id
                    .is_none()
                    .then(|| claim_hash(o.case_id, &self.claim_code(o.case_id))),
                kind: o.kind,
                reason: None,
                status: Status::Open,
                handled_by: "caipora".into(),
                order_id: None,
                order_number: None,
                sale_id: None,
                sale_number: None,
                storefront_id: None,
                storefront_name: None,
                items: Vec::new(),
                description: None,
                evidence: Vec::new(),
                photo_unavailable: false,
                summary: None,
                steps: 0,
                opened_at: at.clone(),
                updated_at: at.clone(),
                counting_from: at.clone(),
                due_at: at.clone(),
                internal_due_at: at,
                alerted: Vec::new(),
                resolved_at: None,
                offers: Vec::new(),
                solution: None,
                human: None,
                receipts: Vec::new(),
                registered: None,
                hold_pending: false,
                remind_post_at: None,
                wake_at: None,
                events: 0,
                last_message: None,
                rules_version: rules.version.clone(),
                config_version: Some(o.config_version.to_owned()),
                context_version: Some(o.context_version.to_owned()),
                conversation_id: Some(o.conversation_id.to_owned()),
            };
            let mut d = Draft::opening(
                case,
                std::sync::Arc::clone(&rules),
                now,
                Author::Caipora,
                "Atendimento aberto.",
            )?;
            d.set_deadlines();
            d.also(WriteOp::create(Item::new(
                protocol_pk(&protocol),
                META,
                &json!({ "case_id": o.case_id }),
            )?));
            fill(&mut d)?;
            let mut opened = json!({
                "case_id": d.case.id, "kind": d.case.kind, "due_at": d.case.due_at,
                "conversation_id": o.conversation_id,
            });
            if let Some(order) = &d.case.order_id {
                opened["order_id"] = json!(order);
            }
            d.publish("support.case.opened.v1", &opened)?;
            match self.save(d).await {
                Ok(case) => return Ok(case),
                Err(StoreError::Conflict) => {
                    // Outra chamada com o mesmo id chegou antes: vale a dela.
                    if let Ok((case, _)) = self.load_case(o.case_id).await {
                        return Ok(case);
                    }
                    protocol = format_protocol(day, next()?);
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    /// A resposta de abertura: a situação e, sem conta, o código.
    async fn opened(&self, case: &CaseRecord) -> Result<Value, Problem> {
        let mut v = json!({ "case": self.state(case).await? });
        if case.account_id.is_none() {
            v["claim_code"] = json!(self.claim_code(&case.id));
        }
        Ok(v)
    }

    /// `open_case` (S-7).
    ///
    /// # Errors
    /// `validation-failed` para dúvida geral ou sem prova de posse; `not-found`
    /// para pedido ou atendimento de outra pessoa.
    pub async fn open_case(&self, r: &OpenCase) -> Result<Value, Problem> {
        if r.kind == Kind::Question {
            return Err(invalid(
                "kind",
                "Dúvida geral não abre atendimento. Use request_human.",
            ));
        }
        if r.owner.count() != 1 || r.owner.claim_code.is_some() {
            return Err(invalid("owner", "Informe a conta ou o pedido do acesso."));
        }
        match self.load_case(&r.case_id).await {
            Ok((case, _)) if r.owner.proves(&case) => return self.opened(&case).await,
            Ok(_) => return Err(not_found()),
            Err(p) if p.code == "not-found" => {}
            Err(p) => return Err(p),
        }
        // O pedido fora do ar não impede o protocolo; o de outra pessoa, sim.
        let order = match r.order_id.as_ref().or(r.owner.guest_order_id.as_ref()) {
            None => None,
            Some(id) => match self.order_for(&r.owner, id).await {
                Ok(order) => Some(order),
                Err(p) if p.status >= 500 => {
                    tracing::warn!(code = %p.code, "atendimento aberto sem os dados do pedido");
                    None
                }
                Err(p) => return Err(p),
            },
        };
        let opening = Opening {
            case_id: &r.case_id,
            protocol: r.protocol.as_deref(),
            conversation_id: &r.conversation_id,
            owner: &r.owner,
            kind: r.kind,
            config_version: &r.config_version,
            context_version: &r.context_version,
        };
        let case = self
            .create(&opening, eight_digits, |d| {
                if let Some(order) = &order {
                    complete(&mut d.case, order);
                } else {
                    d.case.order_id.clone_from(&r.order_id);
                }
                Ok(())
            })
            .await?;
        if !r.owner.proves(&case) {
            return Err(not_found());
        }
        self.opened(&case).await
    }

    /// O pedido, conferido para quem pede. Pedido de outra pessoa é `not-found`.
    async fn order_for(&self, owner: &Owner, order_id: &str) -> Result<OrderFacts, Problem> {
        #[derive(Deserialize)]
        struct Found {
            items: Vec<OrderFacts>,
        }
        let mut query = json!({ "order_id": order_id, "limit": 1 });
        match (&owner.account_id, &owner.guest_order_id) {
            (Some(account), _) => query["account_id"] = json!(account),
            (None, Some(guest)) => query["guest_order_id"] = json!(guest),
            (None, None) => return Err(not_found()),
        }
        let found: Found =
            internal::call(self.internal.as_ref(), "orders", "support_orders", &query).await?;
        found.items.into_iter().next().ok_or_else(not_found)
    }

    /// O pedido do atendimento, com a posse gravada na abertura.
    pub(crate) async fn order_of(&self, case: &CaseRecord) -> Result<OrderFacts, Problem> {
        let order = case.order_id.as_deref().ok_or_else(not_found)?;
        let owner = Owner {
            account_id: case.account_id.clone(),
            guest_order_id: case.guest_order_id.clone(),
            claim_code: None,
        };
        self.order_for(&owner, order).await
    }

    /// Estornos sem devolução já aceitos na janela, fora este atendimento. Por
    /// conta; sem conta, por pedido.
    async fn money_cases(&self, case: &CaseRecord, since: OffsetDateTime) -> Result<u32, Problem> {
        let pk = match (&case.account_id, &case.order_id) {
            (Some(account), _) => format!("CACC#{account}"),
            (None, Some(order)) => format!("CORD#{order}"),
            (None, None) => return Ok(0),
        };
        let since = rfc3339(since);
        let count = self
            .store
            .query_all(pk, String::new())
            .await?
            .iter()
            .filter_map(|i| i.parse::<IndexEntry>().ok())
            .filter(|e| e.id != case.id && e.money_at.as_ref().is_some_and(|at| *at >= since))
            .count();
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// As soluções já aceitas nesta venda, em outros atendimentos.
    async fn settled(&self, case: &CaseRecord) -> Result<Vec<SolutionType>, Problem> {
        let (Some(order), Some(sale)) = (&case.order_id, &case.sale_id) else {
            return Ok(Vec::new());
        };
        Ok(self
            .store
            .query_all(format!("CORD#{order}"), String::new())
            .await?
            .iter()
            .filter_map(|i| i.parse::<IndexEntry>().ok())
            .filter(|e| e.id != case.id && e.sale_id.as_ref() == Some(sale))
            .filter_map(|e| e.solution)
            .collect())
    }

    /// A trava do limite de estornos sem devolução, lida **antes** de contar.
    ///
    /// Devolve a escrita que entra na transação do aceite: dois aceites ao mesmo
    /// tempo, em atendimentos diferentes, disputam este item, e quem perde conta
    /// de novo. A chave leva só o resumo de quem comprou.
    pub(crate) async fn money_guard(&self, case: &CaseRecord) -> Result<Option<WriteOp>, Problem> {
        let who = match (&case.account_id, &case.order_id) {
            (Some(account), _) => account,
            (None, Some(order)) => order,
            (None, None) => return Ok(None),
        };
        let window = self
            .rules_of(case)
            .limits
            .caipora
            .money_without_return
            .window_days;
        let pk = format!("CMONEY#{}", sha256_hex(who.as_bytes()));
        let held = self.store.load::<Value>(&pk, META).await?;
        let item = Item::new(pk, META, &json!({ "case_id": case.id }))?
            .expiring(self.clock.epoch() + u64::from(window) * 86_400);
        Ok(Some(match held {
            Some((_, version)) => WriteOp::replace(item, version),
            None => WriteOp::create(item),
        }))
    }

    /// Estornos sem devolução já aceitos na janela da regra.
    pub(crate) async fn money_limit_reached(&self, case: &CaseRecord) -> Result<bool, Problem> {
        let limit = self
            .rules_of(case)
            .limits
            .caipora
            .money_without_return
            .clone();
        let since = self.clock.now() - time::Duration::days(i64::from(limit.window_days));
        Ok(self.money_cases(case, since).await? >= limit.max)
    }

    /// Cobrança em dobro: duas cobranças pagas no registro do pedido. Devolve o
    /// valor da segunda. Sem resposta do `payments`, a equipe confere.
    async fn double_charge(&self, case: &CaseRecord) -> Option<i64> {
        let order = case
            .order_id
            .as_ref()
            .filter(|_| case.kind == Kind::Billing)?;
        let found: Value = internal::call(
            self.internal.as_ref(),
            "payments",
            "payment_records",
            &json!({ "order_id": order }),
        )
        .await
        .inspect_err(|p| tracing::warn!(code = %p.code, "registro de pagamentos sem resposta"))
        .ok()?;
        let records = found["items"].as_array()?;
        // Uma cobrança já estornada não conta.
        let refunded: i64 = records
            .iter()
            .filter(|r| r["kind"] == "refund.done")
            .filter_map(|r| r["amount"]["amount"].as_i64())
            .sum();
        let mut seen = BTreeSet::new();
        let paid: Vec<i64> = records
            .iter()
            .filter(|r| {
                matches!(
                    r["kind"].as_str(),
                    Some("pix.paid" | "charge.authorized" | "charge.paid")
                )
            })
            .filter(|r| {
                r["charge_id"]
                    .as_str()
                    .is_some_and(|c| seen.insert(c.to_owned()))
            })
            .filter_map(|r| r["amount"]["amount"].as_i64())
            .collect();
        match paid.as_slice() {
            [first, second, ..] if first == second && refunded == 0 => Some(*second),
            _ => None,
        }
    }

    /// Avalia o registro como está, sem gravar. `complete` roda antes.
    pub(crate) async fn verdict(
        &self,
        case: &mut CaseRecord,
        order: &OrderFacts,
    ) -> Result<Verdict, Problem> {
        complete(case, order);
        let rules = self.rules_of(case);
        let now = self.clock.now();
        let window = time::Duration::days(i64::from(
            rules.limits.caipora.money_without_return.window_days,
        ));
        let settled = self.settled(case).await?;
        let facts = Facts {
            rules: &rules,
            opened: super::eligibility::day_of(&case.opened_at).unwrap_or_else(|| local_day(now)),
            today: local_day(now),
            money_cases: self.money_cases(case, now - window).await?,
            settled: &settled,
            double_charge: self.double_charge(case).await,
        };
        Ok(assess(case, order, &facts))
    }

    /// `evaluate` (S-4 e S-5).
    ///
    /// # Errors
    /// `not-found` sem posse ou com pedido de outra pessoa; `case-closed`
    /// encerrado; `validation-failed`.
    pub async fn evaluate(&self, r: &Evaluate) -> Result<Value, Problem> {
        if r.report.kind == Kind::Question {
            return Err(invalid("report.kind", "Dúvida geral não é avaliada."));
        }
        if r.owner.count() != 1 {
            return Err(invalid("owner", "Informe uma prova de posse."));
        }
        for _ in 0..RETRIES {
            let (mut case, version) = self.load_case(&r.case_id).await?;
            if !r.owner.proves(&case) {
                return Err(not_found());
            }
            match case.status {
                Status::Resolved => return Err(problem("case-closed")),
                Status::Executing => return self.evaluated(&case, &[], None).await,
                _ => {}
            }
            let before = case.clone();
            merge(&mut case, &r.report)?;
            case.steps = case.steps.max(r.steps);
            case.config_version = Some(r.config_version.clone());
            // Só uma pessoa decide daqui em diante: o relato novo fica para ela.
            let held = case.human.as_ref().is_some_and(|h| h.trigger.needs_team())
                || matches!(case.status, Status::InService | Status::WaitingCustomer);
            let verdict = if held {
                None
            } else if case.order_id.is_none() {
                Some(Verdict::Missing(vec!["order_id"]))
            } else {
                let order = self.order_of(&case).await?;
                Some(self.verdict(&mut case, &order).await?)
            };
            let mut d = self.draft(before, version);
            d.case = case;
            let (missing, explanation) = apply(&mut d, verdict)?;
            match self.save(d).await {
                Ok(case) => {
                    // O repasse é retido na hora (S-18). Se falhar, a varredura repete.
                    let case = if case.hold_pending {
                        self.hold(&case.id).await.unwrap_or(case)
                    } else {
                        case
                    };
                    return self.evaluated(&case, &missing, explanation).await;
                }
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    async fn evaluated(
        &self,
        case: &CaseRecord,
        missing: &[&str],
        explanation: Option<Explanation>,
    ) -> Result<Value, Problem> {
        let solutions: Vec<Value> = visible_offers(case).iter().map(Offer::public).collect();
        let mut v = json!({
            "case": self.state(case).await?, "missing": missing, "solutions": solutions,
            "escalated": matches!(case.status, Status::Escalated | Status::InService | Status::WaitingCustomer),
        });
        if let Some(e) = explanation {
            v["explanation"] = json!({ "code": e.code, "text": e.text });
        }
        Ok(v)
    }

    /// Retém o repasse: a devolução sem remessa no `orders` (S-6).
    pub(crate) async fn hold(&self, case_id: &str) -> Result<CaseRecord, Problem> {
        let (case, _) = self.load_case(case_id).await?;
        let Some(sale) = case.sale_id.as_ref().filter(|_| case.hold_pending) else {
            return Ok(case);
        };
        let body = json!({
            "resolution_id": format!("res_{}H{}", suffix(&case.id), suffix(sale)),
            "case_id": case.id, "sale_id": sale,
            "kind": if case.kind == Kind::Billing { "billing" } else { "complaint" },
            "reason": case.reason, "items": items_of(&case), "evidence": case.evidence,
        });
        let done: Result<Value, Problem> =
            internal::call(self.internal.as_ref(), "orders", "open_return", &body).await;
        match done {
            Err(p) if p.status >= 500 => {
                tracing::warn!(case = %case.id, code = %p.code, "retenção do repasse adiada");
                Err(p)
            }
            result => {
                if let Err(p) = result {
                    // Outra devolução já retém esta venda, ou ela não tem repasse.
                    tracing::info!(case = %case.id, code = %p.code, "retenção dispensada");
                }
                self.change(case_id, |d| {
                    d.case.hold_pending = false;
                    Ok(())
                })
                .await
            }
        }
    }

    /// `request_human` (S-13 e S-14).
    ///
    /// # Errors
    /// `not-found` sem posse; `case-closed` encerrado.
    pub async fn request_human(&self, r: &RequestHuman) -> Result<Value, Problem> {
        if r.owner.count() > 1 {
            return Err(invalid("owner", "Informe no máximo uma prova de posse."));
        }
        if !matches!(
            r.trigger,
            Trigger::Customer | Trigger::ModelFailure | Trigger::MaxSteps | Trigger::Assistant
        ) {
            return Err(invalid("trigger", "Motivo inválido."));
        }
        // A repetição de quem pediu sem prova nenhuma ainda não tem o código.
        let owned = |case: &CaseRecord| {
            let same_conversation = r.owner.count() == 0
                && case.account_id.is_none()
                && case.conversation_id.as_deref() == Some(&r.conversation_id);
            r.owner.proves(case) || same_conversation
        };
        match self.load_case(&r.case_id).await {
            Ok((case, _)) => {
                if !owned(&case) {
                    return Err(not_found());
                }
                let case = self.call_team(&r.case_id, r).await?;
                return self.opened(&case).await;
            }
            Err(p) if p.code == "not-found" => {}
            Err(p) => return Err(p),
        }
        if r.owner.claim_code.is_some() {
            return Err(not_found());
        }
        let opening = Opening {
            case_id: &r.case_id,
            protocol: r.protocol.as_deref(),
            conversation_id: &r.conversation_id,
            owner: &r.owner,
            kind: Kind::Question,
            config_version: &r.config_version,
            context_version: &r.context_version,
        };
        let case = self
            .create(&opening, eight_digits, |d| ask_human(d, r))
            .await?;
        // Dois pedidos ao mesmo tempo: `create` pode devolver o que entrou antes.
        if !owned(&case) {
            return Err(not_found());
        }
        self.opened(&case).await
    }

    async fn call_team(&self, id: &str, r: &RequestHuman) -> Result<CaseRecord, Problem> {
        self.change(id, |d| {
            if d.case.status == Status::Resolved {
                return Err(problem("case-closed"));
            }
            ask_human(d, r)
        })
        .await
    }

    /// `case_context`: o que já se sabe, para continuar sem repetir (S-15).
    ///
    /// # Errors
    /// `not-found` sem posse.
    pub async fn case_context(&self, r: &CaseContext) -> Result<Value, Problem> {
        let (case, _) = self.load_case(&r.case_id).await?;
        if r.owner.count() != 1 || !r.owner.proves(&case) {
            return Err(not_found());
        }
        let case = if case.conversation_id.as_deref() == Some(&r.conversation_id) {
            case
        } else {
            self.change(&r.case_id, |d| {
                d.case.conversation_id = Some(r.conversation_id.clone());
                d.case.last_message = None;
                d.note(
                    Author::Customer,
                    "Continuou o atendimento em outra conversa.",
                )
            })
            .await?
        };
        let solutions: Vec<Value> = visible_offers(&case).iter().map(Offer::public).collect();
        Ok(json!({
            "case": self.state(&case).await?, "report": report_of(&case), "solutions": solutions,
        }))
    }

    /// `case_parties`: quem avisar e o mínimo para o texto.
    pub(crate) async fn case_parties(&self, case_id: &str) -> Result<Value, Problem> {
        let (case, _) = self.load_case(case_id).await?;
        let mut v = json!({
            "case_id": case.id, "protocol": case.protocol, "kind": case.kind,
            "due_at": case.due_at, "photo_count": case.evidence.len(),
        });
        for (key, value) in [
            ("account_id", &case.account_id),
            ("storefront_id", &case.storefront_id),
            ("sale_number", &case.sale_number),
        ] {
            if let Some(value) = value {
                v[key] = json!(value);
            }
        }
        if let Some(reason) = case.reason {
            v["reason"] = json!(reason);
        }
        // O valor em disputa: o da solução aceita ou o maior oferecido.
        let amount = match &case.solution {
            Some(s) => s.offer.amount.clone(),
            None => case
                .offers
                .iter()
                .filter_map(|o| o.amount.clone())
                .max_by_key(|a| a.amount),
        };
        if let Some(amount) = amount {
            v["amount"] = json!(amount);
        }
        if let Some(account) = &case.account_id {
            let profile: Value = internal::call(
                self.internal.as_ref(),
                "identity",
                "account_profile",
                &json!({ "account_id": account }),
            )
            .await
            .unwrap_or_default();
            if let Some(name) = profile["preferred_name"]
                .as_str()
                .or_else(|| profile["name"].as_str())
            {
                v["first_name"] = json!(first_name(name));
            }
        }
        Ok(v)
    }

    /// `CaseState` do contrato interno.
    pub(crate) async fn state(&self, case: &CaseRecord) -> Result<Value, Problem> {
        let rules = self.rules_of(case);
        let mut v = json!({
            "case_id": case.id, "protocol": case.protocol, "kind": case.kind, "status": case.status,
            "due_at": case.due_at, "steps": case.steps, "max_steps": rules.max_steps,
            "receipts": case.receipts, "rules_version": case.rules_version,
        });
        if let Some(id) = &case.order_id {
            v["order_id"] = json!(id);
        }
        if let Some(number) = &case.order_number {
            v["order_number"] = json!(number);
        }
        if let Some(human) = self.human_view(case).await? {
            v["human"] = human;
        }
        Ok(v)
    }

    /// A espera pela equipe, com a posição de agora.
    pub(crate) async fn human_view(&self, case: &CaseRecord) -> Result<Option<Value>, Problem> {
        let Some(human) = &case.human else {
            return Ok(None);
        };
        let mut v = json!({
            "mode": human.mode, "message": human.message, "requested_at": human.requested_at,
        });
        if let Some(at) = &human.returns_at {
            v["returns_at"] = json!(at);
        }
        if human.mode == "queue" {
            let ahead = self
                .store
                .query_all(queue_pk(queue::TEAM), String::new())
                .await?
                .iter()
                .filter_map(|i| i.parse::<IndexEntry>().ok())
                .filter(|e| e.id != case.id && e.status != Status::InService)
                .filter(|e| {
                    e.human_at
                        .as_ref()
                        .is_some_and(|at| (at, &e.id) < (&human.requested_at, &case.id))
                })
                .count();
            let position = u32::try_from(ahead).unwrap_or(u32::MAX).saturating_add(1);
            let minutes = self.rules_of(case).service_hours.minutes_per_case;
            v["position"] = json!(position);
            v["estimated_minutes"] = json!(position.saturating_mul(minutes));
        }
        Ok(Some(v))
    }
}

/// O corpo do id, para derivar outro.
pub(crate) fn suffix(id: &str) -> &str {
    id.split_once('_').map_or(id, |(_, rest)| rest)
}

/// As peças no formato do `orders`.
pub(crate) fn items_of(case: &CaseRecord) -> Vec<Value> {
    case.items
        .iter()
        .map(|i| json!({ "listing_id": i.listing_id, "quantity": i.quantity }))
        .collect()
}

/// Os cartões só aparecem em `proposed`.
pub(crate) fn visible_offers(case: &CaseRecord) -> &[Offer] {
    if case.status == Status::Proposed {
        &case.offers
    } else {
        &[]
    }
}

fn report_of(case: &CaseRecord) -> Value {
    json!(Report {
        kind: case.kind,
        reason: case.reason,
        order_id: case.order_id.clone(),
        sale_id: case.sale_id.clone(),
        items: (!case.items.is_empty()).then(|| {
            case.items
                .iter()
                .map(|i| ReportItem {
                    listing_id: i.listing_id.clone(),
                    quantity: i.quantity,
                })
                .collect()
        }),
        description: case.description.clone(),
        upload_ids: (!case.evidence.is_empty()).then(|| case.evidence.clone()),
        photo_unavailable: case.photo_unavailable.then_some(true),
    })
}

fn ask_human(d: &mut Draft, r: &RequestHuman) -> Result<(), Problem> {
    d.case.steps = d.case.steps.max(r.steps);
    d.case.config_version = Some(r.config_version.clone());
    if let Some(summary) = r.summary.as_deref().and_then(|s| clean(s, 2_000)) {
        d.case.summary = Some(summary);
    }
    let (author, text) = match r.trigger {
        Trigger::Customer => (Author::Customer, "Pediu para falar com uma pessoa."),
        Trigger::ModelFailure => (
            Author::System,
            "Passou para a equipe: a Caipora não conseguiu responder.",
        ),
        Trigger::MaxSteps => (
            Author::System,
            "Passou para a equipe: muitas etapas sem desfecho.",
        ),
        _ => (Author::Caipora, "A Caipora chamou a equipe."),
    };
    d.escalate(r.trigger, author, text)
}

/// Junta o relato novo ao guardado. O que não veio fica como estava.
fn merge(case: &mut CaseRecord, r: &Report) -> Result<(), Problem> {
    // Motivo que pertence a outro assunto muda o assunto.
    let kind = match (r.kind, r.reason) {
        (Kind::Complaint, Some(Reason::ChangedMind)) => Kind::Withdrawal,
        (Kind::Complaint, Some(Reason::WrongCharge)) => Kind::Billing,
        (kind, _) => kind,
    };
    if kind != case.kind {
        case.kind = kind;
        // O motivo do assunto anterior não vale para o novo.
        case.reason = None;
    }
    if let Some(reason) = r.reason {
        case.reason = Some(reason);
    }
    if let Some(order) = &r.order_id
        && case.order_id.as_ref() != Some(order)
    {
        case.order_id = Some(order.clone());
        case.sale_id = None;
        case.items.clear();
    }
    if let Some(sale) = &r.sale_id
        && case.sale_id.as_ref() != Some(sale)
    {
        case.sale_id = Some(sale.clone());
        case.items.clear();
    }
    if let Some(items) = &r.items {
        if items.len() > 50 || items.iter().any(|i| i.quantity == 0) {
            return Err(invalid("report.items", "Peças inválidas."));
        }
        case.items = items
            .iter()
            .map(|i| CaseItem {
                listing_id: i.listing_id.clone(),
                title: String::new(),
                quantity: i.quantity,
            })
            .collect();
    }
    if let Some(text) = &r.description {
        if text.chars().count() > 2_000 {
            return Err(invalid("report.description", "Use até 2.000 caracteres."));
        }
        if let Some(text) = clean(text, 2_000) {
            case.description = Some(text);
        }
    }
    if let Some(uploads) = &r.upload_ids {
        if uploads.len() > 5 {
            return Err(invalid("report.upload_ids", "Use até 5 fotos."));
        }
        for id in uploads {
            checked_id("report.upload_ids", "upl", id)?;
        }
        case.evidence.clone_from(uploads);
    }
    if let Some(no_photo) = r.photo_unavailable {
        case.photo_unavailable = no_photo;
    }
    Ok(())
}

/// Mantém id e versão da solução que não mudou; muda a versão da que mudou.
pub(crate) fn number_offers(previous: &[Offer], new: Vec<Offer>) -> Vec<Offer> {
    new.into_iter()
        .map(|mut offer| {
            match previous.iter().find(|p| p.kind == offer.kind) {
                Some(p) => {
                    offer.id.clone_from(&p.id);
                    offer.version = if p.same_terms(&offer) {
                        p.version
                    } else {
                        p.version + 1
                    };
                }
                None => offer.id = saci_ids::Id::new("sol").to_string(),
            }
            offer
        })
        .collect()
}

/// Leva o resultado da avaliação ao registro.
fn apply(
    d: &mut Draft,
    verdict: Option<Verdict>,
) -> Result<(Vec<&'static str>, Option<Explanation>), Problem> {
    let mut missing = Vec::new();
    let mut explanation = None;
    // Cobrança indevida tem prazo menor, contado da abertura.
    d.set_deadlines();
    let due = super::draft::moment(&d.case.due_at);
    let decides = |d: &Draft| Explanation {
        code: "team_decides",
        text: d.rules.text("team_decides", &[("prazo", &due)]),
    };
    match verdict {
        None => explanation = Some(decides(d)),
        Some(Verdict::Missing(fields)) => {
            missing = fields;
            back_to_open(d)?;
        }
        Some(Verdict::Explain(e)) => {
            explanation = Some(e);
            back_to_open(d)?;
        }
        Some(Verdict::Offers(offers, why)) => {
            explanation = why;
            if !offers.iter().any(|o| o.kind == SolutionType::Cancellation) {
                register(d)?;
            }
            let previous = std::mem::take(&mut d.case.offers);
            let offers = number_offers(&previous, offers);
            let changed = offers != previous;
            d.case.offers = offers;
            if d.case.status != Status::Proposed {
                "caipora".clone_into(&mut d.case.handled_by);
                d.go(Status::Proposed, Author::System, "Soluções oferecidas.")?;
            } else if changed {
                d.note(Author::System, "As soluções oferecidas mudaram.")?;
            }
        }
        Some(Verdict::Team(trigger)) => {
            register(d)?;
            d.case.offers.clear();
            // A pessoa não ouve que foi negado: alguém vai decidir (S-5).
            explanation = Some(Explanation {
                code: if trigger == Trigger::AboveLimit {
                    "above_limit"
                } else {
                    "team_decides"
                },
                ..decides(d)
            });
            d.escalate(
                trigger,
                Author::System,
                "Passou para a equipe: uma pessoa decide este caso.",
            )?;
        }
    }
    // Cinco etapas sem desfecho (S-17).
    if d.case.status == Status::Open && d.case.steps >= d.rules.max_steps {
        d.escalate(
            Trigger::MaxSteps,
            Author::System,
            "Passou para a equipe: muitas etapas sem desfecho.",
        )?;
    }
    Ok((missing, explanation))
}

/// O relato mudou e as soluções de antes não valem mais.
fn back_to_open(d: &mut Draft) -> Result<(), Problem> {
    if d.case.status == Status::Proposed {
        d.go(Status::Open, Author::System, "O relato mudou.")?;
    }
    Ok(())
}

/// Registra a reclamação completa: comprovante, aviso à vitrine e repasse
/// retido. O mesmo relato não gera outro comprovante.
fn register(d: &mut Draft) -> Result<(), Problem> {
    let kind = match d.case.kind {
        Kind::Complaint => ReceiptKind::Complaint,
        Kind::Billing => ReceiptKind::Billing,
        // Cancelamento e arrependimento têm o comprovante no aceite.
        _ => return Ok(()),
    };
    let items: Vec<String> = d
        .case
        .items
        .iter()
        .map(|i| format!("{}x{}", i.listing_id, i.quantity))
        .collect();
    let mark = format!(
        "{}|{}|{}|{}",
        kind.as_str(),
        d.case.reason.map_or("", Reason::as_str),
        d.case.sale_id.as_deref().unwrap_or_default(),
        items.join(",")
    );
    if d.case.registered.as_ref() == Some(&mark) {
        return Ok(());
    }
    d.case.registered = Some(mark);
    d.case.hold_pending = d.case.sale_id.is_some();
    d.receipt(kind)?;
    d.note(
        Author::Customer,
        if kind == ReceiptKind::Billing {
            "Cobrança indevida registrada."
        } else {
            "Reclamação registrada."
        },
    )?;
    d.updated("complaint_registered")
}

/// Segundos desde a época de uma data do registro.
pub(crate) fn epoch(at: &str) -> u64 {
    parse_rfc3339(at).unwrap_or_default()
}

#[cfg(test)]
#[path = "intake_tests.rs"]
mod tests;
