//! Simulações do atendimento a quem compra (história 09): pedidos em cada
//! situação e o tempo que, na nuvem, levaria dias.
//!
//! | Rota | O quê |
//! | --- | --- |
//! | `POST /dev/clock/advance` `{ "days", "hours", "minutes" }` | Adianta o relógio de `orders`, `checkout` e `support` e roda as varreduras: avisos de 50% e 80%, vencimento, lembrete de postagem e fim da etiqueta |
//! | `POST /dev/support/examples?account=<id>` | Cria de novo um pedido de cada situação (sem `account`, para a Marina) |
//! | `GET /dev/support/examples` | Os últimos pedidos de exemplo criados |
//! | `POST /dev/support/sweep` | Roda a varredura de 5 minutos agora |
//! | `POST /dev/support/service-hours` `{ "from", "to", "closed_dates", "closed_today" }` | Troca o horário da equipe; `{}` volta ao do arquivo de regras |
//! | `POST /dev/orders/{id}/ship` | Todas as vendas do pedido saem agora |
//! | `POST /dev/orders/{id}/deliver` | Todas as vendas do pedido chegam agora |
//! | `POST /dev/orders/{id}/return/{posted\|received}` | A transportadora recebe a devolução, ou a entrega à vitrine |
//! | `POST /dev/orders/{id}/return/expire` | Vence agora o prazo de postagem: na primeira vez corre outro igual, na segunda a devolução se encerra |
//!
//! Só de `127.0.0.1`, como as outras simulações. O relógio do sistema não muda:
//! sessões, envios de imagem e o `saci-finance-dev` seguem na hora de verdade.

use saci_commerce_kit::Problem;
use saci_commerce_kit::clock::Clock;
use saci_commerce_kit::http::Request;
use saci_commerce_kit::problem::{internal, invalid, not_found, problem};
use saci_orders_api::examples;
use saci_orders_api::model::{SaleRecord, sale_status as st};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::wiring::App;

/// No máximo um ano por chamada.
const MAX_ADVANCE_SECS: u64 = 366 * 86_400;

/// Pedido é uma das rotas daqui?
pub(crate) fn knows(method: &str, parts: &[&str]) -> bool {
    match method {
        "POST" => matches!(
            parts,
            ["clock", "advance"]
                | ["support", "examples" | "sweep" | "service-hours"]
                | ["orders", _, "ship" | "deliver"]
                | ["orders", _, "return", "posted" | "received" | "expire"]
        ),
        "GET" => parts == ["support", "examples"],
        _ => false,
    }
}

/// Atende uma rota de [`knows`].
pub(crate) async fn run(app: &App, req: &Request, parts: &[&str]) -> Result<Value, Problem> {
    match (req.method.as_str(), parts) {
        ("GET", _) => {
            let kept = app.examples.lock().map(|e| e.clone()).unwrap_or_default();
            Ok(json!({ "items": kept }))
        }
        (_, ["clock", "advance"]) => advance(app, req).await,
        (_, ["support", "examples"]) => {
            let account = req.query("account").filter(|a| !a.is_empty());
            create_examples(app, account).await
        }
        (_, ["support", "sweep"]) => sweep(app).await,
        (_, ["support", "service-hours"]) => service_hours(app, req),
        (_, ["orders", id, "ship"]) => ship(app, id).await,
        (_, ["orders", id, "deliver"]) => deliver(app, id).await,
        (_, ["orders", id, "return", "expire"]) => {
            let sale = with_return(app, id).await?;
            app.orders_api.expire_return_post(&sale.id).await?;
            sale_state(app, &sale.id).await
        }
        (_, ["orders", id, "return", moved]) => move_return(app, id, moved).await,
        _ => Err(not_found()),
    }
}

fn body<T: for<'de> Deserialize<'de>>(req: &Request) -> Result<T, Problem> {
    let bytes: &[u8] = if req.body.is_empty() {
        b"{}"
    } else {
        &req.body
    };
    serde_json::from_slice(bytes).map_err(|e| invalid("body", &e.to_string()))
}

async fn advance(app: &App, req: &Request) -> Result<Value, Problem> {
    #[derive(Deserialize, Default)]
    #[serde(deny_unknown_fields, default)]
    struct Advance {
        days: u64,
        hours: u64,
        minutes: u64,
    }
    let a: Advance = body(req)?;
    let secs = a
        .days
        .saturating_mul(86_400)
        .saturating_add(a.hours.saturating_mul(3_600))
        .saturating_add(a.minutes.saturating_mul(60));
    if !(1..=MAX_ADVANCE_SECS).contains(&secs) {
        return Err(invalid("days", "Adiante de 1 minuto a 366 dias."));
    }
    app.dev_clock.advance(i64::try_from(secs).unwrap_or(0));
    let mut out = sweep(app).await?;
    out["now"] = json!(app.dev_clock.rfc3339());
    Ok(out)
}

/// As varreduras que a nuvem agenda, na ordem em que uma alimenta a outra.
async fn sweep(app: &App) -> Result<Value, Problem> {
    let orders = &app.orders_api;
    let customizations = orders.sweep_customizations().await?;
    let returns = orders.sweep_returns().await?;
    let ship_reminders = orders.sweep_ship_reminders().await?;
    let cases = app.support_api.sweep_cases().await?;
    Ok(json!({
        "customizations": customizations, "returns": returns,
        "ship_reminders": ship_reminders, "cases": cases,
    }))
}

/// Cria os pedidos de exemplo e os guarda para o `GET`.
pub(crate) async fn create_examples(app: &App, account: Option<&str>) -> Result<Value, Problem> {
    let demo = crate::simulations::demo_account_ids();
    let account = account
        .or_else(|| demo.first().map(String::as_str))
        .ok_or_else(|| internal(&"sem contas de exemplo"))?;
    let batch = app
        .example_batch
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let made = examples::create(&app.orders_api, account, batch).await?;
    if let Ok(mut kept) = app.examples.lock() {
        kept.clone_from(&made);
    }
    Ok(json!({ "items": made }))
}

fn service_hours(app: &App, req: &Request) -> Result<Value, Problem> {
    #[derive(Deserialize, Default)]
    #[serde(deny_unknown_fields, default)]
    struct Hours {
        from: Option<String>,
        to: Option<String>,
        closed_dates: Vec<String>,
        closed_today: bool,
    }
    let wanted: Hours = body(req)?;
    let file = crate::wiring::rules_text().map_err(|e| internal(&e))?;
    let book = saci_support_api::rules::RuleBook::parse(&file).map_err(|e| internal(&e))?;
    let today = saci_support_api::rules::local_day(app.dev_clock.now());
    let mut hours = book.in_force(today).service_hours.clone();
    if let Some(from) = wanted.from {
        hours.from = from;
    }
    if let Some(to) = wanted.to {
        hours.to = to;
    }
    hours.closed_dates.extend(wanted.closed_dates);
    if wanted.closed_today {
        hours.closed_dates.push(today.to_string());
    }
    let book = book
        .with_service_hours(&hours)
        .map_err(|e| invalid("from", &e.to_string()))?;
    app.support_api.rules.replace(book);
    Ok(json!({ "service_hours": hours, "open_now": hours.is_open(app.dev_clock.now()) }))
}

async fn ship(app: &App, order: &str) -> Result<Value, Problem> {
    let orders = &app.orders_api;
    let at = orders.clock.rfc3339();
    let mut moved = 0_u32;
    for id in orders.order(order).await?.sale_ids {
        let code = format!("QB{:09}BR", orders.clock.epoch() % 1_000_000_000);
        let done = orders
            .transition(
                &id,
                &[st::IN_PRODUCTION, st::AWAITING_SHIPMENT],
                st::SHIPPED,
                |s| {
                    s.shipping.tracking_code = Some(code.clone());
                    s.shipping.shipped_at = Some(at.clone());
                    Ok(())
                },
                Some("orders.sale.shipped.v1"),
            )
            .await;
        moved += changed(done)?;
    }
    result(moved)
}

async fn deliver(app: &App, order: &str) -> Result<Value, Problem> {
    let orders = &app.orders_api;
    let at = orders.clock.rfc3339();
    let mut moved = 0_u32;
    for id in orders.order(order).await?.sale_ids {
        let done = orders
            .transition(
                &id,
                &[st::SHIPPED],
                st::DELIVERED,
                |s| {
                    s.shipping.delivered_at = Some(at.clone());
                    Ok(())
                },
                Some("orders.sale.delivered.v1"),
            )
            .await;
        moved += changed(done)?;
    }
    result(moved)
}

/// Venda em outra situação fica como está; outra falha sobe.
fn changed(done: Result<SaleRecord, Problem>) -> Result<u32, Problem> {
    match done {
        Ok(_) => Ok(1),
        Err(p) if p.code == "invalid-state" => Ok(0),
        Err(p) => Err(p),
    }
}

fn result(moved: u32) -> Result<Value, Problem> {
    if moved == 0 {
        return Err(
            problem("invalid-state").with_message("Nenhuma venda do pedido está nessa etapa.")
        );
    }
    Ok(json!({ "sales": moved }))
}

/// A venda do pedido com uma devolução em curso.
async fn with_return(app: &App, order: &str) -> Result<SaleRecord, Problem> {
    for id in app.orders_api.order(order).await?.sale_ids {
        let (sale, _) = app.orders_api.sale(&id).await?;
        if sale.returns.last().is_some_and(|r| r.closed_at.is_none()) {
            return Ok(sale);
        }
    }
    Err(problem("invalid-state").with_message("O pedido não tem devolução em curso."))
}

/// O aviso assinado da transportadora, pelo mesmo webhook da nuvem.
async fn move_return(app: &App, order: &str, moved: &str) -> Result<Value, Problem> {
    let sale = with_return(app, order).await?;
    let code = sale
        .returns
        .last()
        .and_then(|r| r.tracking_code.clone())
        .ok_or_else(|| problem("invalid-state").with_message("A devolução não tem etiqueta."))?;
    let status = if moved == "posted" {
        "posted"
    } else {
        "delivered"
    };
    let mut hook = Request::new("POST", "/v1/shipping/hooks/carrier/sandbox");
    hook.body = serde_json::to_vec(&json!({
        "event_id": saci_ids::Id::new("evt").to_string(), "tracking_code": code, "status": status,
    }))
    .map_err(|e| internal(&e))?;
    hook.headers.insert(
        "x-saci-signature".into(),
        saci_carrier_webhooks::sign(&app.carrier_secret, &hook.body),
    );
    let response = app.carrier_hooks.handle(hook).await;
    if response.status >= 300 {
        return Err(problem("service-unavailable"));
    }
    Ok(json!({ "sale_id": sale.id, "sent": status }))
}

async fn sale_state(app: &App, sale: &str) -> Result<Value, Problem> {
    let (sale, _) = app.orders_api.sale(sale).await?;
    let current = sale.returns.last().ok_or_else(not_found)?;
    Ok(json!({
        "sale_id": sale.id, "status": sale.status,
        "return": { "status": current.status, "outcome": current.outcome, "post_by": current.post_by },
    }))
}

#[cfg(test)]
#[path = "support_simulations_tests.rs"]
mod tests;
