//! Ajuste direto do estoque (história 08, tarefa 8, S-33).

use std::sync::{Arc, Mutex};

use saci_commerce_kit::events::Event;
use saci_commerce_kit::http::{Request, Response};
use saci_commerce_kit::internal::InternalHandler;
use saci_commerce_kit::store::{EventSink, MemoryStore};
use serde_json::{Value, json};

use crate::api::Catalog;
use crate::customization::customization_tests::{
    as_seller, body, current, save, seeded, seeded_in, stored,
};
use crate::model::ListingRecord;

async fn adjust(c: &Catalog, r: &ListingRecord, stock: u32, expected: u32) -> Response {
    let path = format!("/v1/catalog/me/listings/{}/stock", r.id);
    as_seller(
        c,
        r,
        Request::new("PUT", &path)
            .with_json(&json!({ "stock": stock, "expected_stock": expected })),
    )
    .await
}

/// Ajusta e confere a resposta 200.
async fn adjust_ok(
    c: &Catalog,
    r: &ListingRecord,
    stock: u32,
    expected: u32,
) -> Result<Value, String> {
    let res = adjust(c, r, stock, expected).await;
    assert_eq!(res.status, 200, "{}", res.body);
    body(&res)
}

/// Uma venda de `quantity` peças pelo checkout (reserva e confirmação).
async fn sell(c: &Catalog, r: &ListingRecord, order: &str, quantity: u32) -> Result<(), String> {
    c.call(
        "reserve",
        json!({ "order_id": order, "items": [{ "listing_id": r.id, "quantity": quantity }] }),
    )
    .await
    .map_err(|p| p.code)?;
    c.call("commit", json!({ "order_id": order }))
        .await
        .map_err(|p| p.code)?;
    Ok(())
}

#[tokio::test]
async fn anunciar_10_vender_8_ajustar_5_0_e_150() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    adjust_ok(&c, &r, 10, start).await?;
    sell(&c, &r, "ord_1", 8).await?;
    assert_eq!(stored(&c, &r.id).await?.stock, 2);
    let b = adjust_ok(&c, &r, 5, 2).await?;
    assert_eq!(
        (b["stock"].clone(), b["status"].clone()),
        (json!(5), json!("published"))
    );
    // Zero esgota sem pausar.
    let b = adjust_ok(&c, &r, 0, 5).await?;
    assert_eq!(b["status"], "sold_out");
    // Repor devolve à venda.
    let b = adjust_ok(&c, &r, 150, 0).await?;
    assert_eq!(
        (b["stock"].clone(), b["status"].clone()),
        (json!(150), json!("published"))
    );
    let after = stored(&c, &r.id).await?;
    assert_eq!((after.stock, after.quantity), (150, 150));
    Ok(())
}

#[tokio::test]
async fn venda_no_meio_do_ajuste_da_409_com_o_atual() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    adjust_ok(&c, &r, 3, start).await?;
    // O artesão viu 3; uma peça foi vendida antes de ele confirmar.
    sell(&c, &r, "ord_2", 1).await?;
    let res = adjust(&c, &r, 7, 3).await;
    assert_eq!(res.status, 409);
    let b = body(&res)?;
    assert_eq!(b["code"], "stock-changed");
    assert_eq!(b["current_stock"], 2);
    assert_eq!(stored(&c, &r.id).await?.stock, 2, "nada mudou");
    Ok(())
}

#[tokio::test]
async fn reserva_em_aberto_nao_muda_com_o_ajuste() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    adjust_ok(&c, &r, 4, start).await?;
    c.call(
        "reserve",
        json!({ "order_id": "ord_3", "items": [{ "listing_id": r.id, "quantity": 1 }] }),
    )
    .await
    .map_err(|p| p.code)?;
    adjust_ok(&c, &r, 10, 3).await?;
    // A reserva não paga volta para o estoque ajustado.
    c.call("release", json!({ "order_id": "ord_3" }))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(stored(&c, &r.id).await?.stock, 11);
    Ok(())
}

#[tokio::test]
async fn pausado_aceita_ajuste_e_continua_pausado() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    let pause = format!("/v1/catalog/me/listings/{}/pause", r.id);
    assert_eq!(
        as_seller(&c, &r, Request::new("POST", &pause)).await.status,
        200
    );
    let b = adjust_ok(&c, &r, 6, start).await?;
    assert_eq!(b["status"], "paused");
    Ok(())
}

#[tokio::test]
async fn limites_e_campos() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    let res = adjust(&c, &r, 10_000, start).await;
    assert_eq!(res.status, 422);
    assert!(body(&res)?["fields"]["stock"].is_string());
    let path = format!("/v1/catalog/me/listings/{}/stock", r.id);
    let res = as_seller(
        &c,
        &r,
        Request::new("PUT", &path).with_json(&json!({ "stock": 1 })),
    )
    .await;
    assert_eq!(res.status, 422, "sem expected_stock");
    // Outra vitrine não vê o anúncio.
    let mut other = r.clone();
    other.storefront_id = "stf_outra".into();
    assert_eq!(adjust(&c, &other, 1, start).await.status, 404);
    Ok(())
}

#[tokio::test]
async fn edicao_antiga_por_quantity_continua() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    adjust_ok(&c, &r, 5, start).await?;
    sell(&c, &r, "ord_4", 2).await?;
    let (mut write, etag) = current(&c, &r).await?;
    write["customizable"] = json!(r.customizable);
    // App antigo: muda a quantidade anunciada de 5 para 8; o estoque soma a diferença.
    write["quantity"] = json!(8);
    let res = save(&c, &r, &write, &etag).await;
    assert_eq!(res.status, 200, "{}", res.body);
    let after = stored(&c, &r.id).await?;
    assert_eq!((after.quantity, after.stock), (8, 6));
    Ok(())
}

#[derive(Debug, Default)]
struct Sink(Mutex<Vec<Event>>);
impl EventSink for Sink {
    fn publish(&self, events: Vec<Event>) {
        if let Ok(mut e) = self.0.lock() {
            e.extend(events);
        }
    }
}

fn stock_events(sink: &Sink) -> usize {
    sink.0
        .lock()
        .map(|e| {
            e.iter()
                .filter(|e| e.event_type == "catalog.stock.changed.v1")
                .count()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn publica_stock_changed_so_quando_muda() -> Result<(), String> {
    let store = Arc::new(MemoryStore::new());
    let sink = Arc::new(Sink::default());
    store.set_sink(sink.clone());
    let (c, r) = seeded_in(store).await?;
    let start = stored(&c, &r.id).await?.stock;
    let before = stock_events(&sink);
    adjust_ok(&c, &r, start + 1, start).await?;
    assert_eq!(stock_events(&sink), before + 1);
    adjust_ok(&c, &r, start + 1, start + 1).await?;
    assert_eq!(stock_events(&sink), before + 1, "igual não publica");
    Ok(())
}

/// História 09, S-19: a peça de uma venda cancelada volta ao estoque uma vez só.
#[tokio::test]
async fn restock_soma_uma_vez_por_resolucao() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    let restock = |resolution: &'static str, quantity: u32| {
        let body = json!({ "listing_id": r.id, "quantity": quantity, "resolution_id": resolution });
        let c = &c;
        async move { c.call("restock", body).await.map_err(|p| p.code) }
    };
    assert_eq!(restock("res_1", 2).await?["restocked"], true);
    assert_eq!(restock("res_1", 2).await?["restocked"], false);
    assert_eq!(stored(&c, &r.id).await?.stock, start + 2);
    // Outra resolução é outra devolução.
    assert_eq!(restock("res_2", 1).await?["restocked"], true);
    assert_eq!(stored(&c, &r.id).await?.stock, start + 3);
    assert_eq!(restock("res_3", 0).await, Err("validation-failed".into()));
    // Negativo nem chega a ser lido.
    let negative = json!({ "listing_id": r.id, "quantity": -1, "resolution_id": "res_4" });
    assert!(c.call("restock", negative).await.is_err());
    let missing = json!({ "listing_id": "lst_nada", "quantity": 1, "resolution_id": "res_5" });
    assert_eq!(
        c.call("restock", missing).await.map_err(|p| p.code),
        Err("not-found".into())
    );
    assert_eq!(stored(&c, &r.id).await?.stock, start + 3);
    Ok(())
}

#[tokio::test]
async fn restock_em_paralelo_soma_uma_vez() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let start = stored(&c, &r.id).await?.stock;
    let body = json!({ "listing_id": r.id, "quantity": 1, "resolution_id": "res_1" });
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (c, body) = (c.clone(), body.clone());
        tasks.push(tokio::spawn(async move { c.call("restock", body).await }));
    }
    let mut applied = 0;
    for task in tasks {
        let out = task.await.map_err(|e| e.to_string())?.map_err(|p| p.code)?;
        applied += u32::from(out["restocked"] == true);
    }
    assert_eq!(applied, 1);
    assert_eq!(stored(&c, &r.id).await?.stock, start + 1);
    Ok(())
}

/// A função da Caipora não alcança o estoque.
#[tokio::test]
async fn a_caipora_nao_mexe_no_estoque() -> Result<(), String> {
    let (c, r) = seeded().await?;
    let restricted = saci_commerce_kit::internal::Restricted {
        inner: Arc::new(c.clone()),
        ops: crate::internal::ASSISTANT_OPS,
    };
    let body = json!({ "listing_id": r.id, "quantity": 1, "resolution_id": "res_1" });
    assert_eq!(
        restricted.call("restock", body).await.map_err(|p| p.code),
        Err("forbidden".into())
    );
    Ok(())
}
