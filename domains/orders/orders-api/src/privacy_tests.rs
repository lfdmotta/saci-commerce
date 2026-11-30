//! Testes de pedidos e vendas na exclusão de conta (história 40).

use std::sync::{Arc, Mutex};

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
use saci_commerce_kit::privacy::{PrivacyConsumer, PrivacySubject};
use saci_commerce_kit::store::{Item, MemoryStore, StoreExt, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use crate::api::Orders;
use crate::model::{SaleRecord, keys};
use crate::privacy::BlockersRequest;

const BUYER: &str = "acc_01BUYER";
const STF: &str = "stf_01JC7Q";

#[derive(Debug, Default)]
struct Vault(Mutex<Vec<Value>>);

impl InternalHandler for Vault {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            if let Ok(mut c) = self.0.lock() {
                c.push(json!({ "op": op, "body": body }));
            }
            reply(&json!({ "retained": 1 }))
        })
    }
}

fn money(amount: i64) -> Value {
    json!({ "amount": amount, "currency": "BRL" })
}

fn order(id: &str, status: &str, sales: &[&str]) -> Value {
    json!({
        "id": id, "number": "1001", "account_id": BUYER, "status": status, "lines": [],
        "subtotal": money(8900), "shipping": money(1500), "total": money(10400),
        "delivery_days": { "min": 3, "max": 7 }, "address_ref": format!("addr_{id}"),
        "destination": "Fortaleza, CE", "payment_method": "pix", "sale_ids": sales,
        "created_at": "2026-11-01T12:00:00Z", "updated_at": "2026-11-02T12:00:00Z",
    })
}

fn sale(id: &str, order_id: &str, status: &str, invoice: bool) -> Value {
    json!({
        "id": id, "order_id": order_id, "number": "1001-1", "storefront_id": STF,
        "storefront_name": "Barro Vivo", "account_id": BUYER, "status": status,
        "placed_at": "2026-11-01T12:00:00Z", "updated_at": "2026-11-10T12:00:00Z",
        "buyer": { "first_name": "Marina", "city": "Fortaleza", "state": "CE" },
        "items": [], "deadline": { "ship_by": "2026-11-05T12:00:00Z" },
        "shipping": { "service": "PAC", "price": money(1500), "days": { "min": 3, "max": 7 } },
        "address_ref": format!("addr_{order_id}"),
        "invoice": if invoice { json!({ "number": "NF-1" }) } else { Value::Null },
        "history": [],
    })
}

async fn orders(cases: &[(&str, &str, &str, bool)]) -> Result<(Orders, Arc<Vault>), String> {
    let vault = Arc::new(Vault::default());
    let local = Arc::new(LocalInternal::new());
    local.register("identity", vault.clone());
    let o = Orders {
        store: Arc::new(MemoryStore::new()),
        internal: local,
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        cursors: CursorSigner::new(b"teste"),
    };
    let mut ops = Vec::new();
    for (n, (order_id, order_status, sale_status, invoice)) in cases.iter().enumerate() {
        let sale_id = format!("sal_{n}");
        ops.push(WriteOp::put(
            Item::new(
                keys::order(order_id),
                keys::META,
                &order(order_id, order_status, &[&sale_id]),
            )
            .map_err(|e| e.to_string())?,
        ));
        ops.push(WriteOp::put(
            Item::new(
                keys::sale(&sale_id),
                keys::META,
                &sale(&sale_id, order_id, sale_status, *invoice),
            )
            .map_err(|e| e.to_string())?,
        ));
        ops.push(WriteOp::put(
            Item::new(
                keys::account(BUYER),
                format!("ORD#2026-11-0{n}T12:00:00Z#{order_id}"),
                &json!({}),
            )
            .map_err(|e| e.to_string())?,
        ));
        ops.push(WriteOp::put(
            Item::new(
                keys::storefront(STF),
                format!("SAL#{sale_id}"),
                &json!({ "sale_id": sale_id, "status": sale_status, "ship_by": "", "updated_at": "" }),
            )
            .map_err(|e| e.to_string())?,
        ));
    }
    o.store.write(ops).await.map_err(|e| e.to_string())?;
    Ok((o, vault))
}

async fn blockers(o: &Orders, storefronts: &[&str]) -> Result<Vec<Value>, String> {
    let q: BlockersRequest =
        serde_json::from_value(json!({ "account_id": BUYER, "storefront_ids": storefronts }))
            .map_err(|e| e.to_string())?;
    let out = o.closure_blockers(q).await.map_err(|p| p.code)?;
    Ok(out["blockers"].as_array().cloned().unwrap_or_default())
}

#[tokio::test]
async fn purchases_and_sales_in_progress_block() -> Result<(), String> {
    let (o, _) = orders(&[
        ("ord_a", "paid", "shipped", false),
        ("ord_b", "paid", "return_opened", false),
        ("ord_c", "paid", "delivered", true),
    ])
    .await?;
    let mine = blockers(&o, &[]).await?;
    assert_eq!(mine.len(), 2);
    assert_eq!(mine[0]["code"], "purchase-in-progress");
    assert_eq!(mine[0]["ref"], "ord_a");
    assert_eq!(mine[1]["code"], "purchase-return-open");
    // Como responsável pela vitrine, as vendas também contam.
    let owner = blockers(&o, &[STF]).await?;
    assert!(owner.iter().any(|b| b["code"] == "sale-in-progress"));
    assert!(owner.iter().any(|b| b["code"] == "sale-return-open"));
    Ok(())
}

#[tokio::test]
async fn nothing_blocks_after_delivery() -> Result<(), String> {
    let (o, _) = orders(&[("ord_c", "paid", "delivered", true)]).await?;
    assert_eq!(blockers(&o, &[STF]).await?, [] as [serde_json::Value; 0]);
    Ok(())
}

#[tokio::test]
async fn execution_keeps_the_order_and_drops_the_index_and_the_name() -> Result<(), String> {
    let (o, vault) = orders(&[
        ("ord_c", "paid", "delivered", true),
        ("ord_d", "cancelled", "cancelled", false),
    ])
    .await?;
    let c = PrivacyConsumer(o.clone());
    let s = PrivacySubject {
        request_id: "prv_1".into(),
        account_id: BUYER.into(),
        kind: Some("delete".into()),
        roles: vec!["buyer".into()],
        storefront_ids: vec![],
    };
    c.on("identity.privacy.execute.v1", &s)
        .await
        .map_err(|p| p.code)?;
    // O índice da conta sumiu; o pedido ficou.
    assert_eq!(
        o.store
            .query_all(keys::account(BUYER), String::new())
            .await
            .map_err(|e| e.to_string())?, [] as [saci_commerce_kit::store::Item; 0]
    );
    assert!(
        o.store
            .get(&keys::order("ord_c"), keys::META)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
    );
    let (sale, _) = o
        .store
        .load::<SaleRecord>(&keys::sale("sal_0"), keys::META)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("sem venda")?;
    assert!(
        sale.buyer.get("first_name").is_none(),
        "primeiro nome apagado"
    );
    assert_eq!(sale.buyer["city"], "Fortaleza");
    // Só o endereço do pedido com nota foi para a guarda.
    let calls = vault.0.lock().map(|c| c.clone()).unwrap_or_default();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["op"], "retain_addresses");
    assert_eq!(calls[0]["body"]["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(calls[0]["body"]["items"][0]["order_id"], "ord_c");
    // Repetir não muda nada.
    c.on("identity.privacy.execute.v1", &s)
        .await
        .map_err(|p| p.code)?;
    assert_eq!(vault.0.lock().map_or(0, |c| c.len()), 1);
    Ok(())
}
