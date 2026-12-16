//! Prazos vigiados e retomadas (S-6, S-11 e S-18).
//!
//! Roda a cada [`SWEEP_SECS`]. As filas guardam quando cada atendimento precisa
//! ser visto (`wake_at`), então a varredura só abre os que têm algo a fazer.

use saci_commerce_kit::Problem;
use saci_commerce_kit::store::StoreExt;
use serde::Serialize;
use serde_json::json;

use super::draft::{Draft, idle_question, next_mark};
use super::intake::epoch;
use super::record::{Author, CaseRecord, IndexEntry, Status, queue, queue_pk};
use crate::Support;

/// De quanto em quanto tempo a varredura roda.
pub const SWEEP_SECS: u64 = 300;

/// O que uma varredura fez.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Swept {
    /// Atendimentos abertos.
    pub seen: u32,
    /// Os que falharam (ficam para a próxima).
    pub failed: u32,
}

impl Support {
    /// Uma passada. Um atendimento com erro não para os outros.
    ///
    /// # Errors
    /// Só se as filas não puderem ser lidas.
    pub async fn sweep_cases(&self) -> Result<Swept, Problem> {
        let now = self.clock.epoch();
        let mut out = Swept::default();
        for name in queue::ALL {
            let due: Vec<String> = self
                .store
                .query_all(queue_pk(name), String::new())
                .await?
                .iter()
                .filter_map(|i| i.parse::<IndexEntry>().ok())
                .filter(|e| e.wake_at.is_some_and(|at| at <= now))
                .map(|e| e.id)
                .collect();
            for id in due {
                out.seen += 1;
                if let Err(p) = self.sweep_case(&id, now).await {
                    out.failed += 1;
                    tracing::warn!(case = %id, code = %p.code, "varredura do atendimento falhou");
                }
            }
        }
        Ok(out)
    }

    async fn sweep_case(&self, id: &str, now: u64) -> Result<(), Problem> {
        let (mut case, _) = self.load_case(id).await?;
        if case.hold_pending {
            case = match self.hold(id).await {
                Ok(case) => case,
                Err(p) => {
                    tracing::warn!(case = %id, code = %p.code, "repasse ainda sem retenção");
                    case
                }
            };
        }
        let retry = case.status == Status::Executing
            && case
                .solution
                .as_ref()
                .is_some_and(|s| !s.executed && s.retry_at <= now);
        if retry {
            case = self.execute(id, false).await?;
        }
        let remind = case
            .remind_post_at
            .as_deref()
            .is_some_and(|at| epoch(at) <= now);
        let unposted = remind && self.unposted(&case).await?;
        self.change(id, |d| {
            if remind && d.case.remind_post_at.take().is_some() && unposted {
                d.note(
                    Author::System,
                    "A peça ainda não foi postada. Há um segundo prazo, igual ao primeiro.",
                )?;
                d.updated("return_post_reminder")?;
            }
            close_idle(d, now)?;
            alert(d, now)
        })
        .await?;
        Ok(())
    }

    /// A etiqueta de volta ainda não foi usada?
    async fn unposted(&self, case: &CaseRecord) -> Result<bool, Problem> {
        let order = self.order_of(case).await?;
        Ok(order
            .sales
            .iter()
            .filter(|s| Some(&s.sale_id) == case.sale_id.as_ref())
            .filter_map(|s| s.current_return.as_ref())
            .any(|r| r.status == "awaiting_post"))
    }
}

/// Dúvida sem resposta da pessoa se encerra como respondida. Reclamação, nunca.
fn close_idle(d: &mut Draft, now: u64) -> Result<(), Problem> {
    let limit = u64::from(d.rules.idle_question_hours) * 3_600;
    if idle_question(&d.case) && now >= epoch(&d.case.updated_at) + limit {
        d.resolve(
            Author::System,
            "Encerrado como respondido. Se não resolveu, é só reabrir.",
        )?;
    }
    Ok(())
}

/// Avisos à equipe nas marcas do prazo e, vencido, ao supervisor e à pessoa.
fn alert(d: &mut Draft, now: u64) -> Result<(), Problem> {
    let mut reached = None;
    while d.case.waiting_answer()
        && let Some((percent, at)) = next_mark(&d.case, &d.rules)
        && at <= now
    {
        d.case.alerted.push(percent);
        reached = Some(percent);
    }
    // Com a varredura atrasada, só a marca mais alta vira aviso.
    let Some(percent) = reached else {
        return Ok(());
    };
    let missed = percent == 100;
    let data = json!({
        "case_id": d.case.id, "protocol": d.case.protocol, "kind": d.case.kind,
        "percent": percent, "audience": if missed { "supervisor" } else { "team" },
        "due_at": d.case.due_at,
    });
    d.publish("support.case.deadline_alert.v1", &data)?;
    if missed {
        d.note(
            Author::System,
            "O prazo da resposta venceu. O supervisor foi avisado.",
        )?;
        d.updated("deadline_missed")?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "sweep_tests.rs"]
mod tests;
