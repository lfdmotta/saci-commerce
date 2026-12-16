//! O mundo à volta do `support` nos testes do atendimento.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use saci_commerce_kit::auth::user_context;
use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::events::{Consumer, Event, event};
use saci_commerce_kit::http::{HttpService, Request, Response};
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
use saci_commerce_kit::problem::{not_found, problem};
use saci_commerce_kit::store::{EventSink, MemoryStore, StoreExt};
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use super::execution::ClosedReturns;
use super::record::CaseRecord;
use crate::Support;
use crate::rules::{RuleBook, RuleStore};

pub(crate) const BUYER: &str = "acc_01JC8Z";
pub(crate) const ORDER: &str = "ord_01JCC3";
pub(crate) const SALE: &str = "sal_01JCF6";
pub(crate) const LISTING: &str = "lst_01JA1";
pub(crate) const CASE: &str = "cas_01JF2K";
pub(crate) const CONVERSATION: &str = "cnv_01JF2J";
/// 15/12/2026, 10h em Brasília (terça-feira).
pub(crate) const NOW: i64 = 1_797_339_600;
pub(crate) const DAY: i64 = 86_400;

/// As regras do arquivo, para os testes que mudam um valor.
pub(crate) const RULES: &str = include_str!("../../../config/regras.yaml");

type Failure = (u32, &'static str);

/// As respostas dos outros domínios e o registro das chamadas.
#[derive(Debug, Default)]
pub(crate) struct World {
    pub orders: Mutex<BTreeMap<String, Value>>,
    pub records: Mutex<Vec<Value>>,
    pub messages: Mutex<Vec<Value>>,
    calls: Mutex<Vec<(String, Value)>>,
    failures: Mutex<BTreeMap<String, Failure>>,
    events: Mutex<Vec<(String, Value)>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl World {
    /// As próximas `times` chamadas de `op` falham com `code`.
    pub(crate) fn fail(&self, op: &str, times: u32, code: &'static str) {
        lock(&self.failures).insert(op.to_owned(), (times, code));
    }

    pub(crate) fn calls(&self, op: &str) -> Vec<Value> {
        lock(&self.calls)
            .iter()
            .filter(|(o, _)| o == op)
            .map(|(_, b)| b.clone())
            .collect()
    }

    pub(crate) fn events(&self, kind: &str) -> Vec<Value> {
        lock(&self.events)
            .iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, d)| d.clone())
            .collect()
    }

    /// Muda a primeira venda do pedido.
    pub(crate) fn sale(&self, f: impl FnOnce(&mut Value)) {
        if let Some(order) = lock(&self.orders).get_mut(ORDER) {
            f(&mut order["sales"][0]);
        }
    }

    pub(crate) fn order(&self, f: impl FnOnce(&mut Value)) {
        if let Some(order) = lock(&self.orders).get_mut(ORDER) {
            f(order);
        }
    }

    fn respond(&self, op: &str, body: &Value) -> Result<Value, Problem> {
        lock(&self.calls).push((op.to_owned(), body.clone()));
        if let Some((left, code)) = lock(&self.failures).get_mut(op)
            && *left > 0
        {
            *left -= 1;
            return Err(problem(code));
        }
        match op {
            "support_orders" => {
                let id = body["order_id"].as_str().unwrap_or_default();
                let order = lock(&self.orders).get(id).cloned().ok_or_else(not_found)?;
                let mine = match (body["account_id"].as_str(), body["guest_order_id"].as_str()) {
                    (Some(account), _) => order["owner"] == account,
                    (None, Some(guest)) => guest == id,
                    _ => false,
                };
                if !mine {
                    return Err(not_found());
                }
                reply(&json!({ "items": [order] }))
            }
            "payment_records" => reply(&json!({ "items": *lock(&self.records) })),
            "account_profile" => reply(&json!({ "name": "Marina Alves de Souza" })),
            "open_return" => {
                let status = if body["shipment"].is_null() {
                    "disputed"
                } else {
                    "awaiting_post"
                };
                let mut state =
                    json!({ "return_id": "ret_1", "sale_id": body["sale_id"], "status": status });
                if status == "awaiting_post" {
                    state["post_by"] = json!("2026-12-25T13:00:00Z");
                    state["tracking_code"] = json!("SV123456789BR");
                    state["label_url"] = json!("https://files.saci.art.br/ret_1.pdf?assinatura=x");
                }
                self.sale(|s| s["return"] = state.clone());
                reply(&state)
            }
            "cancel_sale" => reply(&json!({
                "resolution_id": body["resolution_id"], "sale_ids": [SALE],
                "refund": { "status": "completed", "amount": brl(13_800) },
            })),
            "case_evidence_url" => reply(&json!({
                "url": "https://files.saci.art.br/customizations/cases/upl_01JF2M?assinatura=x",
                "expires_at": "2026-12-15T13:05:00Z",
            })),
            "case_messages" => {
                let all = lock(&self.messages).clone();
                let from = body["after"]
                    .as_str()
                    .and_then(|a| all.iter().position(|m| m["id"] == a))
                    .map_or(0, |i| i + 1);
                let batch: Vec<Value> = all.iter().skip(from).take(100).cloned().collect();
                let more = from + batch.len() < all.len();
                reply(&json!({ "items": batch, "steps": 1, "more": more }))
            }
            _ => reply(&json!({ "status": "completed" })),
        }
    }
}

impl EventSink for World {
    fn publish(&self, events: Vec<Event>) {
        for e in events {
            lock(&self.events).push((e.event_type.clone(), e.data.clone()));
        }
    }
}

#[derive(Debug)]
struct Service(Arc<World>);

impl InternalHandler for Service {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move { self.0.respond(op, &body) })
    }
}

pub(crate) fn brl(amount: i64) -> Value {
    json!({ "amount": amount, "currency": "BRL" })
}

/// Um pedido com uma venda de uma tigela de R$ 120,00 e R$ 18,00 de frete,
/// entregue há 2 dias.
pub(crate) fn order() -> Value {
    json!({
        "order_id": ORDER, "owner": BUYER, "number": "48301", "status": "delivered",
        "placed_at": "2026-12-01T12:00:00Z", "payment_method": "pix", "total": brl(13_800),
        "sales": [{
            "sale_id": SALE, "number": "48301-1", "storefront_id": "stf_01JC7Q",
            "storefront_name": "Ateliê Barro Vivo", "status": "delivered", "cancellable": false,
            "items": [{
                "listing_id": LISTING, "title": "Tigela de barro esmaltada", "quantity": 1,
                "unit_price": brl(12_000), "customized": false, "durable": true, "ready_stock": 3,
            }],
            "shipping_price": brl(1_800), "refunded": brl(0),
            "shipped_at": "2026-12-08T12:00:00Z", "delivered_at": "2026-12-13T15:00:00Z",
        }],
    })
}

pub(crate) struct Fixture {
    pub world: Arc<World>,
    pub clock: Arc<FixedClock>,
    pub support: Support,
}

pub(crate) fn fixture() -> Result<Fixture, String> {
    fixture_with(RULES)
}

pub(crate) fn fixture_with(rules: &str) -> Result<Fixture, String> {
    let world = Arc::new(World::default());
    lock(&world.orders).insert(ORDER.into(), order());
    let local = LocalInternal::new();
    for name in ["orders", "payments", "identity", "assistant", "media"] {
        local.register(name, Arc::new(Service(Arc::clone(&world))));
    }
    let clock = Arc::new(FixedClock::at(NOW));
    let store = MemoryStore::new().with_clock(clock.clone());
    store.set_sink(world.clone());
    Ok(Fixture {
        support: Support {
            store: Arc::new(store),
            internal: Arc::new(local),
            clock: clock.clone(),
            cursors: CursorSigner::new(b"teste"),
            rules: Arc::new(RuleStore::fixed(
                RuleBook::parse(rules).map_err(|e| e.to_string())?,
            )),
        },
        world,
        clock,
    })
}

pub(crate) fn code(p: Problem) -> String {
    p.code
}

impl Fixture {
    pub(crate) async fn internal(&self, op: &str, body: Value) -> Result<Value, String> {
        self.support.call(op, body).await.map_err(code)
    }

    pub(crate) async fn open(&self, kind: &str) -> Result<Value, String> {
        self.internal(
            "open_case",
            json!({
                "case_id": CASE, "conversation_id": CONVERSATION, "owner": { "account_id": BUYER },
                "kind": kind, "config_version": "c1", "context_version": "d1",
            }),
        )
        .await
    }

    /// Avalia com o relato dado, completando com o pedido.
    pub(crate) async fn evaluate(&self, report: Value) -> Result<Value, String> {
        self.evaluate_at(report, 1).await
    }

    pub(crate) async fn evaluate_at(&self, mut report: Value, steps: u32) -> Result<Value, String> {
        if report["order_id"].is_null() {
            report["order_id"] = json!(ORDER);
        }
        self.internal(
            "evaluate",
            json!({
                "case_id": CASE, "owner": { "account_id": BUYER }, "report": report, "steps": steps,
                "config_version": "c1", "context_version": "d1",
            }),
        )
        .await
    }

    /// Reclamação de divergência completa, com foto.
    pub(crate) async fn complain(&self) -> Result<Value, String> {
        self.open("complaint").await?;
        self.evaluate(divergence()).await
    }

    pub(crate) async fn human(&self, case_id: &str, owner: Value) -> Result<Value, String> {
        self.internal(
            "request_human",
            json!({
                "case_id": case_id, "conversation_id": CONVERSATION, "owner": owner,
                "trigger": "customer", "steps": 1, "config_version": "c1", "context_version": "d1",
            }),
        )
        .await
    }

    pub(crate) async fn case(&self) -> Result<CaseRecord, String> {
        self.support
            .load_case(CASE)
            .await
            .map(|(c, _)| c)
            .map_err(code)
    }

    pub(crate) async fn http(&self, req: Request) -> Response {
        self.support.handle(req).await
    }

    pub(crate) async fn get(&self, path: &str) -> Response {
        self.http(Request::new("GET", path).with_auth(buyer()))
            .await
    }

    pub(crate) async fn post(&self, path: &str, key: u8, body: Value) -> Response {
        self.http(
            Request::new("POST", path)
                .with_auth(buyer())
                .with_header("idempotency-key", &idempotency_key(key))
                .with_json(&body),
        )
        .await
    }

    /// Aceita a solução do tipo dado, pela rota do botão.
    pub(crate) async fn accept(&self, kind: &str, key: u8) -> Result<Response, String> {
        let case = self.case().await?;
        let offer = case
            .offers
            .iter()
            .find(|o| o.kind.as_str() == kind)
            .ok_or_else(|| format!("sem oferta {kind}"))?;
        Ok(self
            .post(
                &format!("/v1/support/cases/{CASE}/solutions/{}/accept", offer.id),
                key,
                json!({ "version": offer.version }),
            )
            .await)
    }

    pub(crate) async fn return_closed(&self, outcome: &str) -> Result<(), String> {
        let e = event(
            "orders",
            "orders.return.closed.v1",
            SALE,
            &json!({
                "return_id": "ret_1", "sale_id": SALE, "order_id": ORDER,
                "storefront_id": "stf_01JC7Q", "case_id": CASE, "outcome": outcome,
            }),
        )
        .map_err(code)?;
        ClosedReturns(self.support.clone())
            .handle(&e)
            .await
            .map_err(|e| e.to_string())
    }

    /// Quantos itens há numa partição.
    pub(crate) async fn count(&self, pk: &str) -> Result<usize, String> {
        self.support
            .store
            .query_all(pk.into(), String::new())
            .await
            .map(|i| i.len())
            .map_err(|e| e.to_string())
    }
}

pub(crate) fn divergence() -> Value {
    json!({
        "kind": "complaint", "reason": "not_as_described",
        "description": "A tigela veio azul e o anúncio mostra verde.", "upload_ids": ["upl_01JF2M"],
    })
}

pub(crate) fn buyer() -> saci_commerce_kit::auth::AuthContext {
    user_context(BUYER, 1_797_339_000, None)
}

pub(crate) fn idempotency_key(n: u8) -> String {
    format!("00000000-0000-4000-8000-0000000000{n:02}")
}

pub(crate) fn json_of(r: &Response) -> Result<Value, String> {
    serde_json::from_str(&r.body).map_err(|e| format!("{e}: {}", r.body))
}
