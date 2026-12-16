//! Elegibilidade e soluções (S-4, S-5, S-18 e S-19).
//!
//! Função pura: recebe o relato, a venda e as regras, e devolve o que falta, as
//! soluções permitidas, a explicação ou a passagem para a equipe. Nenhum prazo,
//! valor ou limite mora aqui: vêm de [`Rules`].
//!
//! Os prazos de devolução e de reclamação contam até o dia em que o atendimento
//! foi **aberto**. Quem registrou no último dia não perde o direito porque a
//! conversa passou da meia-noite.

use saci_commerce_kit::clock::parse_rfc3339;
use saci_commerce_kit::refund::{Line, amount};
use saci_commerce_kit::types::Money;
use serde::Deserialize;
use time::{Date, Duration, OffsetDateTime};

use super::draft::long_day;
use super::receipts::brl;
use super::record::{CaseItem, CaseRecord, Kind, Offer, Reason, SolutionType, Trigger};
use crate::rules::{RefundTrigger, Rules, local_day};

/// Um pedido, como o `orders.support_orders` devolve.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OrderFacts {
    pub order_id: String,
    pub number: String,
    pub payment_method: String,
    pub sales: Vec<SaleFacts>,
}

/// Uma venda do pedido.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SaleFacts {
    pub sale_id: String,
    pub number: String,
    pub storefront_id: String,
    pub storefront_name: String,
    pub status: String,
    pub cancellable: bool,
    pub items: Vec<ItemFacts>,
    pub shipping_price: Money,
    pub refunded: Money,
    #[serde(default)]
    pub production_started_at: Option<String>,
    #[serde(default)]
    pub shipped_at: Option<String>,
    #[serde(default)]
    pub estimated_delivery: Option<String>,
    #[serde(default)]
    pub delivered_at: Option<String>,
    #[serde(default, rename = "return")]
    pub current_return: Option<ReturnFacts>,
}

/// Uma peça da venda.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ItemFacts {
    pub listing_id: String,
    pub title: String,
    pub quantity: u32,
    pub unit_price: Money,
    #[serde(default)]
    pub customized: bool,
    #[serde(default = "yes")]
    pub durable: bool,
    #[serde(default)]
    pub ready_stock: u64,
}

/// A devolução da venda, se houver.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ReturnFacts {
    pub status: String,
    #[serde(default)]
    pub post_by: Option<String>,
    #[serde(default)]
    pub tracking_code: Option<String>,
    #[serde(default)]
    pub label_url: Option<String>,
}

const fn yes() -> bool {
    true
}

impl SaleFacts {
    fn unpaid(&self) -> bool {
        self.status == "pending_payment"
    }

    fn shipped(&self) -> bool {
        self.shipped_at.is_some()
            || self.delivered_at.is_some()
            || matches!(
                self.status.as_str(),
                "shipped" | "delivered" | "invoiced" | "returned"
            )
    }

    fn paid(&self) -> i64 {
        let items: i64 = self
            .items
            .iter()
            .map(|i| i.unit_price.amount * i64::from(i.quantity))
            .sum();
        items + self.shipping_price.amount
    }

    /// O que ainda pode ser estornado.
    fn left(&self) -> i64 {
        (self.paid() - self.refunded.amount).max(0)
    }

    fn all_items(&self) -> Vec<CaseItem> {
        let mut out: Vec<CaseItem> = Vec::with_capacity(self.items.len());
        for i in &self.items {
            // Peça comum e personalizada do mesmo anúncio são linhas separadas.
            if let Some(same) = out.iter_mut().find(|o| o.listing_id == i.listing_id) {
                same.quantity += i.quantity;
            } else {
                out.push(CaseItem {
                    listing_id: i.listing_id.clone(),
                    title: i.title.clone(),
                    quantity: i.quantity,
                });
            }
        }
        out
    }

    /// Peças e frete, inteiro ou proporcional, até o que ainda não voltou.
    fn value_of(&self, items: &[CaseItem]) -> Option<(i64, i64, bool)> {
        let lines: Vec<Line<'_>> = self
            .items
            .iter()
            .map(|i| Line {
                listing_id: &i.listing_id,
                unit_price: i.unit_price.amount,
                quantity: i.quantity,
            })
            .collect();
        let wanted: Vec<(&str, u32)> = items
            .iter()
            .map(|i| (i.listing_id.as_str(), i.quantity))
            .collect();
        amount(&lines, self.shipping_price.amount, &wanted)
            .map(|r| (r.total().min(self.left()), r.items, r.all))
    }

    fn chosen<'a>(&'a self, items: &'a [CaseItem]) -> impl Iterator<Item = &'a ItemFacts> {
        self.items
            .iter()
            .filter(move |i| items.iter().any(|c| c.listing_id == i.listing_id))
    }
}

/// O que se sabe fora do relato.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Facts<'a> {
    pub rules: &'a Rules,
    /// O dia da abertura do atendimento.
    pub opened: Date,
    /// Hoje.
    pub today: Date,
    /// Estornos sem devolução já aceitos na janela, fora este atendimento.
    pub money_cases: u32,
    /// Soluções já aceitas em outros atendimentos da mesma venda.
    pub settled: &'a [SolutionType],
    /// Valor cobrado duas vezes, comprovado no `payments`.
    pub double_charge: Option<i64>,
}

/// O resultado da avaliação.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Falta informação.
    Missing(Vec<&'static str>),
    /// Soluções na alçada, com a explicação quando o caminho mudou.
    Offers(Vec<Offer>, Option<Explanation>),
    /// Não é possível, e por quê.
    Explain(Explanation),
    /// Uma pessoa decide.
    Team(Trigger),
}

/// `explanation` do contrato.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Explanation {
    pub code: &'static str,
    pub text: String,
}

fn explain(code: &'static str, text: String) -> Verdict {
    Verdict::Explain(Explanation { code, text })
}

/// O dia de Brasília de uma data RFC 3339.
pub(crate) fn day_of(at: &str) -> Option<Date> {
    let secs = i64::try_from(parse_rfc3339(at)?).ok()?;
    OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .map(local_day)
}

/// O último dia de um prazo em dias corridos, sem contar o dia da entrega.
fn last_day(delivered: Date, days: u32) -> Date {
    delivered
        .checked_add(Duration::days(i64::from(days)))
        .unwrap_or(Date::MAX)
}

/// Completa o relato com o que a venda já responde: a venda única, a peça única,
/// as peças que valem por inteiro. O que a pessoa não precisa dizer não é
/// perguntado (S-3 e S-17).
pub(crate) fn complete(case: &mut CaseRecord, order: &OrderFacts) {
    case.order_id = Some(order.order_id.clone());
    case.order_number = Some(order.number.clone());
    if let [only] = order.sales.as_slice() {
        case.sale_id = Some(only.sale_id.clone());
    }
    // Pagamento pendente é um só: o pedido se cancela inteiro.
    if case.kind == Kind::Cancellation && order.sales.iter().any(SaleFacts::unpaid) {
        case.sale_id = (order.sales.len() == 1).then(|| order.sales[0].sale_id.clone());
    }
    let sale = case
        .sale_id
        .as_ref()
        .and_then(|id| order.sales.iter().find(|s| s.sale_id == *id));
    let Some(sale) = sale else {
        case.storefront_id = None;
        case.storefront_name = None;
        case.sale_number = None;
        if case.kind == Kind::Cancellation {
            case.items = order.sales.iter().flat_map(SaleFacts::all_items).collect();
        }
        return;
    };
    case.storefront_id = Some(sale.storefront_id.clone());
    case.storefront_name = Some(sale.storefront_name.clone());
    case.sale_number = Some(sale.number.clone());
    match case.kind {
        Kind::Withdrawal => case.reason = Some(Reason::ChangedMind),
        Kind::Billing => case.reason = Some(Reason::WrongCharge),
        _ => {}
    }
    let whole = matches!(case.kind, Kind::Cancellation | Kind::Billing)
        || case.reason == Some(Reason::NotReceived)
        || sale.items.iter().map(|i| i.quantity).sum::<u32>() == 1;
    if whole {
        case.items = sale.all_items();
    } else {
        for item in &mut case.items {
            if let Some(known) = sale.items.iter().find(|i| i.listing_id == item.listing_id) {
                item.title.clone_from(&known.title);
            }
        }
    }
}

/// Avalia o relato já completado por [`complete`].
pub(crate) fn assess(case: &CaseRecord, order: &OrderFacts, f: &Facts<'_>) -> Verdict {
    let sale = case
        .sale_id
        .as_ref()
        .and_then(|id| order.sales.iter().find(|s| s.sale_id == *id));
    match case.kind {
        Kind::Question => Verdict::Team(Trigger::TeamDecides),
        Kind::Cancellation => cancellation(case, order, sale, f),
        Kind::Withdrawal => match sale {
            None => Verdict::Missing(vec!["sale_id"]),
            Some(sale) => withdrawal(case, order, sale, f),
        },
        Kind::Complaint => match sale {
            None => Verdict::Missing(missing_complaint(case, true)),
            Some(sale) => complaint(case, order, sale, f),
        },
        Kind::Billing => billing(case, order, sale, f),
    }
}

fn card(
    kind: SolutionType,
    f: &Facts<'_>,
    title: &str,
    description: String,
    deadline_text: String,
    reason: String,
) -> Offer {
    Offer {
        id: String::new(),
        version: 1,
        kind,
        title: title.to_owned(),
        description,
        amount: None,
        refund_method: None,
        deadline_text,
        reason,
        rules_version: f.rules.version.clone(),
        duplicate_charge: false,
    }
}

impl Offer {
    fn paying(mut self, value: i64, method: &str) -> Self {
        self.amount = Some(Money::brl(value));
        self.refund_method = Some(method.to_owned());
        self
    }
}

/// Quando o dinheiro volta, por meio de pagamento.
fn refund_text(order: &OrderFacts, f: &Facts<'_>) -> String {
    let key = match order.payment_method.as_str() {
        "pix" => "refund_pix",
        "debito" => "refund_debito",
        _ => "refund_credito",
    };
    f.rules.text(key, &[])
}

fn cancellation(
    case: &CaseRecord,
    order: &OrderFacts,
    sale: Option<&SaleFacts>,
    f: &Facts<'_>,
) -> Verdict {
    let days = f.rules.withdrawal.days.to_string();
    if let Some(sale) = sale {
        if sale.cancellable {
            return Verdict::Offers(vec![cancel_card(order, &[sale], f)], None);
        }
        // Já chegou: o direito é o de arrependimento, e o pedido é o mesmo.
        if sale.delivered_at.is_some() {
            return withdrawal(case, order, sale, f);
        }
        return if sale.shipped() {
            explain(
                "not_delivered_yet",
                f.rules.text("not_delivered_yet", &[("dias", &days)]),
            )
        } else if sale.production_started_at.is_some() && sale.items.iter().any(|i| i.customized) {
            explain(
                "not_cancellable",
                f.rules.text("in_production", &[("dias", &days)]),
            )
        } else {
            explain("not_cancellable", f.rules.text("not_cancellable", &[]))
        };
    }
    let open: Vec<&SaleFacts> = order
        .sales
        .iter()
        .filter(|s| s.status != "cancelled")
        .collect();
    if !open.is_empty() && open.iter().all(|s| s.cancellable) {
        Verdict::Offers(vec![cancel_card(order, &open, f)], None)
    } else if open.is_empty() {
        explain("not_cancellable", f.rules.text("not_cancellable", &[]))
    } else {
        Verdict::Missing(vec!["sale_id"])
    }
}

fn cancel_card(order: &OrderFacts, sales: &[&SaleFacts], f: &Facts<'_>) -> Offer {
    if sales.iter().any(|s| s.unpaid()) {
        return card(
            SolutionType::Cancellation,
            f,
            "Cancelar o pedido",
            "O pedido é cancelado na hora. Nada foi cobrado.".into(),
            "O cancelamento vale assim que você aceitar.".into(),
            "O pagamento ainda não foi feito.".into(),
        );
    }
    let value: i64 = sales.iter().map(|s| s.left()).sum();
    card(
        SolutionType::Cancellation,
        f,
        "Cancelar e receber o valor de volta",
        format!(
            "A compra é cancelada na hora. Você recebe {}, com o frete.",
            brl(value)
        ),
        refund_text(order, f),
        "A peça ainda não foi enviada.".into(),
    )
    .paying(value, &order.payment_method)
}

/// Outra devolução já anda nesta venda.
fn returning(sale: &SaleFacts) -> bool {
    sale.current_return
        .as_ref()
        .is_some_and(|r| matches!(r.status.as_str(), "awaiting_post" | "posted" | "received"))
}

fn return_card(
    order: &OrderFacts,
    value: i64,
    whole: bool,
    reason: String,
    f: &Facts<'_>,
) -> Offer {
    let days = f.rules.withdrawal.post_within_days.to_string();
    let key = match f.rules.withdrawal.refund_trigger {
        RefundTrigger::Posted => "refund_after_post",
        RefundTrigger::Received => "refund_after_receipt",
    };
    card(
        SolutionType::ReturnRefund,
        f,
        "Devolver a peça e receber o valor de volta",
        format!(
            "A etiqueta de volta é gratuita. Você recebe {}, com {}.",
            brl(value),
            if whole {
                "o frete"
            } else {
                "a parte do frete dessas peças"
            }
        ),
        f.rules.text(key, &[("dias", &days)]),
        reason,
    )
    .paying(value, &order.payment_method)
}

fn withdrawal(case: &CaseRecord, order: &OrderFacts, sale: &SaleFacts, f: &Facts<'_>) -> Verdict {
    if sale.cancellable {
        return Verdict::Offers(
            vec![cancel_card(order, &[sale], f)],
            Some(Explanation {
                code: "use_cancellation",
                text: f.rules.text("use_cancellation", &[]),
            }),
        );
    }
    let days = f.rules.withdrawal.days;
    if !sale.shipped() {
        return explain(
            "not_cancellable",
            if sale.production_started_at.is_some() {
                f.rules
                    .text("in_production", &[("dias", &days.to_string())])
            } else {
                f.rules.text("not_cancellable", &[])
            },
        );
    }
    // Com outra peça já enviada, devolver uma e receber tudo de volta deixaria
    // a pessoa com a outra de graça: quem decide é a equipe.
    if returning(sale) || f.settled.contains(&SolutionType::Replacement) {
        return Verdict::Team(Trigger::TeamDecides);
    }
    // Sem entrega registrada, vale como dentro do prazo.
    if let Some(delivered) = sale.delivered_at.as_deref().and_then(day_of) {
        let last = last_day(delivered, days);
        if f.opened > last {
            return explain(
                "withdrawal_expired",
                f.rules.text(
                    "withdrawal_expired",
                    &[("dias", &days.to_string()), ("data", &long_day(last))],
                ),
            );
        }
    }
    // Um cancelamento pedido depois da entrega vale para a venda inteira.
    let all = sale.all_items();
    let items = if case.kind == Kind::Cancellation {
        &all
    } else {
        &case.items
    };
    let Some((value, _, whole)) = sale.value_of(items) else {
        return Verdict::Missing(vec!["items"]);
    };
    if value == 0 {
        return Verdict::Team(Trigger::TeamDecides);
    }
    Verdict::Offers(
        vec![return_card(
            order,
            value,
            whole,
            format!("Você está no prazo de {days} dias para desistir, sem dar motivo."),
            f,
        )],
        None,
    )
}

fn missing_complaint(case: &CaseRecord, sale: bool) -> Vec<&'static str> {
    let mut out = Vec::new();
    if sale {
        out.push("sale_id");
    }
    let Some(reason) = case.reason else {
        out.push("reason");
        return out;
    };
    if reason == Reason::NotReceived {
        return out;
    }
    if case.items.is_empty() {
        out.push("items");
    }
    if case.description.is_none() {
        out.push("description");
    }
    if matches!(reason, Reason::NotAsDescribed | Reason::Defective)
        && case.evidence.is_empty()
        && !case.photo_unavailable
    {
        out.push("evidence");
    }
    out
}

fn complaint(case: &CaseRecord, order: &OrderFacts, sale: &SaleFacts, f: &Facts<'_>) -> Verdict {
    // Ainda não saiu: dá para cancelar agora, sem esperar.
    if sale.cancellable {
        return Verdict::Offers(
            vec![cancel_card(order, &[sale], f)],
            Some(Explanation {
                code: "use_cancellation",
                text: f.rules.text("use_cancellation", &[]),
            }),
        );
    }
    let reason = case.reason;
    if reason == Some(Reason::NotReceived) && sale.delivered_at.is_none() {
        let late = sale.estimated_delivery.as_deref().and_then(day_of);
        if let Some(due) = late
            && f.today <= due
        {
            return explain(
                "not_delivered_yet",
                f.rules.text("not_late_yet", &[("data", &long_day(due))]),
            );
        }
        if !sale.shipped() && late.is_none() {
            return Verdict::Team(Trigger::TeamDecides);
        }
    }
    // Prazo do CDC por peça: durável, ou a dúvida, vale o maior.
    if reason.is_some()
        && let Some(delivered) = sale.delivered_at.as_deref().and_then(day_of)
    {
        let durable = case.items.is_empty() || sale.chosen(&case.items).any(|i| i.durable);
        let days = if durable {
            f.rules.claims.durable_days
        } else {
            f.rules.claims.non_durable_days
        };
        let last = last_day(delivered, days);
        if f.opened > last {
            return explain(
                "claim_expired",
                f.rules.text(
                    "claim_expired",
                    &[("dias", &days.to_string()), ("data", &long_day(last))],
                ),
            );
        }
    }
    let missing = missing_complaint(case, false);
    if !missing.is_empty() {
        return Verdict::Missing(missing);
    }
    let Some(reason) = reason else {
        return Verdict::Missing(vec!["reason"]);
    };
    let Some((value, pieces, whole)) = sale.value_of(&case.items) else {
        return Verdict::Missing(vec!["items"]);
    };
    // Sem foto, outro motivo, entrega contestada, devolução em curso ou segunda
    // reclamação da mesma venda: pessoa. Sem isso, cada reclamação nova daria
    // outro abatimento ou outra peça.
    if reason == Reason::Other
        || f.settled.iter().any(|s| *s != SolutionType::Cancellation)
        || (reason == Reason::NotReceived && sale.delivered_at.is_some())
        || (matches!(reason, Reason::NotAsDescribed | Reason::Defective)
            && case.evidence.is_empty())
        || returning(sale)
        || value == 0
    {
        return Verdict::Team(Trigger::TeamDecides);
    }
    let limits = &f.rules.limits.caipora;
    let why = format!("{}.", f.rules.reason(reason.as_str()));
    let money_ok = f.money_cases < limits.money_without_return.max;
    let mut offers = Vec::new();
    match reason {
        Reason::NotAsDescribed | Reason::Defective => {
            let part = pieces * i64::from(limits.partial_percent) / 100;
            if money_ok && part > 0 && part <= limits.partial_max && part <= sale.left() {
                offers.push(
                    card(
                        SolutionType::PartialRefund,
                        f,
                        "Ficar com a peça e receber parte do valor",
                        format!("Você fica com a peça e recebe {} de volta.", brl(part)),
                        refund_text(order, f),
                        why.clone(),
                    )
                    .paying(part, &order.payment_method),
                );
            }
            if value <= limits.refund_with_return {
                offers.push(return_card(order, value, whole, why.clone(), f));
            }
        }
        _ => {
            if money_ok && value <= limits.refund_with_return {
                offers.push(
                    card(
                        SolutionType::Refund,
                        f,
                        "Receber o valor de volta",
                        format!("Você recebe {}, sem devolver nada.", brl(value)),
                        refund_text(order, f),
                        why.clone(),
                    )
                    .paying(value, &order.payment_method),
                );
            }
        }
    }
    let stocked = case.items.iter().all(|wanted| {
        sale.items
            .iter()
            .filter(|i| i.listing_id == wanted.listing_id)
            .all(|i| !i.customized && i.ready_stock >= u64::from(wanted.quantity))
    });
    if stocked && pieces <= limits.replacement_max {
        offers.push(card(
            SolutionType::Replacement,
            f,
            "Receber outra peça",
            "A vitrine manda outra peça igual, sem custo.".into(),
            f.rules.text("replacement", &[]),
            why,
        ));
    }
    if offers.is_empty() {
        Verdict::Team(Trigger::AboveLimit)
    } else {
        Verdict::Offers(offers, None)
    }
}

fn billing(
    case: &CaseRecord,
    order: &OrderFacts,
    sale: Option<&SaleFacts>,
    f: &Facts<'_>,
) -> Verdict {
    // Cobrança em dobro comprovada no registro de pagamentos: nem pergunta.
    if let Some(value) = f.double_charge {
        let mut offer = card(
            SolutionType::Refund,
            f,
            "Receber de volta a cobrança em dobro",
            format!(
                "Você recebe {} de volta. A compra continua valendo.",
                brl(value)
            ),
            refund_text(order, f),
            "O registro de pagamentos mostra duas cobranças para este pedido.".into(),
        )
        .paying(value, &order.payment_method);
        offer.duplicate_charge = true;
        return Verdict::Offers(vec![offer], None);
    }
    let mut missing = Vec::new();
    if sale.is_none() {
        missing.push("sale_id");
    }
    if case.description.is_none() {
        missing.push("description");
    }
    if missing.is_empty() {
        Verdict::Team(Trigger::TeamDecides)
    } else {
        Verdict::Missing(missing)
    }
}
