//! Situações e linha do tempo (S-11).
//!
//! Toda mudança passa por um [`Draft`]: ele confere a transição, junta o evento
//! da linha do tempo, o comprovante e os índices, e o [`Support::save`] grava
//! tudo numa transação. Os itens `EVT#` e `RCP#` só são **criados** (a escrita
//! falha se já existirem). Corrigir é incluir outro.

use std::sync::Arc;

use saci_commerce_kit::Problem;
use saci_commerce_kit::business_days::BRASILIA;
use saci_commerce_kit::clock::{parse_rfc3339, rfc3339, rfc3339_epoch};
use saci_commerce_kit::events;
use saci_commerce_kit::problem::{not_found, problem};
use saci_commerce_kit::store::{Item, StoreError, StoreExt, WriteOp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, OffsetDateTime};

use super::privacy::KEEP_SECS;
use super::receipts::Receipt;
use super::record::{
    Author, CaseRecord, Human, Kind, META, ReceiptKind, ReceiptRef, SolutionType, Status, Trigger,
    case_pk,
};
use crate::Support;
use crate::rules::{Rules, local_day};

/// Repetições de uma mudança disputada.
const RETRIES: usize = 6;

/// Um evento da linha do tempo (`EVT#<data>#<seq>-<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEvent {
    /// Id (`evt_`).
    pub id: String,
    /// Quando.
    pub at: String,
    /// Quem.
    pub author: Author,
    /// Situação anterior (`null` na abertura).
    pub from: Option<Status>,
    /// Situação nova. Igual à anterior quando só registra um fato.
    pub to: Status,
    /// O que houve, sem dado pessoal.
    pub text: String,
    /// Regras em uso.
    pub rules_version: String,
    /// Configuração da Caipora em uso.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_version: Option<String>,
}

impl Status {
    /// As mudanças aceitas. O resto é 409.
    #[must_use]
    pub fn allows(self, to: Self) -> bool {
        use Status::{Escalated, Executing, InService, Open, Proposed, Resolved, WaitingCustomer};
        match self {
            Open => matches!(to, Proposed | Escalated | Resolved),
            // De volta a `open`: a pessoa recusou, ou o relato mudou.
            Proposed => matches!(to, Open | Executing | Escalated),
            // De volta a `open`: o `orders` recusou (a vitrine enviou primeiro).
            Executing => matches!(to, Resolved | Escalated | Open),
            // Quem espera a equipe pode se resolver com a Caipora (S-14).
            Escalated => matches!(to, InService | Proposed),
            InService => matches!(to, WaitingCustomer | Proposed | Resolved | Escalated),
            WaitingCustomer => matches!(to, InService | Resolved),
            Resolved => matches!(to, Escalated),
        }
    }
}

/// Uma mudança em montagem.
#[derive(Debug)]
pub(crate) struct Draft {
    /// O registro, já com as mudanças.
    pub case: CaseRecord,
    /// As regras deste atendimento.
    pub rules: Arc<Rules>,
    /// Agora.
    pub now: OffsetDateTime,
    before: Option<(CaseRecord, u64)>,
    ops: Vec<WriteOp>,
}

impl Draft {
    /// Um atendimento novo, com o evento de abertura.
    pub(crate) fn opening(
        case: CaseRecord,
        rules: Arc<Rules>,
        now: OffsetDateTime,
        author: Author,
        text: &str,
    ) -> Result<Self, Problem> {
        let mut d = Self {
            case,
            rules,
            now,
            before: None,
            ops: Vec::new(),
        };
        d.record(author, None, text)?;
        Ok(d)
    }

    /// Muda a situação e grava o evento.
    ///
    /// # Errors
    /// `invalid-state` se a transição não existe.
    pub(crate) fn go(&mut self, to: Status, author: Author, text: &str) -> Result<(), Problem> {
        let from = self.case.status;
        if !from.allows(to) {
            return Err(problem("invalid-state").with_message(format!(
                "Atendimento em {} não passa para {}.",
                from.as_str(),
                to.as_str()
            )));
        }
        self.case.status = to;
        match to {
            Status::Resolved => {
                self.case.resolved_at = Some(rfc3339(self.now));
                self.case.human = None;
            }
            Status::Escalated | Status::InService | Status::WaitingCustomer => {
                "team".clone_into(&mut self.case.handled_by);
            }
            Status::Open | Status::Proposed | Status::Executing => {}
        }
        if from == Status::Resolved {
            self.case.resolved_at = None;
        }
        self.record(author, Some(from), text)
    }

    /// Registra um fato sem mudar a situação.
    pub(crate) fn note(&mut self, author: Author, text: &str) -> Result<(), Problem> {
        self.record(author, Some(self.case.status), text)
    }

    fn record(&mut self, author: Author, from: Option<Status>, text: &str) -> Result<(), Problem> {
        let event = TimelineEvent {
            id: saci_ids::Id::new(saci_ids::prefix::EVENT).to_string(),
            at: rfc3339(self.now),
            author,
            from,
            to: self.case.status,
            text: text.to_owned(),
            rules_version: self.rules.version.clone(),
            config_version: self.case.config_version.clone(),
        };
        // A sequência mantém a ordem dos eventos do mesmo segundo.
        self.case.events += 1;
        let sk = format!("EVT#{}#{:05}-{}", event.at, self.case.events, event.id);
        self.ops.push(WriteOp::create(Item::new(
            case_pk(&self.case.id),
            sk,
            &event,
        )?));
        Ok(())
    }

    /// Emite um comprovante na mesma transação (S-8).
    pub(crate) fn receipt(&mut self, kind: ReceiptKind) -> Result<(), Problem> {
        let number = u32::try_from(self.case.receipts.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        let issued_at = rfc3339(self.now);
        let receipt = Receipt::issue(&self.case, &self.rules, kind, number, self.now);
        self.case.receipts.push(ReceiptRef {
            number,
            kind,
            issued_at,
        });
        self.ops.push(WriteOp::create(Item::new(
            case_pk(&self.case.id),
            format!("RCP#{number:04}"),
            &receipt,
        )?));
        Ok(())
    }

    /// Publica um evento na mesma transação.
    pub(crate) fn publish(&mut self, kind: &str, data: &Value) -> Result<(), Problem> {
        self.ops.push(WriteOp::Publish(events::event(
            "support",
            kind,
            &self.case.id,
            data,
        )?));
        Ok(())
    }

    /// `support.case.updated.v1`.
    pub(crate) fn updated(&mut self, change: &str) -> Result<(), Problem> {
        let data = json!({ "case_id": self.case.id, "change": change });
        self.publish("support.case.updated.v1", &data)
    }

    /// Outra escrita na mesma transação.
    pub(crate) fn also(&mut self, op: WriteOp) {
        self.ops.push(op);
    }

    /// Encerra e publica o desfecho.
    pub(crate) fn resolve(&mut self, author: Author, text: &str) -> Result<(), Problem> {
        self.go(Status::Resolved, author, text)?;
        let outcome = match self.case.solution.as_ref().map(|s| s.offer.kind) {
            Some(SolutionType::Cancellation) => "cancelled",
            Some(SolutionType::ReturnRefund | SolutionType::Refund) => "refunded",
            Some(SolutionType::PartialRefund) => "partially_refunded",
            Some(SolutionType::Replacement) => "replaced",
            None => "answered",
        };
        let mut data =
            json!({ "case_id": self.case.id, "kind": self.case.kind, "outcome": outcome });
        if let Some(order) = &self.case.order_id {
            data["order_id"] = json!(order);
        }
        self.publish("support.case.resolved.v1", &data)
    }

    /// Passa para a equipe, com o prazo já escrito (S-13 e S-14).
    ///
    /// Repetir não muda nada, a não ser que o motivo novo exija uma pessoa e o
    /// anterior não.
    pub(crate) fn escalate(
        &mut self,
        trigger: Trigger,
        author: Author,
        text: &str,
    ) -> Result<(), Problem> {
        let known = self.case.human.as_ref().map(|h| h.trigger);
        let stronger = known.is_none_or(|k| !k.needs_team() && trigger.needs_team());
        // Uma solução em andamento segue: a equipe entra sem parar a execução.
        let stays = matches!(
            self.case.status,
            Status::InService | Status::WaitingCustomer | Status::Escalated
        ) || (self.case.status == Status::Executing
            && trigger != Trigger::ExecutionFailed);
        if stays && !stronger {
            return Ok(());
        }
        let hours = &self.rules.service_hours;
        let due = moment(&self.case.due_at);
        let human = match hours
            .next_open(self.now)
            .filter(|_| !hours.is_open(self.now))
        {
            None => Human {
                mode: "queue".into(),
                message: self.rules.text("human_queue", &[("prazo", &due)]),
                requested_at: rfc3339(self.now),
                returns_at: None,
                trigger,
            },
            Some(back) => Human {
                mode: "priority".into(),
                message: self.rules.text(
                    "human_priority",
                    &[("retorno", &returning(self.now, back)), ("prazo", &due)],
                ),
                requested_at: rfc3339(self.now),
                returns_at: Some(rfc3339(back.to_offset(time::UtcOffset::UTC))),
                trigger,
            },
        };
        let urgent = human.mode == "priority"
            || self.case.kind == Kind::Billing
            || trigger == Trigger::ExecutionFailed;
        if let Some(previous) = self.case.human.as_mut() {
            // O lugar na fila é o do primeiro pedido.
            previous.trigger = trigger;
        } else {
            self.case.human = Some(human);
        }
        if stays {
            self.note(author, text)?;
        } else {
            self.go(Status::Escalated, author, text)?;
        }
        let data = json!({
            "case_id": self.case.id, "protocol": self.case.protocol, "trigger": trigger,
            "kind": self.case.kind, "priority": if urgent { "high" } else { "normal" },
            "due_at": self.case.due_at,
        });
        self.publish("support.case.escalated.v1", &data)
    }

    /// Recalcula os prazos a partir de `counting_from` e do assunto (S-18).
    pub(crate) fn set_deadlines(&mut self) {
        let from = parse_rfc3339(&self.case.counting_from).unwrap_or_default();
        let deadline = self.rules.deadline(self.case.kind.as_str());
        let after = |hours: u32| rfc3339_epoch(from + u64::from(hours) * 3_600);
        self.case.due_at = after(deadline.legal_max.0);
        self.case.internal_due_at = after(deadline.internal.0);
    }

    /// Quando a varredura precisa olhar de novo.
    fn wake_at(&self) -> Option<u64> {
        let c = &self.case;
        let mut times = Vec::new();
        if c.hold_pending {
            times.push(u64::try_from(self.now.unix_timestamp()).unwrap_or(0) + super::SWEEP_SECS);
        }
        if let Some(s) = &c.solution
            && c.status == Status::Executing
            && !s.executed
        {
            times.push(s.retry_at);
        }
        if let Some(at) = &c.remind_post_at {
            times.extend(parse_rfc3339(at));
        }
        if c.waiting_answer()
            && let Some(mark) = next_mark(c, &self.rules)
        {
            times.push(mark.1);
        }
        if idle_question(c) {
            times.extend(
                parse_rfc3339(&c.updated_at)
                    .map(|t| t + u64::from(self.rules.idle_question_hours) * 3_600),
            );
        }
        times.into_iter().min()
    }

    fn changed(&self) -> bool {
        !self.ops.is_empty()
            || self
                .before
                .as_ref()
                .is_none_or(|(before, _)| *before != self.case)
    }

    fn into_ops(mut self) -> Result<(CaseRecord, Vec<WriteOp>), StoreError> {
        self.case.updated_at = rfc3339(self.now);
        self.case.wake_at = self.wake_at();
        let pk = case_pk(&self.case.id);
        let item = Item::new(pk, META, &self.case)?;
        let keys = self.case.index_keys();
        let mut ops = vec![match &self.before {
            Some((_, version)) => WriteOp::replace(item, *version),
            None => WriteOp::create(item),
        }];
        if let Some((before, _)) = &self.before {
            for (pk, sk) in before.index_keys() {
                if !keys.contains(&(pk.clone(), sk.clone())) {
                    ops.push(WriteOp::delete(pk, sk));
                }
            }
        }
        let entry = self.case.index();
        for (pk, sk) in keys {
            ops.push(WriteOp::put(Item::new(pk, sk, &entry)?));
        }
        ops.append(&mut self.ops);
        // Tudo o que o atendimento grava tem prazo de guarda.
        let at = self.now.unix_timestamp().unsigned_abs() + KEEP_SECS;
        for op in &mut ops {
            if let WriteOp::Put { item, .. } = op {
                item.expires_at = Some(at);
            }
        }
        Ok((self.case, ops))
    }
}

/// A próxima marca do prazo ainda não avisada, e quando ela vence.
pub(crate) fn next_mark(case: &CaseRecord, rules: &Rules) -> Option<(u8, u64)> {
    let from = parse_rfc3339(&case.counting_from)?;
    let due = parse_rfc3339(&case.due_at)?;
    rules
        .deadlines
        .alerts_percent
        .iter()
        .copied()
        .chain(std::iter::once(100))
        .find(|p| !case.alerted.contains(p))
        .map(|p| (p, from + due.saturating_sub(from) * u64::from(p) / 100))
}

/// Só a dúvida se encerra por silêncio. Reclamação, nunca (S-11).
pub(crate) fn idle_question(case: &CaseRecord) -> bool {
    case.kind == Kind::Question && matches!(case.status, Status::Open | Status::WaitingCustomer)
}

const MONTHS: [&str; 12] = [
    "janeiro",
    "fevereiro",
    "março",
    "abril",
    "maio",
    "junho",
    "julho",
    "agosto",
    "setembro",
    "outubro",
    "novembro",
    "dezembro",
];

/// "22 de dezembro".
pub(crate) fn long_day(day: Date) -> String {
    format!(
        "{} de {}",
        day.day(),
        MONTHS[usize::from(u8::from(day.month())) - 1]
    )
}

/// "14h" ou "10h02".
pub(crate) fn hour(local: OffsetDateTime) -> String {
    if local.minute() == 0 {
        format!("{}h", local.hour())
    } else {
        format!("{}h{:02}", local.hour(), local.minute())
    }
}

/// "22 de dezembro, às 14h", no horário de Brasília.
pub(crate) fn moment(at: &str) -> String {
    let Some(at) = parse_rfc3339(at)
        .and_then(|s| i64::try_from(s).ok())
        .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
    else {
        return at.to_owned();
    };
    let local = at.to_offset(BRASILIA);
    format!("{}, às {}", long_day(local.date()), hour(local))
}

/// "hoje, às 8h", "amanhã, às 8h" ou "em 22 de dezembro, às 8h".
fn returning(now: OffsetDateTime, back: OffsetDateTime) -> String {
    let (today, day) = (local_day(now), local_day(back));
    let name = if day == today {
        "hoje".to_owned()
    } else if Some(day) == today.next_day() {
        "amanhã".to_owned()
    } else {
        format!("em {}", long_day(day))
    };
    format!("{name}, às {}", hour(back.to_offset(BRASILIA)))
}

impl Support {
    /// As regras de um atendimento, hoje.
    pub(crate) fn rules_of(&self, case: &CaseRecord) -> Arc<Rules> {
        self.rules
            .book()
            .for_case(&case.rules_version, local_day(self.clock.now()))
    }

    /// O registro e a versão.
    pub(crate) async fn load_case(&self, id: &str) -> Result<(CaseRecord, u64), Problem> {
        self.store
            .load::<CaseRecord>(&case_pk(id), META)
            .await?
            .ok_or_else(not_found)
    }

    /// Começa uma mudança no registro lido.
    pub(crate) fn draft(&self, case: CaseRecord, version: u64) -> Draft {
        Draft {
            rules: self.rules_of(&case),
            now: self.clock.now(),
            before: Some((case.clone(), version)),
            case,
            ops: Vec::new(),
        }
    }

    /// Grava tudo numa transação. Sem mudança, não escreve.
    pub(crate) async fn save(&self, draft: Draft) -> Result<CaseRecord, StoreError> {
        if !draft.changed() {
            return Ok(draft.case);
        }
        let (case, ops) = draft.into_ops()?;
        self.store.write(ops).await?;
        Ok(case)
    }

    /// Lê, muda e grava, repetindo se outra escrita chegou antes.
    ///
    /// # Errors
    /// `not-found`, a recusa de `f`, ou `service-unavailable` se a disputa não
    /// acabar.
    pub(crate) async fn change<F>(&self, id: &str, f: F) -> Result<CaseRecord, Problem>
    where
        F: Fn(&mut Draft) -> Result<(), Problem> + Send + Sync,
    {
        for _ in 0..RETRIES {
            let (case, version) = self.load_case(id).await?;
            let mut draft = self.draft(case, version);
            f(&mut draft)?;
            match self.save(draft).await {
                Ok(case) => return Ok(case),
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    /// A linha do tempo, do começo ao fim.
    pub(crate) async fn timeline(&self, id: &str) -> Result<Vec<TimelineEvent>, Problem> {
        let items = self.store.query_all(case_pk(id), "EVT#".into()).await?;
        Ok(items
            .iter()
            .map(Item::parse)
            .collect::<Result<_, StoreError>>()?)
    }
}
