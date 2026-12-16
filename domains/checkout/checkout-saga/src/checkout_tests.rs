//! A compra com peça personalizada (história 08, tarefas 29 e 30).

use std::sync::{Arc, Mutex};

use saci_commerce_kit::auth::user_context;
use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::events::{Consumer, event};
use saci_commerce_kit::http::{HttpService, Request, Response};
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
use saci_commerce_kit::jwt::Es256Key;
use saci_commerce_kit::problem::problem;
use saci_commerce_kit::store::MemoryStore;
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use super::{CancelledOrders, Checkout, PaymentEvents};

const PANO: &str = "lst_01JEX0PANO";
const STF: &str = "stf_01JC7Q";
const BUYER: &str = "acc_01JC8Z3K4Q";

/// O mundo à volta da saga: as respostas e o registro das chamadas.
#[derive(Debug, Default)]
struct World {
    calls: Mutex<Vec<(String, String, Value)>>,
    sold_out: Mutex<bool>,
    not_approved: Mutex<bool>,
    keep_fails: Mutex<bool>,
    /// O atendimento cancelou o pedido (história 09).
    cancelled: Mutex<bool>,
    charge: Mutex<Option<String>>,
}

impl World {
    fn calls(&self, target: &str, op: &str) -> Vec<Value> {
        self.calls
            .lock()
            .map(|c| {
                c.iter()
                    .filter(|(t, o, _)| t == target && o == op)
                    .map(|(_, _, b)| b.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn flag(m: &Mutex<bool>) -> bool {
        m.lock().is_ok_and(|v| *v)
    }
}

#[derive(Debug)]
struct Service(&'static str, Arc<World>);

impl InternalHandler for Service {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            let w = &self.1;
            if let Ok(mut c) = w.calls.lock() {
                c.push((self.0.to_owned(), op.to_owned(), body.clone()));
            }
            match (self.0, op) {
                ("identity", "account_profile") => {
                    reply(&json!({ "email_verified": true, "name": "Ana Souza" }))
                }
                ("identity", "put_address") => reply(&json!({ "ref": "addr_1" })),
                ("catalog", "checkout_items") => {
                    let sold_out = World::flag(&w.sold_out);
                    let items: Vec<Value> = body["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|i| {
                            json!({
                                "listing_id": i["listing_id"], "available": !sold_out, "title": "Pano de prato pintado à mão",
                                "storefront_id": STF, "storefront_name": "Ateliê Barro Vivo",
                                "unit_price": { "amount": 4800, "currency": "BRL" }, "production_days": 5,
                            })
                        })
                        .collect();
                    reply(&json!({ "items": items }))
                }
                ("shipping", "quote") => {
                    reply(&json!({ "items": [{ "artisan_id": STF, "service": "PAC",
                    "price": { "amount": 1500, "currency": "BRL" }, "days": { "min": 3, "max": 5 } }] }))
                }
                ("orders", "customizations_for_checkout") => {
                    if World::flag(&w.not_approved) {
                        return Err(problem("customization-not-approved"));
                    }
                    let items: Vec<Value> = body["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|i| {
                            json!({
                                "customization_id": i["customization_id"], "listing_id": i["listing_id"], "storefront_id": STF,
                                "quantity": i["quantity"], "unit_price": { "amount": 6200, "currency": "BRL" },
                                "production_days": 12, "specification": { "options": [], "instructions": [] },
                            })
                        })
                        .collect();
                    reply(&json!({ "items": items }))
                }
                ("orders", "create_order") => {
                    if World::flag(&w.keep_fails) {
                        return Err(problem("service-unavailable"));
                    }
                    reply(&json!({ "order": { "id": body["order_id"] } }))
                }
                ("orders", "mark_paid" | "cancel") => {
                    let status = if World::flag(&w.cancelled) {
                        "cancelled"
                    } else {
                        "paid"
                    };
                    reply(&json!({ "order": { "id": body["order_id"], "status": status } }))
                }
                ("payments", "charge") => {
                    let status = w
                        .charge
                        .lock()
                        .ok()
                        .and_then(|c| c.clone())
                        .unwrap_or_else(|| "authorized".into());
                    reply(
                        &json!({ "status": status, "pix": { "code": "0002", "expires_at": "2026-12-10T12:20:00Z" } }),
                    )
                }
                _ => reply(&json!({})),
            }
        })
    }
}

fn checkout(world: &Arc<World>) -> Result<Checkout, String> {
    let local = Arc::new(LocalInternal::new());
    for name in [
        "identity", "catalog", "shipping", "orders", "payments", "media",
    ] {
        local.register(name, Arc::new(Service(name, Arc::clone(world))));
    }
    let (key, _) = Es256Key::generate("teste").map_err(|e| e.to_string())?;
    Ok(Checkout {
        store: Arc::new(MemoryStore::new()),
        internal: local,
        clock: Arc::new(FixedClock::at(1_796_904_000)),
        guest_signer: Arc::new(key),
        guest_issuer: "saci-teste".into(),
        guest_audience: "saci".into(),
        guest_ttl_secs: 86_400,
    })
}

/// Uma comum (R$ 48,00) e uma personalizada (R$ 62,00) do mesmo pano, com
/// R$ 15,00 de frete.
fn body(total: i64) -> Value {
    json!({
        "items": [
            { "listing_id": PANO, "quantity": 1 },
            { "listing_id": PANO, "quantity": 1, "customization": { "id": "cus_01A", "claim_token": "cl_teste" } },
        ],
        "shipping_address": { "kind": "brasil", "recipient": "Ana Souza", "postal_code": "50050000", "street": "Rua da Aurora", "number": "10", "neighborhood": "Boa Vista", "city": "Recife", "state": "PE" },
        "payment": { "method": "credito", "card_token": "tok_teste" },
        "expected_total": { "amount": total, "currency": "BRL" },
    })
}

async fn post(c: &Checkout, body: &Value, key: u8) -> Response {
    c.handle(
        Request::new("POST", "/v1/checkout")
            .with_header(
                "idempotency-key",
                &format!("00000000-0000-4000-8000-0000000000{key:02}"),
            )
            .with_json(body)
            .with_auth(user_context(BUYER, 1_796_904_000, None)),
    )
    .await
}

#[tokio::test]
async fn mesma_peca_comum_e_personalizada_fecha_total_e_divisao() -> Result<(), String> {
    let w = Arc::new(World::default());
    let c = checkout(&w)?;
    let r = post(&c, &body(4800 + 6200 + 1500), 1).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let charge = w.calls("payments", "charge");
    assert_eq!(charge.len(), 1);
    assert_eq!(charge[0]["amount"]["amount"], 12_500);
    assert_eq!(
        charge[0]["splits"],
        json!([{ "storefront_id": STF, "amount": { "amount": 12_500, "currency": "BRL" } }])
    );
    let order = w.calls("orders", "create_order");
    let lines = order[0]["lines"].as_array().ok_or("linhas")?;
    assert_eq!(lines[0]["unit_price"]["amount"], 4800);
    assert!(lines[0].get("customization_id").is_none());
    assert_eq!(
        (
            lines[1]["unit_price"]["amount"].as_i64(),
            lines[1]["production_days"].as_u64()
        ),
        (Some(6200), Some(12))
    );
    assert_eq!(lines[1]["customization_id"], "cus_01A");
    // O orders confere o comprovante; catalog e shipping nunca veem o cus_.
    let asked = w.calls("orders", "customizations_for_checkout");
    assert_eq!(asked[0]["items"][0]["claim_token"], "cl_teste");
    assert_eq!(asked[0]["account_id"], BUYER);
    for (t, op) in [
        ("catalog", "checkout_items"),
        ("catalog", "reserve"),
        ("shipping", "quote"),
    ] {
        assert!(!w.calls(t, op)[0].to_string().contains("cus_"), "{t}.{op}");
    }
    // A reserva soma a peça.
    assert_eq!(
        w.calls("catalog", "reserve")[0]["items"],
        json!([{ "listing_id": PANO, "quantity": 2 }])
    );
    Ok(())
}

#[tokio::test]
async fn total_pelo_preco_do_anuncio_e_recusado() -> Result<(), String> {
    let w = Arc::new(World::default());
    let c = checkout(&w)?;
    let r = post(&c, &body(4800 + 4800 + 1500), 1).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("price-changed"));
    assert_eq!(w.calls("payments", "charge"), [] as [Value; 0]);
    Ok(())
}

#[tokio::test]
async fn so_approved_chega_a_cobranca() -> Result<(), String> {
    let w = Arc::new(World::default());
    *w.not_approved.lock().map_err(|e| e.to_string())? = true;
    let c = checkout(&w)?;
    let r = post(&c, &body(12_500), 1).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("customization-not-approved"));
    for (t, op) in [
        ("catalog", "reserve"),
        ("orders", "create_order"),
        ("payments", "charge"),
    ] {
        assert_eq!(w.calls(t, op), [] as [Value; 0], "{t}.{op} sem aceite");
    }
    Ok(())
}

#[tokio::test]
async fn falha_da_guarda_da_imagem_cancela_sem_cobrar() -> Result<(), String> {
    let w = Arc::new(World::default());
    *w.keep_fails.lock().map_err(|e| e.to_string())? = true;
    let c = checkout(&w)?;
    let r = post(&c, &body(12_500), 1).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(w.calls("payments", "charge"), [] as [Value; 0]);
    assert_eq!(w.calls("catalog", "release").len(), 1);
    assert_eq!(w.calls("orders", "cancel").len(), 1);
    Ok(())
}

#[tokio::test]
async fn peca_esgotada_depois_do_aceite_e_recusada_sem_cobranca() -> Result<(), String> {
    let w = Arc::new(World::default());
    *w.sold_out.lock().map_err(|e| e.to_string())? = true;
    let c = checkout(&w)?;
    let r = post(&c, &body(12_500), 1).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("item-unavailable"));
    assert_eq!(
        w.calls("orders", "customizations_for_checkout"),
        [] as [Value; 0]
    );
    assert_eq!(w.calls("payments", "charge"), [] as [Value; 0]);
    Ok(())
}

#[tokio::test]
async fn o_mesmo_cus_duas_vezes_na_sacola_e_recusado() -> Result<(), String> {
    let w = Arc::new(World::default());
    let c = checkout(&w)?;
    let mut b = body(12_500);
    b["items"][0] = b["items"][1].clone();
    let r = post(&c, &b, 1).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(w.calls("catalog", "checkout_items"), [] as [Value; 0]);
    Ok(())
}

#[tokio::test]
async fn cartao_recusado_cancela_o_pedido_para_devolver_o_cus() -> Result<(), String> {
    let w = Arc::new(World::default());
    *w.charge.lock().map_err(|e| e.to_string())? = Some("declined".into());
    let c = checkout(&w)?;
    let r = post(&c, &body(12_500), 1).await;
    assert_eq!(r.status, 402, "{}", r.body);
    // O orders.cancel devolve o cus_ a approved e a imagem a pending/.
    assert_eq!(w.calls("orders", "cancel").len(), 1);
    assert_eq!(w.calls("catalog", "release").len(), 1);
    Ok(())
}

/// Uma compra no Pix, à espera do pagamento. Devolve o pedido.
async fn waiting_pix(w: &Arc<World>, c: &Checkout) -> Result<String, String> {
    *w.charge.lock().map_err(|e| e.to_string())? = Some("pending".into());
    let mut b = body(12_500);
    b["payment"] = json!({ "method": "pix" });
    let r = post(c, &b, 1).await;
    assert!(r.status < 300, "{}", r.body);
    w.calls("orders", "create_order")[0]["order_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "sem pedido".into())
}

#[tokio::test]
async fn cancelado_no_atendimento_segue_o_caminho_do_abandono() -> Result<(), String> {
    let w = Arc::new(World::default());
    let c = checkout(&w)?;
    let order = waiting_pix(&w, &c).await?;
    let cancelled = event(
        "orders",
        "orders.sale.cancelled.v1",
        "sal_01A",
        &json!({ "sale_id": "sal_01A", "order_id": order, "storefront_id": STF }),
    )
    .map_err(|p| p.code)?;
    // Um evento por vitrine: o abandono acontece uma vez.
    for _ in 0..2 {
        CancelledOrders(c.clone())
            .handle(&cancelled)
            .await
            .map_err(|e| format!("{e:?}"))?;
    }
    assert_eq!(w.calls("catalog", "release").len(), 1);
    assert_eq!(w.calls("orders", "cancel").len(), 1);
    Ok(())
}

#[tokio::test]
async fn pagamento_que_chega_depois_do_cancelamento_nao_confirma() -> Result<(), String> {
    let w = Arc::new(World::default());
    let c = checkout(&w)?;
    let order = waiting_pix(&w, &c).await?;
    *w.cancelled.lock().map_err(|e| e.to_string())? = true;
    let paid = event(
        "payments",
        "payments.pix.paid.v1",
        &order,
        &json!({ "order_id": order }),
    )
    .map_err(|p| p.code)?;
    PaymentEvents(c.clone())
        .handle(&paid)
        .await
        .map_err(|e| format!("{e:?}"))?;
    // Não confirma o estoque: solta a reserva. O abandono faz o payments estornar.
    assert_eq!(w.calls("catalog", "commit").len(), 0);
    assert_eq!(w.calls("catalog", "release").len(), 1);
    Ok(())
}
