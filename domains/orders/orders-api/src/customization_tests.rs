//! Testes do pedido de personalização (tarefa 20).

use std::sync::{Arc, Mutex};

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
use saci_commerce_kit::store::{MemoryStore, StoreExt};
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use super::*;

/// 10/12/2026, 12:00 UTC.
pub(crate) const NOW: i64 = 1_796_904_000;
pub(crate) const PANO: &str = "lst_01JEX0PANO";
pub(crate) const STF: &str = "stf_01JC7Q";
pub(crate) const BUYER: &str = "acc_01JC8Z3K4Q";

/// Catálogo simulado: o pano de prato (personalizável, R$ 48,00, 6 em
/// estoque), um vaso sem regras e o que mais for pedido como fora do ar.
#[derive(Debug, Default)]
pub(crate) struct Catalog {
    pub price: Mutex<i64>,
    pub calls: Mutex<Vec<String>>,
}

impl InternalHandler for Catalog {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            if let Ok(mut c) = self.calls.lock() {
                c.push(op.to_owned());
            }
            let price = self.price.lock().map_or(4800, |p| *p);
            match op {
                "checkout_items" => {
                    let id = body["items"][0]["listing_id"].as_str().unwrap_or_default();
                    let quantity = body["items"][0]["quantity"].as_u64().unwrap_or(1);
                    let known = id == PANO || id == "lst_01VASO";
                    reply(&json!({ "items": [{
                        "listing_id": id, "available": known && quantity <= 6, "title": "Pano de prato pintado à mão",
                        "storefront_id": STF, "storefront_name": "Ateliê Barro Vivo", "region": "Recife, PE",
                        "unit_price": { "amount": price, "currency": "BRL" }, "stock": 6, "production_days": 0,
                        "cover_url": "https://cdn.saci.art.br/media/pano.jpg", "ships_abroad": false,
                    }]}))
                }
                "listing_details" => {
                    let id = body["ids"][0].as_str().unwrap_or_default();
                    let item = if id == PANO {
                        json!({ "id": id, "customizable": true, "customization": { "rules_version": 3 } })
                    } else {
                        json!({ "id": id, "customizable": false })
                    };
                    reply(&json!({ "items": [item] }))
                }
                _ => reply(&json!({})),
            }
        })
    }
}

/// Guarda os eventos publicados.
#[derive(Debug, Default)]
pub(crate) struct Sink(pub Mutex<Vec<(String, Value)>>);

impl saci_commerce_kit::store::EventSink for Sink {
    fn publish(&self, events: Vec<saci_commerce_kit::events::Event>) {
        if let Ok(mut v) = self.0.lock() {
            v.extend(events.into_iter().map(|e| (e.event_type, e.data)));
        }
    }
}

/// `media` simulado: guarda as chamadas e assina com um endereço de exemplo.
#[derive(Debug, Default)]
pub(crate) struct Media(pub Mutex<Vec<(String, Value)>>);

impl InternalHandler for Media {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            if let Ok(mut c) = self.0.lock() {
                c.push((op.to_owned(), body.clone()));
            }
            match op {
                "customization_image_url" => reply(&json!({
                    "url": format!("https://files.saci.art.br/customizations/pending/{}/{}.png?sig=teste",
                        body["upload_id"].as_str().unwrap_or_default(), body["variant"].as_str().unwrap_or_default()),
                    "expires_at": "2026-12-10T12:05:00Z",
                })),
                _ => reply(&json!({ "upload_id": body["upload_id"] })),
            }
        })
    }
}

pub(crate) fn orders_with(catalog: Arc<Catalog>) -> Orders {
    orders_with_media(catalog, Arc::new(Media::default()))
}

/// O cofre do `identity` na exclusão: aceita a guarda dos endereços.
#[derive(Debug, Default)]
pub(crate) struct Vault;

impl InternalHandler for Vault {
    fn call<'a>(&'a self, _op: &'a str, _body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async { reply(&json!({})) })
    }
}

pub(crate) fn orders_with_media(catalog: Arc<Catalog>, media: Arc<Media>) -> Orders {
    let local = Arc::new(LocalInternal::new());
    local.register("catalog", catalog);
    local.register("media", media);
    local.register("identity", Arc::new(Vault));
    Orders {
        store: Arc::new(MemoryStore::new()),
        internal: local,
        clock: Arc::new(FixedClock::at(NOW)),
        cursors: CursorSigner::new(b"teste-chave-dos-comprovantes-0001"),
    }
}

pub(crate) fn request(id: &str) -> Value {
    json!({
        "customization_id": id,
        "listing_id": PANO,
        "rules_version": 3,
        "estimated_days": 7,
        "quantity": 1,
        "specification": {
            "options": [
                { "key": "cor-do-pano", "name": "Cor do pano", "value": "Verde", "changed": true },
                { "key": "tamanho", "name": "Tamanho", "value": "M", "changed": false }
            ],
            "instructions": []
        },
        "upload_id": "upl_01JEX1",
        "image": { "format": "png", "width": 1800, "height": 1800 },
        "account_id": BUYER,
    })
}

pub(crate) async fn create(o: &Orders, body: Value) -> Result<Value, String> {
    o.create_customization(body).await.map_err(|p| p.code)
}

#[tokio::test]
async fn nasce_esperando_o_artesao_sem_compra_e_com_o_preco_do_catalogo() -> Result<(), String> {
    let catalog = Arc::new(Catalog::default());
    *catalog.price.lock().map_err(|e| e.to_string())? = 4800;
    let o = orders_with(catalog.clone());
    let mut body = request("cus_01JEX0");
    // O pedido não traz preço: campo a mais é recusado.
    body["listing_price"] = json!({ "amount": 1, "currency": "BRL" });
    assert_eq!(
        create(&o, body).await.err().as_deref(),
        Some("validation-failed")
    );

    let out = create(&o, request("cus_01JEX0")).await?;
    assert_eq!(out["status"], "awaiting_artisan");
    assert_eq!(
        out["listing_price"],
        json!({ "amount": 4800, "currency": "BRL" })
    );
    assert_eq!(out["expires_at"], "2026-12-13T12:00:00Z", "72 h");
    let token = out["claim_token"].as_str().ok_or("sem comprovante")?;
    assert!(token.starts_with("cl_") && token.len() == 35, "{token}");

    let (rec, _) = o
        .customization("cus_01JEX0")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?;
    assert_eq!(rec.order_id, None);
    assert_eq!(rec.agreed_price, None);
    assert_eq!(rec.estimated_days, 7);
    assert_eq!(rec.storefront_id, STF);
    // Só o resumo do comprovante fica guardado.
    assert_ne!(rec.claim_digest, token);
    assert!(Orders::claim_matches(&rec, token));
    assert!(!Orders::claim_matches(
        &rec,
        "cl_00000000000000000000000000000000"
    ));
    let stored = serde_json::to_string(&rec).map_err(|e| e.to_string())?;
    assert!(!stored.contains(token));
    // Nenhuma cobrança nem reserva no catálogo.
    let calls = catalog.calls.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(calls, ["checkout_items", "listing_details"]);
    // Índices por vitrine e por conta.
    for pk in [keys::storefront(STF), keys::account(BUYER)] {
        let index = o
            .store
            .query_all(pk, "CUS#".into())
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].doc["status"], "awaiting_artisan");
    }
    Ok(())
}

#[tokio::test]
async fn repetir_devolve_o_mesmo_e_nao_duplica() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let first = create(&o, request("cus_01JEX0")).await?;
    let again = create(&o, request("cus_01JEX0")).await?;
    assert_eq!(first, again);
    let index = o
        .store
        .query_all(keys::storefront(STF), "CUS#".into())
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(index.len(), 1);
    // O mesmo id para outra peça é erro.
    let mut other = request("cus_01JEX0");
    other["listing_id"] = json!("lst_01VASO");
    assert_eq!(
        create(&o, other).await.err().as_deref(),
        Some("validation-failed")
    );
    Ok(())
}

#[tokio::test]
async fn preco_vem_do_catalogo_e_o_evento_sai() -> Result<(), String> {
    let catalog = Arc::new(Catalog::default());
    *catalog.price.lock().map_err(|e| e.to_string())? = 5300;
    let store = Arc::new(MemoryStore::new());
    let sink = Arc::new(Sink::default());
    store.set_sink(sink.clone());
    let mut o = orders_with(catalog);
    o.store = store;
    let out = create(&o, request("cus_01JEX0")).await?;
    assert_eq!(out["listing_price"]["amount"], 5300);
    let seen = sink.0.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "orders.customization.requested.v1");
    assert_eq!(
        seen[0].1,
        json!({ "customization_id": "cus_01JEX0", "listing_id": PANO, "storefront_id": STF,
                "status": "awaiting_artisan", "respond_by": "2026-12-13T12:00:00Z" })
    );
    Ok(())
}

#[tokio::test]
async fn sexto_pedido_aberto_da_conta_e_recusado() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    for n in 0..5 {
        create(&o, request(&format!("cus_{n}"))).await?;
    }
    assert_eq!(
        create(&o, request("cus_5")).await.err().as_deref(),
        Some("customization-limit-reached")
    );
    // Sem conta, o limite é o da conversa (no assistant).
    let mut guest = request("cus_6");
    guest.as_object_mut().ok_or("obj")?.remove("account_id");
    assert!(create(&o, guest).await.is_ok());
    Ok(())
}

#[tokio::test]
async fn peca_sem_regras_fora_do_ar_ou_sem_estoque_e_indisponivel() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    for (listing, quantity) in [("lst_01VASO", 1), ("lst_01SUMIU", 1), (PANO, 7)] {
        let mut body = request("cus_1");
        body["listing_id"] = json!(listing);
        body["quantity"] = json!(quantity);
        assert_eq!(
            create(&o, body).await.err().as_deref(),
            Some("item-unavailable"),
            "{listing}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn campos_fora_dos_limites_dao_422() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let cases: Vec<(&str, Value)> = vec![
        ("/customization_id", json!("ord_1")),
        ("/quantity", json!(0)),
        ("/quantity", json!(100)),
        ("/estimated_days", json!(0)),
        ("/estimated_days", json!(181)),
        ("/rules_version", json!(0)),
        ("/upload_id", json!("arquivo.png")),
        ("/image/format", json!("webp")),
        ("/image/width", json!(3841)),
        ("/specification/text", json!("")),
        ("/specification/instructions", json!(["a", "b", "c", "d"])),
        ("/specification/options/0/value", json!("x".repeat(41))),
        (
            "/consent",
            json!({ "text_version": "v1", "accepted_at": "ontem" }),
        ),
        // A conversa nunca entra.
        ("/conversation_id", json!("cnv_1")),
        ("/specification/messages", json!(["oi"])),
    ];
    for (pointer, value) in cases {
        let mut body = request("cus_1");
        let (parent, key) = pointer.rsplit_once('/').ok_or("ponteiro")?;
        let target = if parent.is_empty() {
            Some(&mut body)
        } else {
            body.pointer_mut(parent)
        };
        match target.ok_or(pointer)? {
            Value::Object(map) => {
                map.insert(key.to_owned(), value);
            }
            Value::Array(list) => {
                let i: usize = key.parse().map_err(|_| pointer.to_owned())?;
                list[i] = value;
            }
            _ => return Err(pointer.into()),
        }
        assert_eq!(
            create(&o, body).await.err().as_deref(),
            Some("validation-failed"),
            "{pointer}"
        );
    }
    Ok(())
}

#[test]
fn prazos_somam_no_maximo_9_dias() {
    assert_eq!(
        Deadlines::default().conversation_secs
            + Deadlines::default().artisan_secs
            + Deadlines::default().customer_secs,
        204 * 3600
    );
    assert!(Deadlines::new(12 * 3600, 72 * 3600, 120 * 3600).is_ok());
    assert!(
        Deadlines::new(24 * 3600, 72 * 3600, 120 * 3600).is_ok(),
        "9 dias cabem"
    );
    assert!(
        Deadlines::new(48 * 3600, 72 * 3600, 120 * 3600).is_err(),
        "10 dias não"
    );
    assert!(Deadlines::new(0, 72 * 3600, 120 * 3600).is_err());
}
