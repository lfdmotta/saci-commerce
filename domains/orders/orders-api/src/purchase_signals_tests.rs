//! `purchase_signals` para a Caipora (história 07).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal};
use saci_commerce_kit::store::{Item, MemoryStore, WriteOp};
use serde_json::{Value, json};

use crate::api::Orders;
use crate::model::keys;

const BUYER: &str = "acc_01BUYER";

fn money(amount: i64) -> Value {
    json!({ "amount": amount, "currency": "BRL" })
}

fn line(listing_id: &str) -> Value {
    json!({
        "listing_id": listing_id, "title": "Peça", "storefront_id": "stf_1",
        "storefront_name": "Barro Vivo", "quantity": 1, "unit_price": money(8900),
        "production_days": 0,
    })
}

/// (pedido, situação do pedido, situação da venda, data, peças)
type Case<'a> = (&'a str, &'a str, &'a str, &'a str, &'a [&'a str]);

async fn orders(cases: &[Case<'_>]) -> Result<Orders, String> {
    let o = Orders {
        store: Arc::new(MemoryStore::new()),
        internal: Arc::new(LocalInternal::new()),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        cursors: CursorSigner::new(b"teste"),
    };
    let mut ops = Vec::new();
    for (n, (id, status, sale_status, at, items)) in cases.iter().enumerate() {
        let sale_id = format!("sal_{n}");
        let order = json!({
            "id": id, "number": "1001", "account_id": BUYER, "status": status,
            "lines": items.iter().map(|i| line(i)).collect::<Vec<_>>(),
            "subtotal": money(8900), "shipping": money(1500), "total": money(10400),
            "delivery_days": { "min": 3, "max": 7 }, "address_ref": "addr_1",
            "destination": "Fortaleza, CE", "payment_method": "pix", "sale_ids": [sale_id],
            "created_at": at, "updated_at": at,
        });
        let sale = json!({
            "id": sale_id, "order_id": id, "number": "1001-1", "storefront_id": "stf_1",
            "storefront_name": "Barro Vivo", "account_id": BUYER, "status": sale_status,
            "placed_at": at, "updated_at": at,
            "buyer": { "first_name": "Marina", "city": "Fortaleza", "state": "CE" },
            "items": [], "deadline": { "ship_by": at },
            "shipping": { "service": "PAC", "price": money(1500), "days": { "min": 3, "max": 7 } },
            "history": [],
        });
        let e = |e: saci_commerce_kit::store::StoreError| e.to_string();
        ops.push(WriteOp::put(
            Item::new(keys::order(id), keys::META, &order).map_err(e)?,
        ));
        ops.push(WriteOp::put(
            Item::new(keys::sale(&sale_id), keys::META, &sale).map_err(e)?,
        ));
        ops.push(WriteOp::put(
            Item::new(keys::account(BUYER), format!("ORD#{at}#{id}"), &json!({})).map_err(e)?,
        ));
    }
    o.store.write(ops).await.map_err(|e| e.to_string())?;
    Ok(o)
}

async fn signals(o: &Orders, limit: usize) -> Result<Vec<Value>, String> {
    let out = o
        .call(
            "purchase_signals",
            json!({ "account_id": BUYER, "limit": limit }),
        )
        .await
        .map_err(|p| p.code)?;
    Ok(out["items"].as_array().cloned().unwrap_or_default())
}

#[tokio::test]
async fn so_compras_confirmadas_mais_recentes_primeiro() -> Result<(), String> {
    let o = orders(&[
        (
            "ord_a",
            "paid",
            "delivered",
            "2026-06-02T14:05:00Z",
            &["lst_moringa"],
        ),
        (
            "ord_b",
            "cancelled",
            "cancelled",
            "2026-07-12T20:22:00Z",
            &["lst_chapeu"],
        ),
        (
            "ord_c",
            "paid",
            "delivered",
            "2026-08-27T11:30:00Z",
            &["lst_rede", "lst_cesto"],
        ),
        (
            "ord_d",
            "awaiting-payment",
            "pending_payment",
            "2026-09-01T10:00:00Z",
            &["lst_pix"],
        ),
        (
            "ord_e",
            "paid",
            "shipped",
            "2026-10-19T23:05:00Z",
            &["lst_bordado", "lst_rede"],
        ),
    ])
    .await?;
    let items = signals(&o, 10).await?;
    let ids: Vec<_> = items.iter().map(|s| s["listing_id"].clone()).collect();
    assert_eq!(ids, ["lst_bordado", "lst_rede", "lst_cesto", "lst_moringa"]);
    for s in &items {
        let keys: Vec<_> = s
            .as_object()
            .ok_or("não é objeto")?
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["listing_id", "purchased_at"]);
    }
    assert_eq!(items[0]["purchased_at"], "2026-10-19T23:05:00Z");
    assert_eq!(signals(&o, 2).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn venda_toda_cancelada_fica_de_fora_e_limite_vale() -> Result<(), String> {
    let o = orders(&[(
        "ord_a",
        "paid",
        "cancelled",
        "2026-06-02T14:05:00Z",
        &["lst_x"],
    )])
    .await?;
    assert_eq!(signals(&o, 10).await?.len(), 0);
    for limit in [0, 11] {
        let err = o
            .call(
                "purchase_signals",
                json!({ "account_id": BUYER, "limit": limit }),
            )
            .await
            .err()
            .ok_or("aceitou")?;
        assert_eq!(err.code, "validation-failed");
    }
    Ok(())
}
