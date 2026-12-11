//! Prazo da venda em dias úteis da ANBIMA (história 08, S-31).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::LocalInternal;
use saci_commerce_kit::store::{Item, MemoryStore, StoreExt, WriteOp};
use serde_json::{Value, json};

use crate::api::Orders;
use crate::model::{SaleRecord, keys};

/// 10/12/2026 (quinta-feira), 12:00 UTC.
const THURSDAY_NOON: i64 = 1_796_904_000;

fn money(amount: i64) -> Value {
    json!({ "amount": amount, "currency": "BRL" })
}

fn sale(id: &str, status: &str, production_days: u32, ship_by: &str) -> Value {
    json!({
        "id": id, "order_id": "ord_1", "number": "1001-1", "storefront_id": "stf_1",
        "storefront_name": "Barro Vivo", "account_id": "acc_1", "status": status,
        "placed_at": "2026-12-09T12:00:00Z", "updated_at": "2026-12-09T12:00:00Z",
        "buyer": { "first_name": "Ana", "city": "Recife", "state": "PE" },
        "items": [], "deadline": { "ship_by": ship_by, "source": "listing", "production_days": production_days },
        "shipping": { "service": "PAC", "price": money(1500), "days": { "min": 3, "max": 5 } },
        "history": [],
    })
}

async fn paid(epoch: i64) -> Result<Orders, String> {
    let o = Orders {
        store: Arc::new(MemoryStore::new()),
        internal: Arc::new(LocalInternal::new()),
        clock: Arc::new(FixedClock::at(epoch)),
        cursors: CursorSigner::new(b"teste"),
    };
    let order = json!({
        "id": "ord_1", "number": "1001", "account_id": "acc_1", "status": "awaiting-payment", "lines": [],
        "subtotal": money(8900), "shipping": money(1500), "total": money(10400),
        "delivery_days": { "min": 3, "max": 5 }, "address_ref": "addr_1",
        "destination": "Recife, PE", "payment_method": "pix", "sale_ids": ["sal_novo", "sal_antigo"],
        "created_at": "2026-12-09T12:00:00Z", "updated_at": "2026-12-09T12:00:00Z",
    });
    let put = |pk: String, doc: &Value| -> Result<WriteOp, String> {
        Ok(WriteOp::put(
            Item::new(pk, keys::META, doc).map_err(|e| e.to_string())?,
        ))
    };
    o.store
        .write(vec![
            put(keys::order("ord_1"), &order)?,
            put(
                keys::sale("sal_novo"),
                &sale("sal_novo", "pending_payment", 10, "2026-12-09T12:00:00Z"),
            )?,
            // Venda antiga, já em produção com o prazo gravado em dias corridos.
            put(
                keys::sale("sal_antigo"),
                &sale("sal_antigo", "in_production", 10, "2026-12-21T12:00:00Z"),
            )?,
        ])
        .await
        .map_err(|e| e.to_string())?;
    o.mark_paid("ord_1").await.map_err(|p| p.code)?;
    Ok(o)
}

async fn stored(o: &Orders, id: &str) -> Result<SaleRecord, String> {
    o.store
        .load::<SaleRecord>(&keys::sale(id), keys::META)
        .await
        .map_err(|e| e.to_string())?
        .map(|(s, _)| s)
        .ok_or_else(|| format!("{id} sumiu"))
}

#[tokio::test]
async fn venda_nova_conta_dias_uteis_e_a_antiga_nao_muda() -> Result<(), String> {
    let o = paid(THURSDAY_NOON).await?;
    let new = stored(&o, "sal_novo").await?;
    // 10 de produção + 2 para embalar = 12 dias úteis: pula 25/12.
    assert_eq!(new.deadline["ship_by"], "2026-12-29T12:00:00Z");
    // + 5 dias úteis da transportadora: 30 e 31/12, pula 01/01 e o fim de semana, 04, 05 e 06/01.
    assert_eq!(
        new.shipping.estimated_delivery.as_deref(),
        Some("2027-01-06T12:00:00Z")
    );
    let old = stored(&o, "sal_antigo").await?;
    assert_eq!(old.deadline["ship_by"], "2026-12-21T12:00:00Z");
    assert_eq!(old.shipping.estimated_delivery, None);
    Ok(())
}

#[tokio::test]
async fn pagar_na_sexta_a_noite_comeca_na_segunda() -> Result<(), String> {
    // Sexta, 11/12/2026, 22:30 em Brasília (sábado 01:30 UTC).
    let o = paid(THURSDAY_NOON + 86_400 + 13 * 3600 + 1800).await?;
    let new = stored(&o, "sal_novo").await?;
    // 12 dias úteis a partir de segunda, 14/12: 14 a 24 (9), 28, 29 e 30/12, às 22:30 de Brasília.
    assert_eq!(new.deadline["ship_by"], "2026-12-31T01:30:00Z");
    Ok(())
}
