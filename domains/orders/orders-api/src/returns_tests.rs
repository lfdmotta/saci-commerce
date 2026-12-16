//! Cancelamento, devolução, estorno e reposição (história 09, tarefas 9 a 14).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use saci_commerce_kit::auth::user_context;
use saci_commerce_kit::clock::{FixedClock, parse_rfc3339};
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::events::{Consumer, event};
use saci_commerce_kit::http::{HttpService, Request};
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, Restricted, reply};
use saci_commerce_kit::problem::problem;
use saci_commerce_kit::store::{Item, MemoryStore, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use crate::api::Orders;
use crate::customization::ASSISTANT_OPS;
use crate::customization::tests::Sink;
use crate::internal::SaleProgress;
use crate::model::{SaleRecord, keys, sale_status as st};
use crate::returns::ReturnProgress;

const ACC: &str = "acc_01JC8Z3K4Q";
const STF: &str = "stf_01A";
const STF2: &str = "stf_01B";
/// Terça, 15 de dezembro de 2026, 10h em Brasília.
const NOW: &str = "2026-12-15T13:00:00Z";

/// Os outros domínios, com registro das chamadas e falhas combinadas.
#[derive(Debug, Default)]
struct World {
    calls: Mutex<Vec<(String, Value)>>,
    /// Quantas vezes cada operação ainda falha.
    failing: Mutex<BTreeMap<String, u32>>,
    stock: Mutex<BTreeMap<String, i64>>,
    production_days: Mutex<u64>,
}

impl World {
    fn fail(&self, op: &str, times: u32) {
        if let Ok(mut f) = self.failing.lock() {
            f.insert(op.into(), times);
        }
    }

    fn of(&self, op: &str) -> Vec<Value> {
        self.calls
            .lock()
            .map(|c| {
                c.iter()
                    .filter(|(o, _)| o == op)
                    .map(|(_, b)| b.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn put_stock(&self, listing: &str, n: i64) {
        if let Ok(mut s) = self.stock.lock() {
            s.insert(listing.into(), n);
        }
    }

    fn stock_of(&self, listing: &str) -> i64 {
        self.stock
            .lock()
            .ok()
            .and_then(|s| s.get(listing).copied())
            .unwrap_or(0)
    }

    fn refuses(&self, op: &str) -> bool {
        self.failing.lock().is_ok_and(|mut f| match f.get_mut(op) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        })
    }
}

/// O mesmo mundo responde por todos os alvos.
#[derive(Debug)]
struct Target(Arc<World>);

impl InternalHandler for Target {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            let w = &self.0;
            if w.refuses(op) {
                return Err(problem("service-unavailable"));
            }
            if let Ok(mut c) = w.calls.lock() {
                c.push((op.into(), body.clone()));
            }
            let days = w.production_days.lock().map_or(0, |d| *d);
            match op {
                "refund" => reply(
                    &json!({ "refund_id": body["refund_id"], "status": "completed", "amount": body["amount"] }),
                ),
                "create_return_label" => reply(&json!({
                    "return_id": body["return_id"], "tracking_code": "SV123456789BR", "paid_by": body["paid_by"],
                    "url": "https://files.saci.art.br/labels/returns/x.pdf?sig=1", "expires_at": NOW,
                })),
                "checkout_items" => {
                    let items: Vec<Value> = body["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|i| {
                            let id = i["listing_id"].as_str().unwrap_or_default();
                            let stock = w.stock_of(id);
                            json!({ "listing_id": id, "available": stock > 0, "stock": stock, "production_days": days, "durable": id != "lst_01PANO" })
                        })
                        .collect();
                    reply(&json!({ "items": items }))
                }
                "reserve" => {
                    let wanted = &body["items"][0];
                    let id = wanted["listing_id"].as_str().unwrap_or_default();
                    let n = wanted["quantity"].as_i64().unwrap_or(0);
                    if w.stock_of(id) < n {
                        return Err(problem("item-unavailable"));
                    }
                    w.put_stock(id, w.stock_of(id) - n);
                    reply(&json!({}))
                }
                "open_address" => reply(&json!({ "address": {
                    "kind": "brasil", "recipient": "Ana", "postal_code": "50000000", "street": "Rua A",
                    "number": "1", "city": "Recife", "state": "PE",
                } })),
                "case_evidence_url" => reply(
                    &json!({ "url": "https://files.saci.art.br/x.png?sig=1", "expires_at": NOW }),
                ),
                _ => reply(&json!({})),
            }
        })
    }
}

struct Fixture {
    orders: Orders,
    world: Arc<World>,
    clock: Arc<FixedClock>,
    sink: Arc<Sink>,
}

impl Fixture {
    fn new() -> Self {
        let world = Arc::new(World::default());
        let local = Arc::new(LocalInternal::new());
        for target in [
            "catalog", "shipping", "payments", "media", "finance", "sellers", "identity",
        ] {
            local.register(target, Arc::new(Target(world.clone())));
        }
        let epoch = parse_rfc3339(NOW)
            .and_then(|e| i64::try_from(e).ok())
            .unwrap_or(0);
        let clock = Arc::new(FixedClock::at(epoch));
        let store = MemoryStore::new().with_clock(clock.clone());
        let sink = Arc::new(Sink::default());
        store.set_sink(sink.clone());
        Self {
            orders: Orders {
                store: Arc::new(store),
                internal: local,
                clock: clock.clone(),
                cursors: CursorSigner::new(b"teste-chave-dos-cursores-0000001"),
            },
            world,
            clock,
            sink,
        }
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.sink
            .0
            .lock()
            .map(|e| {
                e.iter()
                    .filter(|(t, _)| t == kind)
                    .map(|(_, d)| d.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn call(&self, op: &str, body: Value) -> Result<Value, String> {
        InternalHandler::call(&self.orders, op, body)
            .await
            .map_err(|p| p.code)
    }

    /// Pedido com uma venda de R$ 138,00 (duas peças) e outra de R$ 60,00.
    async fn order(&self, id: &str, paid: bool) -> Result<(String, String), String> {
        self.call("create_order", json!({
            "order_id": id, "account_id": ACC, "payment_method": "pix", "address_ref": "addr_1",
            "destination": "Recife, PE", "buyer": { "first_name": "Ana", "city": "Recife", "state": "PE" },
            "lines": [
                line("lst_01TIGELA", STF, 8_000), line("lst_01CANECA", STF, 4_000),
                line("lst_01PANO", STF2, 5_000),
            ],
            "shipping": [
                { "storefront_id": STF, "service": "PAC", "price": brl(1_800), "days": { "min": 3, "max": 5 } },
                { "storefront_id": STF2, "service": "PAC", "price": brl(1_000), "days": { "min": 3, "max": 5 } },
            ],
        }))
        .await?;
        if paid {
            self.call("mark_paid", json!({ "order_id": id })).await?;
        }
        let o = self.orders.order(id).await.map_err(|p| p.code)?;
        Ok((o.sale_ids[0].clone(), o.sale_ids[1].clone()))
    }

    async fn sale(&self, id: &str) -> Result<SaleRecord, String> {
        self.orders.sale(id).await.map(|s| s.0).map_err(|p| p.code)
    }

    /// A primeira peça da venda passa a ser personalizada.
    async fn customize(&self, id: &str) -> Result<(), String> {
        let (mut s, v) = self.orders.sale(id).await.map_err(|p| p.code)?;
        s.items[0].customization = Some(json!({ "customization_id": "cus_1" }));
        let item = Item::new(keys::sale(id), keys::META, &s).map_err(|e| e.to_string())?;
        self.orders
            .store
            .write(vec![WriteOp::replace(item, v)])
            .await
            .map_err(|e| e.to_string())
    }

    async fn ship(&self, sale: &str) {
        assert_eq!(self.post(sale, "ready", &json!({})).await, 200);
        let code = json!({ "tracking_code": "SV000000001BR" });
        assert_eq!(self.post(sale, "shipment", &code).await, 200);
    }

    /// Pedido pago, enviado e entregue agora.
    async fn delivered(&self, id: &str) -> Result<String, String> {
        let (sale, _) = self.order(id, true).await?;
        self.ship(&sale).await;
        let e = event(
            "shipping",
            "shipping.tracking.updated.v1",
            &sale,
            &json!({ "sale_id": sale, "status": "delivered" }),
        )
        .map_err(|p| p.code)?;
        SaleProgress(self.orders.clone())
            .handle(&e)
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(self.sale(&sale).await?.status, st::DELIVERED);
        Ok(sale)
    }

    async fn post(&self, sale: &str, path: &str, body: &Value) -> u16 {
        self.request("POST", sale, path, STF, Some(body)).await.0
    }

    async fn request(
        &self,
        method: &str,
        sale: &str,
        path: &str,
        storefront: &str,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let mut req = artisan(
            Request::new(method, &format!("/v1/orders/me/sales/{sale}{path}")),
            storefront,
        );
        if !path.is_empty() {
            req = artisan(
                Request::new(method, &format!("/v1/orders/me/sales/{sale}/{path}")),
                storefront,
            );
        }
        if let Some(b) = body {
            req = req.with_json(b);
        }
        let res = self.orders.handle(req).await;
        (
            res.status,
            serde_json::from_str(&res.body).unwrap_or_default(),
        )
    }

    async fn moved(&self, sale: &str, ret: &str, status: &str) -> Result<(), String> {
        let e = event(
            "shipping",
            "shipping.return.updated.v1",
            ret,
            &json!({ "return_id": ret, "sale_id": sale, "status": status }),
        )
        .map_err(|p| p.code)?;
        ReturnProgress(self.orders.clone())
            .handle(&e)
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn sweep(&self) -> Result<usize, String> {
        self.orders.sweep_returns().await.map_err(|p| p.code)
    }

    async fn remind(&self) -> Result<usize, String> {
        self.orders.sweep_ship_reminders().await.map_err(|p| p.code)
    }
}

fn artisan(req: Request, storefront: &str) -> Request {
    req.with_auth(user_context(
        "acc_01ARTESA",
        0,
        Some((storefront, "owner", &[])),
    ))
}

fn brl(amount: i64) -> Value {
    json!({ "amount": amount, "currency": "BRL" })
}

fn line(listing: &str, storefront: &str, price: i64) -> Value {
    json!({
        "listing_id": listing, "title": "Peça", "storefront_id": storefront, "storefront_name": "Ateliê Barro Vivo",
        "quantity": 1, "unit_price": brl(price), "production_days": 0,
    })
}

fn open(resolution: &str, sale: &str, items: &Value, shipment: Option<(i64, &str)>) -> Value {
    let mut v = json!({
        "resolution_id": resolution, "case_id": "cas_01A", "sale_id": sale, "kind": "complaint",
        "reason": "defective", "items": items, "evidence": ["upl_01FOTO"],
    });
    if let Some((amount, trigger)) = shipment {
        v["shipment"] = json!({ "amount": brl(amount), "paid_by": "artisan", "post_within_days": 10, "refund_trigger": trigger });
    }
    v
}

fn refund(resolution: &str, sale: &str, amount: i64) -> Value {
    json!({ "resolution_id": resolution, "sale_id": sale, "amount": brl(amount) })
}

fn cancel(resolution: &str, order: &str, sale: Option<&str>) -> Value {
    let mut v = json!({ "resolution_id": resolution, "order_id": order });
    if let Some(s) = sale {
        v["sale_id"] = json!(s);
    }
    v
}

fn both() -> Value {
    json!([{ "listing_id": "lst_01TIGELA", "quantity": 1 }, { "listing_id": "lst_01CANECA", "quantity": 1 }])
}

fn refused(code: &str) -> Result<Value, String> {
    Err(code.to_owned())
}

// --- pedidos para o atendimento (tarefa 9) -----------------------------------------------------

#[tokio::test]
async fn support_orders_mostra_so_os_da_pessoa_e_sem_endereco() -> Result<(), String> {
    let f = Fixture::new();
    f.world.put_stock("lst_01TIGELA", 3);
    f.world.put_stock("lst_01CANECA", 3);
    let (sale, _) = f.order("ord_01A", true).await?;
    f.customize(&sale).await?;
    let out = f
        .call("support_orders", json!({ "account_id": ACC, "limit": 10 }))
        .await?;
    let sales = &out["items"][0]["sales"];
    assert_eq!(out["items"][0]["status"], "paid");
    let (tigela, caneca) = (&sales[0]["items"][0], &sales[0]["items"][1]);
    assert_eq!(
        (&tigela["customized"], &tigela["ready_stock"]),
        (&json!(true), &json!(0))
    );
    assert_eq!(
        (&caneca["customized"], &caneca["ready_stock"]),
        (&json!(false), &json!(3))
    );
    assert_eq!(caneca["durable"], true);
    assert_eq!(sales[1]["items"][0]["durable"], false);
    assert!(sales[0]["delivered_at"].is_null());
    let text = out.to_string();
    for secret in ["addr_1", "Recife", "Ana", "destination", "buyer", "address"] {
        assert!(!text.contains(secret), "{secret} na resposta");
    }
    // Visitante com acesso vê o dele; outra conta recebe o mesmo que inexistente.
    let guest = f
        .call(
            "support_orders",
            json!({ "guest_order_id": "ord_01A", "limit": 1 }),
        )
        .await?;
    assert_eq!(guest["items"][0]["order_id"], "ord_01A");
    for body in [
        json!({ "account_id": "acc_01OUTRA", "order_id": "ord_01A", "limit": 1 }),
        json!({ "account_id": ACC, "order_id": "ord_01NADA", "limit": 1 }),
        json!({ "guest_order_id": "ord_01NADA", "order_id": "ord_01A", "limit": 1 }),
    ] {
        assert_eq!(f.call("support_orders", body).await, refused("not-found"));
    }
    for body in [
        json!({ "account_id": ACC, "limit": 0 }),
        json!({ "account_id": ACC, "limit": 21 }),
        json!({ "limit": 1 }),
        json!({ "account_id": ACC, "guest_order_id": "ord_01A", "limit": 1 }),
        json!({ "account_id": ACC, "limit": 1, "address": true }),
    ] {
        assert_eq!(
            f.call("support_orders", body).await,
            refused("validation-failed")
        );
    }
    Ok(())
}

#[tokio::test]
async fn catalogo_fora_do_ar_vale_o_mais_favoravel() -> Result<(), String> {
    let f = Fixture::new();
    f.order("ord_01A", true).await?;
    f.world.fail("checkout_items", 1);
    let out = f
        .call("support_orders", json!({ "account_id": ACC, "limit": 1 }))
        .await?;
    let item = &out["items"][0]["sales"][1]["items"][0];
    assert_eq!(
        (&item["durable"], &item["ready_stock"]),
        (&json!(true), &json!(0))
    );
    Ok(())
}

#[tokio::test]
async fn caipora_le_pedidos_mas_nao_mexe_neles() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, _) = f.order("ord_01A", true).await?;
    let assistant = Restricted {
        inner: Arc::new(f.orders.clone()),
        ops: ASSISTANT_OPS,
    };
    let read = assistant
        .call("support_orders", json!({ "account_id": ACC, "limit": 1 }))
        .await;
    assert!(read.is_ok());
    for (op, body) in [
        ("cancel_sale", cancel("res_01A", "ord_01A", None)),
        ("open_return", open("res_01A", &sale, &both(), None)),
        ("refund_sale", refund("res_01A", &sale, 100)),
    ] {
        assert!(assistant.call(op, body).await.is_err(), "{op}");
    }
    assert_eq!(f.sale(&sale).await?.status, st::IN_PRODUCTION);
    Ok(())
}

// --- produção e lembrete (tarefa 10) -----------------------------------------------------------

#[tokio::test]
async fn producao_grava_data_e_autor_so_da_vitrine_dona() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, _) = f.order("ord_01A", true).await?;
    let other = f.request("POST", &sale, "production", STF2, None).await;
    assert_eq!(other.0, 404);
    assert_eq!(f.sale(&sale).await?.production_started_at, None);
    let (status, body) = f.request("POST", &sale, "production", STF, None).await;
    assert_eq!(status, 200);
    let first = f.sale(&sale).await?;
    assert_eq!(
        body["production_started_at"],
        json!(first.production_started_at)
    );
    assert_eq!(first.production_started_by.as_deref(), Some("acc_01ARTESA"));
    // Repetir não muda a data; pronta também não.
    f.clock.advance(3_600);
    assert_eq!(
        f.request("POST", &sale, "production", STF, None).await.0,
        200
    );
    assert_eq!(f.post(&sale, "ready", &json!({})).await, 200);
    assert_eq!(
        f.sale(&sale).await?.production_started_at,
        first.production_started_at
    );
    // Fora de produção: recusa.
    assert_eq!(
        f.request("POST", &sale, "production", STF, None).await.0,
        409
    );
    Ok(())
}

#[tokio::test]
async fn pronta_sem_marca_tambem_registra_a_producao() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, _) = f.order("ord_01A", true).await?;
    assert_eq!(f.post(&sale, "ready", &json!({})).await, 200);
    assert!(f.sale(&sale).await?.production_started_at.is_some());
    Ok(())
}

#[tokio::test]
async fn lembrete_sai_uma_vez_e_so_para_quem_nao_enviou() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, other) = f.order("ord_01A", true).await?;
    assert_eq!(f.remind().await?, 0);
    f.ship(&sale).await;
    // Prazo em 2 dias úteis: o lembrete é amanhã.
    f.clock.advance(86_400);
    assert_eq!(f.remind().await?, 1);
    assert_eq!(f.remind().await?, 0);
    let sent = f.events("orders.sale.due_soon.v1");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["sale_id"], other.as_str());
    assert!(
        sent[0]["ship_by"]
            .as_str()
            .is_some_and(|d| d.starts_with("2026-12-17"))
    );
    Ok(())
}

// --- cancelamento (tarefa 11) ------------------------------------------------------------------

#[tokio::test]
async fn cancela_pedido_nao_pago_inteiro() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, other) = f.order("ord_01A", false).await?;
    // Uma parte só de um pedido não pago não se cancela: o pagamento é um.
    assert_eq!(
        f.call("cancel_sale", cancel("res_01X", "ord_01A", Some(&sale)))
            .await,
        refused("sale-not-cancellable")
    );
    let out = f
        .call("cancel_sale", cancel("res_01A", "ord_01A", None))
        .await?;
    assert_eq!(out["sale_ids"], json!([sale, other]));
    assert_eq!(out["refund"], json!({ "status": "none", "amount": brl(0) }));
    for op in ["refund", "restock", "void_label"] {
        assert!(f.world.of(op).is_empty(), "{op}");
    }
    assert_eq!(f.events("orders.sale.cancelled.v1").len(), 2);
    // O pagamento que chega depois não ressuscita o pedido.
    let paid = f
        .call("mark_paid", json!({ "order_id": "ord_01A" }))
        .await?;
    assert_eq!(paid["order"]["status"], "cancelled");
    Ok(())
}

#[tokio::test]
async fn cancela_a_parte_paga_de_uma_vitrine() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, other) = f.order("ord_01A", true).await?;
    // Peça comum: pronta, mas não enviada, ainda dá.
    assert_eq!(f.post(&sale, "ready", &json!({})).await, 200);
    let req = cancel("res_01A", "ord_01A", Some(&sale));
    let out = f.call("cancel_sale", req.clone()).await?;
    assert_eq!(out["sale_ids"], json!([sale]));
    assert_eq!(
        out["refund"],
        json!({ "status": "completed", "amount": brl(13_800) })
    );
    assert_eq!(f.world.of("void_label").len(), 1);
    assert_eq!(f.world.of("restock").len(), 2);
    let asked = &f.world.of("refund")[0];
    assert_eq!(
        (&asked["sale_id"], &asked["source"]),
        (&json!(sale), &json!("support"))
    );
    // Repetição: a mesma resposta, nada de novo.
    assert_eq!(f.call("cancel_sale", req).await?, out);
    assert_eq!(f.world.of("refund").len(), 1);
    assert_eq!(f.events("orders.sale.cancelled.v1").len(), 1);
    assert_eq!(f.sale(&other).await?.status, st::IN_PRODUCTION);
    // O resto do pedido segue, e o anúncio da parte cancelada está livre.
    let view = f
        .call("order_status", json!({ "order_id": "ord_01A" }))
        .await?;
    assert_eq!(view["order"]["status"], "paid");
    let held = f
        .call(
            "listing_has_open_orders",
            json!({ "listing_id": "lst_01TIGELA" }),
        )
        .await?;
    assert_eq!(held["open"], false);
    // A mesma resolução não serve a outra venda; outra resolução vê a situação real.
    assert_eq!(
        f.call("cancel_sale", cancel("res_01A", "ord_01A", Some(&other)))
            .await,
        refused("validation-failed")
    );
    assert_eq!(
        f.call("cancel_sale", cancel("res_01B", "ord_01A", Some(&sale)))
            .await,
        refused("sale-not-cancellable")
    );
    assert_eq!(
        f.call(
            "cancel_sale",
            cancel("res_01B", "ord_01A", Some("sal_01NADA"))
        )
        .await,
        refused("not-found")
    );
    // O resto: agora o pedido inteiro está cancelado.
    let rest = f
        .call("cancel_sale", cancel("res_01C", "ord_01A", None))
        .await?;
    assert_eq!(rest["refund"]["amount"], brl(6_000));
    let view = f
        .call("order_status", json!({ "order_id": "ord_01A" }))
        .await?;
    assert_eq!(view["order"]["status"], "cancelled");
    Ok(())
}

#[tokio::test]
async fn personalizada_cancela_so_antes_da_producao() -> Result<(), String> {
    let f = Fixture::new();
    // Antes do início da produção: cancela, e só a peça comum volta ao estoque.
    let (sale, _) = f.order("ord_01A", true).await?;
    f.customize(&sale).await?;
    f.call("cancel_sale", cancel("res_01A", "ord_01A", Some(&sale)))
        .await?;
    let back: Vec<Value> = f
        .world
        .of("restock")
        .iter()
        .map(|b| b["listing_id"].clone())
        .collect();
    assert_eq!(back, [json!("lst_01CANECA")]);
    // Em produção, pronta ou enviada: recusa com a situação real.
    let (sale, _) = f.order("ord_01B", true).await?;
    f.customize(&sale).await?;
    f.orders
        .start_production(&sale, "acc_01ARTESA")
        .await
        .map_err(|p| p.code)?;
    for (resolution, status, next) in [
        ("res_02A", st::IN_PRODUCTION, "ready"),
        ("res_02B", st::AWAITING_SHIPMENT, "shipment"),
        ("res_02C", st::SHIPPED, ""),
    ] {
        let p = InternalHandler::call(
            &f.orders,
            "cancel_sale",
            cancel(resolution, "ord_01B", Some(&sale)),
        )
        .await
        .err()
        .ok_or("deveria recusar")?;
        let body = serde_json::to_value(&p).map_err(|e| e.to_string())?;
        assert_eq!(
            (p.code.as_str(), &body["sale_status"]),
            ("sale-not-cancellable", &json!(status))
        );
        if !next.is_empty() {
            let code = json!({ "tracking_code": "SV000000001BR" });
            assert_eq!(f.post(&sale, next, &code).await, 200);
        }
    }
    Ok(())
}

#[tokio::test]
async fn cancelamento_com_payments_fora_e_retomado() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, _) = f.order("ord_01A", true).await?;
    f.world.fail("refund", 2);
    let req = cancel("res_01A", "ord_01A", Some(&sale));
    for _ in 0..2 {
        assert_eq!(
            f.call("cancel_sale", req.clone()).await,
            refused("service-unavailable")
        );
        // O cancelamento vale desde já.
        assert_eq!(f.sale(&sale).await?.status, st::CANCELLED);
    }
    let out = f.call("cancel_sale", req).await?;
    assert_eq!(out["refund"]["status"], "completed");
    assert_eq!(f.world.of("refund").len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelar_e_enviar_ao_mesmo_tempo_um_so_vence() -> Result<(), String> {
    let f = Fixture::new();
    let mut cancelled = 0;
    for n in 0..100 {
        let order = format!("ord_01N{n}");
        let (sale, _) = f.order(&order, true).await?;
        assert_eq!(f.post(&sale, "ready", &json!({})).await, 200);
        let body = cancel(&format!("res_01N{n}"), &order, Some(&sale));
        let orders = f.orders.clone();
        let a = tokio::spawn(async move {
            InternalHandler::call(&orders, "cancel_sale", body)
                .await
                .is_ok()
        });
        let orders = f.orders.clone();
        let req = artisan(
            Request::new("POST", &format!("/v1/orders/me/sales/{sale}/shipment")),
            STF,
        )
        .with_json(&json!({ "tracking_code": "SV000000001BR" }));
        let b = tokio::spawn(async move { orders.handle(req).await.status == 200 });
        let (a, b) = (
            a.await.map_err(|e| e.to_string())?,
            b.await.map_err(|e| e.to_string())?,
        );
        assert!(a ^ b, "execução {n}: cancelou {a}, enviou {b}");
        let wins = if a { st::CANCELLED } else { st::SHIPPED };
        assert_eq!(f.sale(&sale).await?.status, wins);
        cancelled += usize::from(a);
    }
    assert_eq!(f.world.of("refund").len(), cancelled);
    Ok(())
}

// --- devolução e estorno (tarefas 12 e 13) -----------------------------------------------------

#[tokio::test]
async fn reclamacao_retem_e_vira_remessa_com_estorno_na_postagem() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    let hold = f
        .call("open_return", open("res_01A", &sale, &both(), None))
        .await?;
    assert_eq!(
        hold,
        json!({ "return_id": "ret_01A", "sale_id": sale, "status": "disputed" })
    );
    let shipped = open("res_01B", &sale, &both(), Some((13_800, "posted")));
    let ship = f.call("open_return", shipped.clone()).await?;
    assert_eq!(
        (&ship["return_id"], &ship["status"]),
        (&json!("ret_01A"), &json!("awaiting_post"))
    );
    assert!(
        ship["post_by"]
            .as_str()
            .is_some_and(|d| d.starts_with("2026-12-25T13:00:00"))
    );
    assert!(ship["label_url"].is_string());
    assert_eq!(f.world.of("create_return_label")[0]["valid_days"], 20);
    // Repetir qualquer uma devolve o mesmo estado, sem outro evento.
    assert_eq!(f.call("open_return", shipped).await?, ship);
    let again = f
        .call("open_return", open("res_01A", &sale, &both(), None))
        .await?;
    assert_eq!(again["status"], "awaiting_post");
    assert_eq!(f.events("orders.return.opened.v1").len(), 1);
    // Com a remessa em curso, não cabe outro estorno.
    assert_eq!(
        f.call("refund_sale", refund("res_01C", &sale, 100)).await,
        refused("solution-not-allowed")
    );
    assert_eq!(f.world.of("refund"), [] as [serde_json::Value; 0]);
    f.moved(&sale, "ret_01A", "posted").await?;
    f.moved(&sale, "ret_01A", "in_transit").await?;
    assert_eq!(f.world.of("refund").len(), 1);
    assert_eq!(f.world.of("refund")[0]["amount"], brl(13_800));
    assert_eq!(
        f.events("orders.return.closed.v1"),
        [] as [serde_json::Value; 0]
    );
    // Dispensar agora deixaria a pessoa sem peça: recusado.
    let dismiss = json!({ "resolution_id": "res_01D", "sale_id": sale, "outcome": "dismissed" });
    assert_eq!(
        f.call("close_return", dismiss).await,
        refused("invalid-state")
    );
    for status in ["received", "received", "posted"] {
        f.moved(&sale, "ret_01A", status).await?;
    }
    let closed = f.events("orders.return.closed.v1");
    assert_eq!(closed.len(), 1);
    assert_eq!(
        (&closed[0]["outcome"], &closed[0]["case_id"]),
        (&json!("refunded"), &json!("cas_01A"))
    );
    assert_eq!(f.world.of("refund").len(), 1);
    let end = f.sale(&sale).await?;
    assert_eq!((end.status.as_str(), end.refunded), (st::RETURNED, 13_800));
    Ok(())
}

#[tokio::test]
async fn estorno_na_conferencia_quando_a_regra_manda() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    // Só a tigela: R$ 80,00 e 2/3 do frete de R$ 18,00.
    let items = json!([{ "listing_id": "lst_01TIGELA", "quantity": 1 }]);
    for wrong in [8_000, 9_199, 9_201, 13_800] {
        assert_eq!(
            f.call(
                "open_return",
                open("res_01A", &sale, &items, Some((wrong, "received")))
            )
            .await,
            refused("validation-failed")
        );
    }
    f.call(
        "open_return",
        open("res_01A", &sale, &items, Some((9_200, "received"))),
    )
    .await?;
    f.moved(&sale, "ret_01A", "posted").await?;
    assert_eq!(f.world.of("refund"), [] as [serde_json::Value; 0]);
    // O meio de pagamento cai na conferência: o evento volta e termina.
    f.world.fail("refund", 1);
    assert!(f.moved(&sale, "ret_01A", "received").await.is_err());
    assert_eq!(
        f.events("orders.return.closed.v1"),
        [] as [serde_json::Value; 0]
    );
    f.moved(&sale, "ret_01A", "received").await?;
    assert_eq!(f.world.of("refund")[0]["amount"], brl(9_200));
    assert_eq!(
        f.events("orders.return.closed.v1")[0]["outcome"],
        "partially_refunded"
    );
    // Parte devolvida: a venda volta a entregue, e o resto vai à vitrine.
    let end = f.sale(&sale).await?;
    assert_eq!((end.status.as_str(), end.refunded), (st::DELIVERED, 9_200));
    Ok(())
}

#[tokio::test]
async fn etiqueta_nao_usada_tem_segundo_prazo_e_so_depois_encerra() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    let req = open("res_01A", &sale, &both(), Some((13_800, "posted")));
    f.call("open_return", req).await?;
    f.clock.advance(10 * 86_400 - 1);
    assert_eq!(f.sweep().await?, 0);
    f.clock.advance(1);
    assert_eq!(f.sweep().await?, 1);
    let r = f.sale(&sale).await?.returns[0].clone();
    assert!(r.second_term && r.status == "awaiting_post");
    assert!(r.post_by.is_some_and(|d| d.starts_with("2027-01-04")));
    assert_eq!(f.sweep().await?, 0);
    f.clock.advance(10 * 86_400);
    assert_eq!(f.sweep().await?, 1);
    assert_eq!(
        f.events("orders.return.closed.v1")[0]["outcome"],
        "dismissed"
    );
    assert_eq!(f.sale(&sale).await?.status, st::DELIVERED);
    assert_eq!(f.world.of("refund"), [] as [serde_json::Value; 0]);
    assert_eq!(f.sweep().await?, 0);
    Ok(())
}

#[tokio::test]
async fn etiqueta_que_falha_e_emitida_na_repeticao() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    f.world.fail("create_return_label", 1);
    let req = open("res_01A", &sale, &both(), Some((13_800, "posted")));
    assert_eq!(
        f.call("open_return", req.clone()).await,
        refused("service-unavailable")
    );
    assert_eq!(
        f.call("open_return", req).await?["tracking_code"],
        "SV123456789BR"
    );
    assert_eq!(f.sale(&sale).await?.returns.len(), 1);
    assert_eq!(f.events("orders.return.opened.v1").len(), 1);
    // `support_orders` de um pedido traz a etiqueta; a lista, só a situação.
    let one = f
        .call(
            "support_orders",
            json!({ "account_id": ACC, "order_id": "ord_01A", "limit": 1 }),
        )
        .await?;
    assert!(one["items"][0]["sales"][0]["return"]["label_url"].is_string());
    let many = f
        .call("support_orders", json!({ "account_id": ACC, "limit": 5 }))
        .await?;
    assert!(many["items"][0]["sales"][0]["return"]["label_url"].is_null());
    Ok(())
}

#[tokio::test]
async fn retencao_nao_para_a_venda_que_ainda_nao_chegou() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, _) = f.order("ord_01A", true).await?;
    let mut hold = open("res_01A", &sale, &both(), None);
    hold["kind"] = json!("billing");
    hold["reason"] = json!("wrong_charge");
    f.call("open_return", hold).await?;
    // A vitrine continua trabalhando, com o repasse retido.
    assert_eq!(f.post(&sale, "ready", &json!({})).await, 200);
    assert_eq!(f.events("orders.return.opened.v1").len(), 1);
    // Cobrança indevida estornada por inteiro: a peça continua com quem comprou.
    f.call("refund_sale", refund("res_01B", &sale, 13_800))
        .await?;
    assert_eq!(f.sale(&sale).await?.status, st::AWAITING_SHIPMENT);
    // Venda não paga nunca abre devolução.
    let (unpaid, _) = f.order("ord_01B", false).await?;
    assert_eq!(
        f.call("open_return", open("res_02A", &unpaid, &both(), None))
            .await,
        refused("invalid-state")
    );
    Ok(())
}

#[tokio::test]
async fn devolucao_de_outro_atendimento_e_recusada() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    f.call("open_return", open("res_01A", &sale, &both(), None))
        .await?;
    let mut other = open("res_01B", &sale, &both(), None);
    other["case_id"] = json!("cas_01B");
    assert_eq!(
        f.call("open_return", other.clone()).await,
        refused("invalid-state")
    );
    let close = json!({ "resolution_id": "res_01C", "sale_id": sale, "outcome": "dismissed" });
    for _ in 0..2 {
        assert_eq!(
            f.call("close_return", close.clone()).await?["status"],
            "closed"
        );
    }
    assert_eq!(f.events("orders.return.closed.v1").len(), 1);
    // Encerrada, outro atendimento abre uma nova, com outro id.
    assert_eq!(f.call("open_return", other).await?["return_id"], "ret_01B");
    assert_eq!(f.sale(&sale).await?.returns.len(), 2);
    Ok(())
}

#[tokio::test]
async fn reembolso_parcial_uma_vez_e_nunca_acima_do_pago() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    f.call("open_return", open("res_01A", &sale, &both(), None))
        .await?;
    f.world.fail("refund", 1);
    let req = refund("res_01B", &sale, 3_600);
    assert_eq!(
        f.call("refund_sale", req.clone()).await,
        refused("service-unavailable")
    );
    // Já reservado: outro pedido não passa do teto enquanto este não termina.
    assert_eq!(f.sale(&sale).await?.refunded, 3_600);
    let out = f.call("refund_sale", req.clone()).await?;
    assert_eq!(
        out["refund"],
        json!({ "status": "completed", "amount": brl(3_600) })
    );
    assert_eq!(f.call("refund_sale", req).await?, out);
    assert_eq!(f.world.of("refund").len(), 1);
    assert_eq!(
        f.events("orders.return.closed.v1")[0]["outcome"],
        "partially_refunded"
    );
    assert_eq!(f.sale(&sale).await?.status, st::DELIVERED);
    for (resolution, amount, code) in [
        // 13.800 pagos − 3.600 estornados = 10.200.
        ("res_01C", 10_201, "solution-not-allowed"),
        ("res_01D", 0, "validation-failed"),
        ("res_01E", -5, "validation-failed"),
        // A mesma resolução com outro valor.
        ("res_01B", 3_601, "validation-failed"),
        ("cas_01F", 10, "validation-failed"),
    ] {
        assert_eq!(
            f.call("refund_sale", refund(resolution, &sale, amount))
                .await,
            refused(code),
            "{resolution}"
        );
    }
    f.call("refund_sale", refund("res_01G", &sale, 10_200))
        .await?;
    assert_eq!(f.sale(&sale).await?.refunded, 13_800);
    Ok(())
}

#[tokio::test]
async fn nao_chegou_e_foi_estornada_vira_devolvida() -> Result<(), String> {
    let f = Fixture::new();
    let (sale, _) = f.order("ord_01A", true).await?;
    f.ship(&sale).await;
    let mut hold = open("res_01A", &sale, &both(), None);
    hold["reason"] = json!("not_received");
    f.call("open_return", hold).await?;
    assert_eq!(f.sale(&sale).await?.status, st::SHIPPED);
    f.call("refund_sale", refund("res_01B", &sale, 13_800))
        .await?;
    assert_eq!(f.sale(&sale).await?.status, st::RETURNED);
    Ok(())
}

#[tokio::test]
async fn a_vitrine_ve_motivo_valor_e_fotos_so_da_sua_venda() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    let req = open("res_01A", &sale, &both(), Some((13_800, "posted")));
    f.call("open_return", req).await?;
    let (_, body) = f.request("GET", &sale, "", STF, None).await;
    assert_eq!(body["return"]["reason"], "defective");
    assert_eq!(body["return"]["amount"], brl(13_800));
    assert!(!body["return"].to_string().contains("cas_01A"));
    for (upload, storefront, status) in [
        ("upl_01FOTO", STF, 200),
        ("upl_01OUTRA", STF, 404),
        ("upl_01FOTO", STF2, 404),
    ] {
        let path = format!("evidence/{upload}");
        let got = f.request("GET", &sale, &path, storefront, None).await.0;
        assert_eq!(got, status, "{upload} {storefront}");
    }
    let seen = f.world.of("case_evidence_url");
    assert_eq!((seen.len(), &seen[0]["viewer"]), (1, &json!(STF)));
    Ok(())
}

// --- reposição (tarefa 14) ---------------------------------------------------------------------

#[tokio::test]
async fn reposicao_com_preco_zero_entra_em_a_fazer() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    f.world.put_stock("lst_01TIGELA", 1);
    f.call("open_return", open("res_01A", &sale, &both(), None))
        .await?;
    let items = json!([{ "listing_id": "lst_01TIGELA", "quantity": 1 }]);
    let req = json!({ "resolution_id": "res_01B", "sale_id": sale, "items": items });
    let out = f.call("create_replacement", req.clone()).await?;
    assert_eq!(
        out,
        json!({ "resolution_id": "res_01B", "sale_id": "sal_01B", "original_sale_id": sale })
    );
    assert_eq!(f.call("create_replacement", req).await?, out);
    let new = f.sale("sal_01B").await?;
    assert_eq!((new.paid(), new.status.as_str()), (0, st::IN_PRODUCTION));
    assert_eq!(new.replacement_of.as_deref(), Some(sale.as_str()));
    assert_eq!(f.world.stock_of("lst_01TIGELA"), 0);
    assert_eq!(f.world.of("reserve").len(), 1);
    assert_eq!(
        f.events("orders.return.closed.v1")[0]["outcome"],
        "replaced"
    );
    let order = f.orders.order("ord_01A").await.map_err(|p| p.code)?;
    assert_eq!(order.sale_ids.len(), 3);
    let req = artisan(
        Request::new("GET", "/v1/orders/me/sales?group=a-fazer"),
        STF,
    );
    let list: Value =
        serde_json::from_str(&f.orders.handle(req).await.body).map_err(|e| e.to_string())?;
    assert_eq!(list["items"][0]["replacement_of"], sale.as_str());
    // Com estoque, a segunda reposição da mesma venda também é recusada.
    f.world.put_stock("lst_01TIGELA", 1);
    let twice = json!({ "resolution_id": "res_01D", "sale_id": sale, "items": items });
    assert_eq!(
        f.call("create_replacement", twice).await,
        refused("solution-not-allowed")
    );
    let released = f.world.of("release");
    assert_eq!(released[0]["order_id"], "res_01D", "a reserva foi solta");
    f.world.put_stock("lst_01TIGELA", 0);
    // Sem estoque: recusa, e nada é criado.
    let none = json!({ "resolution_id": "res_01C", "sale_id": sale, "items": items });
    assert_eq!(
        f.call("create_replacement", none).await,
        refused("solution-not-allowed")
    );
    Ok(())
}

#[tokio::test]
async fn reposicao_so_de_pronta_entrega_e_peca_comum() -> Result<(), String> {
    let f = Fixture::new();
    let sale = f.delivered("ord_01A").await?;
    f.world.put_stock("lst_01TIGELA", 5);
    let ask = |n: u32, listing: &str, quantity: u32| {
        json!({
            "resolution_id": format!("res_0{n}"), "sale_id": sale,
            "items": [{ "listing_id": listing, "quantity": quantity }],
        })
    };
    let made_to_order = |days: u64| {
        if let Ok(mut d) = f.world.production_days.lock() {
            *d = days;
        }
    };
    assert_eq!(
        f.call("create_replacement", ask(1, "lst_01OUTRA", 1)).await,
        refused("validation-failed")
    );
    assert_eq!(
        f.call("create_replacement", ask(2, "lst_01TIGELA", 2))
            .await,
        refused("validation-failed")
    );
    made_to_order(7);
    assert_eq!(
        f.call("create_replacement", ask(3, "lst_01TIGELA", 1))
            .await,
        refused("solution-not-allowed")
    );
    made_to_order(0);
    f.customize(&sale).await?;
    assert_eq!(
        f.call("create_replacement", ask(4, "lst_01TIGELA", 1))
            .await,
        refused("solution-not-allowed")
    );
    assert_eq!(f.world.of("reserve"), [] as [serde_json::Value; 0]);
    Ok(())
}

#[test]
fn resolucao_invalida_nao_gera_id() {
    for bad in ["", "res_", "cas_01A", "res_01#A", "res-01A"] {
        assert!(super::derived("ret", bad).is_err(), "{bad}");
    }
    assert_eq!(
        super::derived("ret", "res_01A").ok().as_deref(),
        Some("ret_01A")
    );
}
