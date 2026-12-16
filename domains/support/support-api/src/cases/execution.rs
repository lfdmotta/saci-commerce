//! Aceite e execução da solução (S-6 e S-19).
//!
//! 1. O aceite é gravado **antes** de executar, com o texto e os valores vistos.
//! 2. O `orders` é chamado sempre com o mesmo `resolution_id`: repetir não
//!    estorna duas vezes.
//! 3. Uma falha passageira fica para a varredura. Depois das tentativas da
//!    regra, o atendimento vai para a equipe e a pessoa é avisada.

use saci_commerce_kit::clock::{parse_rfc3339, rfc3339};
use saci_commerce_kit::events::{ConsumeError, Consumer, Event, data};
use saci_commerce_kit::internal;
use saci_commerce_kit::problem::{not_found, problem};
use saci_commerce_kit::store::StoreError;
use saci_commerce_kit::{BoxFut, Problem};
use serde::Deserialize;
use serde_json::{Value, json};

use super::SWEEP_SECS;
use super::draft::Draft;
use super::eligibility::Verdict;
use super::intake::{items_of, number_offers, suffix};
use super::record::{
    Accepted, Author, CaseRecord, Kind, Reason, ReceiptKind, SolutionType, Status, Trigger,
};
use crate::Support;
use crate::rules::{PaidBy, RefundTrigger};

/// Repetições de um aceite disputado.
const RETRIES: usize = 6;

/// Devolução (com remessa) ou estorno/reposição sobre uma reclamação?
fn is_complaint(case: &CaseRecord) -> bool {
    matches!(case.kind, Kind::Complaint | Kind::Billing) && case.reason != Some(Reason::ChangedMind)
}

impl Support {
    /// Aceita uma solução vista no cartão.
    ///
    /// A posse já foi conferida por quem chama.
    ///
    /// # Errors
    /// `solution-changed` (com `case`) se a versão ou a solução mudou;
    /// `solution-not-allowed` sem essa solução na mesa; `case-closed`;
    /// `sale-not-cancellable` se a vitrine enviou primeiro.
    pub(crate) async fn accept(
        &self,
        case_id: &str,
        solution_id: &str,
        version: u32,
    ) -> Result<CaseRecord, Problem> {
        for _ in 0..RETRIES {
            let (case, stored) = self.load_case(case_id).await?;
            // Repetição do aceite já gravado: a mesma resposta.
            if let Some(done) = &case.solution
                && done.offer.id == solution_id
                && done.offer.version == version
            {
                return Ok(case);
            }
            if case.status == Status::Resolved {
                return Err(problem("case-closed"));
            }
            let Some(offer) = case
                .offers
                .iter()
                .find(|o| o.id == solution_id)
                .filter(|_| case.status == Status::Proposed)
                .cloned()
            else {
                return Err(problem("solution-not-allowed"));
            };
            // O limite de estornos sem devolução vale entre atendimentos.
            let guard = if offer.money_without_return() {
                self.money_guard(&case).await?
            } else {
                None
            };
            let mut d = self.draft(case, stored);
            // A situação pode ter mudado desde o cartão (envio, estoque, outro
            // estorno). Com o `orders` fora, vale o que foi oferecido.
            if let Ok(order) = self.order_of(&d.case).await {
                let mut fresh = d.case.clone();
                let verdict = self.verdict(&mut fresh, &order).await?;
                let offers = match verdict {
                    Verdict::Offers(offers, _) => number_offers(&d.case.offers, offers),
                    _ => Vec::new(),
                };
                if !offers
                    .iter()
                    .any(|o| o.id == offer.id && o.version == offer.version)
                {
                    d.case = fresh;
                    if offers.is_empty() {
                        d.go(
                            Status::Open,
                            Author::System,
                            "A solução oferecida não vale mais.",
                        )?;
                    } else {
                        d.note(Author::System, "As soluções oferecidas mudaram.")?;
                    }
                    d.case.offers = offers;
                    match self.save(d).await {
                        Ok(case) => return Err(self.solution_changed(&case).await?),
                        Err(StoreError::Conflict) => continue,
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            if version != offer.version {
                return Err(self.solution_changed(&d.case).await?);
            }
            if let Some(op) = guard {
                // Com o `orders` fora, a avaliação de cima não contou.
                if self.money_limit_reached(&d.case).await? {
                    return Err(problem("service-unavailable"));
                }
                d.also(op);
            }
            let receipt = match offer.kind {
                // O comprovante do cancelamento só sai se ele valer: a vitrine
                // pode ter enviado no mesmo instante.
                SolutionType::Cancellation => None,
                SolutionType::ReturnRefund if !is_complaint(&d.case) => {
                    Some(ReceiptKind::Withdrawal)
                }
                _ => Some(ReceiptKind::Solution),
            };
            d.case.solution = Some(Accepted {
                resolution_id: format!("res_{}V{}", suffix(&offer.id), offer.version),
                accepted_at: rfc3339(d.now),
                completed_at: None,
                executed: false,
                attempts: 0,
                retry_at: u64::try_from(d.now.unix_timestamp()).unwrap_or(0) + SWEEP_SECS,
                offer,
            });
            let title = d
                .case
                .solution
                .as_ref()
                .map(|s| s.offer.title.clone())
                .unwrap_or_default();
            d.go(
                Status::Executing,
                Author::Customer,
                &format!("Aceitou: {title}."),
            )?;
            if let Some(kind) = receipt {
                d.receipt(kind)?;
            }
            match self.save(d).await {
                Ok(case) => return self.execute(&case.id, true).await,
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    /// 409 com o atendimento atual em `case`.
    async fn solution_changed(&self, case: &CaseRecord) -> Result<Problem, Problem> {
        Ok(problem("solution-changed").with_extension("case", self.view(case, None).await?))
    }

    /// Executa a solução aceita. `interactive`: quem aceitou espera a resposta.
    ///
    /// Falha passageira não é erro para quem chama: o aceite vale, e a varredura
    /// continua.
    pub(crate) async fn execute(
        &self,
        case_id: &str,
        interactive: bool,
    ) -> Result<CaseRecord, Problem> {
        let (case, _) = self.load_case(case_id).await?;
        let Some(solution) = case
            .solution
            .as_ref()
            .filter(|s| !s.executed && case.status == Status::Executing)
        else {
            return Ok(case);
        };
        let resolution = solution.resolution_id.clone();
        match self.run(&case, solution).await {
            Ok(outcome) => {
                self.change(case_id, |d| {
                    let pending = d
                        .case
                        .solution
                        .as_ref()
                        .is_some_and(|s| s.resolution_id == resolution && !s.executed);
                    if pending && d.case.status == Status::Executing {
                        done(d, &outcome)?;
                    }
                    Ok(())
                })
                .await
            }
            Err(p) if p.code == "sale-not-cancellable" => {
                let case = self
                    .change(case_id, |d| {
                        if d.case.status == Status::Executing {
                            d.case.solution = None;
                            d.case.offers.clear();
                            d.go(
                                Status::Open,
                                Author::System,
                                "O cancelamento não foi possível: a venda mudou antes.",
                            )?;
                        }
                        Ok(())
                    })
                    .await?;
                if !interactive {
                    return Ok(case);
                }
                let days = self.rules_of(&case).withdrawal.days.to_string();
                let key = match p.extensions.get("sale_status").and_then(Value::as_str) {
                    Some("in_production") => "in_production",
                    Some("cancelled") => "not_cancellable",
                    _ => "not_delivered_yet",
                };
                Err(p.with_message(self.rules_of(&case).text(key, &[("dias", &days)])))
            }
            Err(p) => {
                tracing::warn!(case = %case_id, code = %p.code, "execução da solução falhou");
                let passing = p.status >= 500;
                self.change(case_id, |d| {
                    let now = u64::try_from(d.now.unix_timestamp()).unwrap_or(0);
                    let limit = d.rules.execution_attempts;
                    let Some(s) = d
                        .case
                        .solution
                        .as_mut()
                        .filter(|s| s.resolution_id == resolution && !s.executed)
                    else {
                        return Ok(());
                    };
                    s.attempts += 1;
                    s.retry_at = now + SWEEP_SECS;
                    if (!passing || s.attempts >= limit) && d.case.status == Status::Executing {
                        d.escalate(
                            Trigger::ExecutionFailed,
                            Author::System,
                            "A operação falhou. Uma pessoa da equipe vai concluir.",
                        )?;
                        d.updated("execution_failed")?;
                    }
                    Ok(())
                })
                .await
            }
        }
    }

    /// A chamada que cada solução faz. Sempre com o mesmo `resolution_id`.
    async fn run(&self, case: &CaseRecord, s: &Accepted) -> Result<Value, Problem> {
        let order = case.order_id.as_deref().ok_or_else(not_found)?;
        let rules = self.rules_of(case);
        let amount = &s.offer.amount;
        if s.offer.duplicate_charge {
            // A compra continua valendo: o estorno não passa pela venda.
            return internal::call(
                self.internal.as_ref(),
                "payments",
                "refund",
                &json!({
                    // Pelo pedido, não pelo atendimento: dois atendimentos da
                    // mesma cobrança em dobro chegam ao mesmo estorno.
                    "order_id": order, "refund_id": format!("rfd_{}D", suffix(order)),
                    "amount": amount, "reason": "Cobrança em dobro", "source": "support",
                }),
            )
            .await;
        }
        let (op, mut body) = match s.offer.kind {
            SolutionType::Cancellation => {
                let mut body = json!({ "order_id": order });
                if let Some(sale) = &case.sale_id {
                    body["sale_id"] = json!(sale);
                }
                ("cancel_sale", body)
            }
            kind => {
                let sale = case.sale_id.as_deref().ok_or_else(not_found)?;
                match kind {
                    SolutionType::ReturnRefund => {
                        let complaint = is_complaint(case);
                        let payer = if complaint {
                            rules.claims.label_paid_by
                        } else {
                            rules.withdrawal.label_paid_by
                        };
                        (
                            "open_return",
                            json!({
                                "case_id": case.id, "sale_id": sale,
                                "kind": if complaint { "complaint" } else { "withdrawal" },
                                "reason": if complaint { case.reason } else { Some(Reason::ChangedMind) },
                                "items": items_of(case), "evidence": case.evidence,
                                "shipment": {
                                    "amount": amount,
                                    "paid_by": match payer { PaidBy::Saci => "saci", PaidBy::Artisan => "artisan" },
                                    "post_within_days": rules.withdrawal.post_within_days,
                                    "refund_trigger": match rules.withdrawal.refund_trigger {
                                        RefundTrigger::Posted => "posted",
                                        RefundTrigger::Received => "received",
                                    },
                                },
                            }),
                        )
                    }
                    SolutionType::Replacement => (
                        "create_replacement",
                        json!({ "sale_id": sale, "items": items_of(case) }),
                    ),
                    _ => ("refund_sale", json!({ "sale_id": sale, "amount": amount })),
                }
            }
        };
        body["resolution_id"] = json!(s.resolution_id);
        internal::call(self.internal.as_ref(), "orders", op, &body).await
    }
}

/// A operação terminou no `orders`.
fn done(d: &mut Draft, outcome: &Value) -> Result<(), Problem> {
    let now = rfc3339(d.now);
    let Some(kind) = d.case.solution.as_mut().map(|s| {
        s.executed = true;
        s.offer.kind
    }) else {
        return Ok(());
    };
    // A própria operação já substituiu ou encerrou a retenção.
    d.case.hold_pending = false;
    if kind == SolutionType::ReturnRefund {
        // Falta a remessa: quem encerra é o `orders.return.closed.v1`.
        d.case.remind_post_at = outcome["post_by"].as_str().map(str::to_owned);
        return d.note(
            Author::System,
            "Devolução aberta. A etiqueta de volta está pronta.",
        );
    }
    if let Some(s) = d.case.solution.as_mut() {
        s.completed_at = Some(now);
    }
    let text = match kind {
        SolutionType::Cancellation => {
            d.receipt(ReceiptKind::Cancellation)?;
            "Compra cancelada."
        }
        SolutionType::Replacement => "A vitrine recebeu o pedido de envio da nova peça.",
        _ => "Estorno pedido.",
    };
    finish(d, text)
}

/// Encerra, ou deixa com a equipe quando a pessoa pediu alguém no meio.
fn finish(d: &mut Draft, text: &str) -> Result<(), Problem> {
    if d.case.human.is_some() {
        d.go(Status::Escalated, Author::System, text)
    } else {
        d.resolve(Author::System, text)
    }
}

/// Consumidor de `orders.return.closed.v1`: encerra quem esperava a devolução.
#[derive(Debug, Clone)]
pub struct ClosedReturns(pub Support);

impl Consumer for ClosedReturns {
    fn name(&self) -> &'static str {
        "support-closed-returns"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &["orders.return.closed.v1"]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Closed {
                #[serde(default)]
                case_id: Option<String>,
                outcome: String,
            }
            let e: Closed = data(event)?;
            let Some(id) = e.case_id else { return Ok(()) };
            let text = match e.outcome.as_str() {
                "refunded" => "Devolução encerrada, com o estorno pedido.",
                "partially_refunded" => "Devolução encerrada, com parte do valor de volta.",
                "replaced" => "Devolução encerrada, com o envio de outra peça.",
                _ => "Devolução encerrada: a peça não foi postada no prazo.",
            };
            let changed = self
                .0
                .change(&id, |d| {
                    d.case.remind_post_at = None;
                    let returning = d.case.solution.as_ref().is_some_and(|s| {
                        s.offer.kind == SolutionType::ReturnRefund && s.completed_at.is_none()
                    });
                    if !returning {
                        // Estorno parcial e reposição já encerraram o atendimento.
                        return Ok(());
                    }
                    let now = rfc3339(d.now);
                    if let Some(s) = d.case.solution.as_mut() {
                        s.completed_at = Some(now);
                    }
                    if d.case.status == Status::Executing {
                        finish(d, text)
                    } else {
                        d.note(Author::System, text)
                    }
                })
                .await;
            match changed {
                Ok(_) => Ok(()),
                // Atendimento apagado com a conta: nada a encerrar.
                Err(p) if p.code == "not-found" => Ok(()),
                Err(p) => Err(p.into()),
            }
        })
    }
}

impl Support {
    /// "Não resolveu" (S-11): reabre com a equipe, no mesmo protocolo.
    ///
    /// # Errors
    /// `case-closed` depois do prazo da regra.
    pub(crate) async fn reopen(&self, case_id: &str) -> Result<CaseRecord, Problem> {
        self.change(case_id, |d| {
            if d.case.status != Status::Resolved {
                // Repetição, ou atendimento que ainda anda.
                return if matches!(d.case.status, Status::Escalated | Status::InService) {
                    Ok(())
                } else {
                    Err(problem("invalid-state"))
                };
            }
            let limit = d
                .case
                .resolved_at
                .as_deref()
                .and_then(parse_rfc3339)
                .map(|t| t + u64::from(d.rules.reopen_days) * 86_400);
            let now = u64::try_from(d.now.unix_timestamp()).unwrap_or(0);
            if limit.is_none_or(|limit| now > limit) {
                return Err(problem("case-closed"));
            }
            // O prazo recomeça: é uma demanda nova no mesmo protocolo.
            d.case.counting_from = rfc3339(d.now);
            d.case.alerted.clear();
            d.set_deadlines();
            d.escalate(
                Trigger::NotResolved,
                Author::Customer,
                "Disse que não resolveu.",
            )
        })
        .await
    }
}

#[cfg(test)]
#[path = "execution_tests.rs"]
mod tests;
