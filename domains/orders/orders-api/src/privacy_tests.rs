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
            .map_err(|e| e.to_string())?,
        [] as [saci_commerce_kit::store::Item; 0]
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

// --- Exportação de dados (história 41) ---------------------------------------------------

mod export {
    use std::sync::Arc;

    use saci_commerce_kit::clock::FixedClock;
    use saci_commerce_kit::export::{ExportConsumer, ExportSubject, ExportTarget};
    use saci_commerce_kit::store::{Item, StoreExt, WriteOp};
    use saci_export::{MemorySink, Section, SectionStatus, snapshot_keys};
    use serde_json::{Value, json};

    use super::{BUYER, STF, orders};
    use crate::export::{SELLER_SALE_FIELDS, seller_sale};
    use crate::model::keys;

    fn consumer(
        o: crate::api::Orders,
        sink: Arc<MemorySink>,
    ) -> ExportConsumer<crate::api::Orders> {
        ExportConsumer {
            exporter: o,
            target: ExportTarget {
                sink,
                resolvers: Vec::new(),
                clock: Arc::new(FixedClock::at(1_800_000_000)),
            },
        }
    }

    fn subject(sections: Vec<Section>, owner: bool) -> ExportSubject {
        ExportSubject {
            request_id: "prv_1".into(),
            account_id: BUYER.into(),
            roles: if owner {
                vec!["buyer".into(), "owner".into()]
            } else {
                vec!["buyer".into()]
            },
            storefront_ids: if owner { vec![STF.into()] } else { Vec::new() },
            sections,
        }
    }

    /// Uma venda com tudo o que identifica quem comprou.
    async fn identifying_sale(o: &crate::api::Orders) -> Result<(), String> {
        let (mut sale, v) = o
            .store
            .load::<Value>(&keys::sale("sal_0"), keys::META)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("sem venda")?;
        sale["items"] = json!([{ "listing_id": "lst_1", "title": "Vaso", "quantity": 1, "unit_price": { "amount": 8900, "currency": "BRL" }, "customization": { "text": "Para a Ana Paula" } }]);
        sale["shipping"]["tracking_code"] = json!("BR123456789");
        sale["return"] = json!({ "reason": "Chegou trincado, diz a Marina", "opened_at": "2026-11-14T13:00:00Z" });
        sale["ticket_protocol"] = json!("2026110300118");
        sale["address_fixture"] = json!({ "street": "Rua A" });
        sale["campo_novo"] = json!("um dado novo de quem comprou");
        o.store
            .write(vec![WriteOp::replace(
                Item::new(keys::sale("sal_0"), keys::META, &sale).map_err(|e| e.to_string())?,
                v,
            )])
            .await
            .map_err(|e| e.to_string())
    }

    #[tokio::test]
    async fn purchases_go_with_sales_refs_and_no_invoices() -> Result<(), String> {
        let (o, _) = orders(&[("ord_c", "paid", "delivered", true)]).await?;
        let sink = Arc::new(MemorySink::new());
        let counts = consumer(o, sink.clone())
            .on(&subject(vec![Section::BuyerOrders], false))
            .await
            .map_err(|p| p.code)?;
        assert_eq!(counts.len(), 1);
        assert_eq!(
            counts[0].status,
            SectionStatus::Partial,
            "sem notas fiscais"
        );
        assert!(
            counts[0]
                .note
                .as_deref()
                .is_some_and(|n| n.contains("notas fiscais"))
        );
        let envs = sink.envelopes();
        let pedidos = envs
            .iter()
            .find(|e| e.kind == "pedidos")
            .ok_or("sem pedidos")?;
        assert_eq!(pedidos.items[0].data["sales"][0]["id"], "sal_0");
        let refs = envs
            .iter()
            .find(|e| e.kind == "address_refs")
            .ok_or("sem refs")?;
        assert_eq!(refs.items[0].data["address_ref"], "addr_ord_c");
        Ok(())
    }

    /// CA 09 (R3): nada de quem comprou na venda do lojista, nem um campo novo.
    #[tokio::test]
    async fn the_seller_never_sees_the_buyer() -> Result<(), String> {
        let (o, _) = orders(&[("ord_c", "paid", "delivered", true)]).await?;
        identifying_sale(&o).await?;
        let sink = Arc::new(MemorySink::new());
        consumer(o, sink.clone())
            .on(&subject(vec![Section::SellerFinance], true))
            .await
            .map_err(|p| p.code)?;
        let envs = sink.envelopes();
        let vendas = envs
            .iter()
            .find(|e| e.kind == "vendas")
            .ok_or("sem vendas")?;
        let sale = &vendas.items[0].data;
        let text = sale.to_string();
        for forbidden in [
            "Marina",
            "Fortaleza",
            "addr_",
            "BR123456789",
            "Ana Paula",
            "trincado",
            "2026110300118",
            "NF-1",
            "Rua A",
            "campo_novo",
        ] {
            assert!(!text.contains(forbidden), "{forbidden} saiu: {text}");
        }
        assert_eq!(sale["items"][0]["customized"], true);
        assert_eq!(sale["return"]["opened_at"], "2026-11-14T13:00:00Z");
        assert!(
            envs.iter().all(|e| e.kind != "address_refs"),
            "nenhum endereço de quem comprou"
        );
        Ok(())
    }

    #[tokio::test]
    async fn not_an_owner_gets_no_sales() -> Result<(), String> {
        let (o, _) = orders(&[("ord_c", "paid", "delivered", true)]).await?;
        let sink = Arc::new(MemorySink::new());
        let counts = consumer(o, sink.clone())
            .on(&subject(vec![Section::SellerFinance], false))
            .await
            .map_err(|p| p.code)?;
        assert_eq!(counts[0].status, SectionStatus::Unavailable);
        assert_eq!(sink.envelopes(), [] as [saci_export::Envelope; 0]);
        Ok(())
    }

    /// CA 07 e 09: o instantâneo da venda de lojista. Um campo novo na venda
    /// fica de fora até a revisão de privacidade pô-lo na lista.
    #[test]
    fn seller_sale_snapshot() {
        let stored = json!({
            "id": "sal_1", "order_id": "ord_1", "number": "1", "storefront_id": "stf", "storefront_name": "X",
            "status": "delivered", "placed_at": "t", "updated_at": "t", "account_id": "acc",
            "buyer": { "first_name": "M" }, "address_ref": "a", "address_fixture": {},
            "items": [{ "listing_id": "l", "title": "t", "photo_url": "u", "quantity": 1, "unit_price": 1, "customization": { "text": "x" } }],
            "deadline": { "ship_by": "t", "production_days": 0, "source": "listing" },
            "shipping": { "service": "s", "price": 1, "days": 1, "label_available": true, "tracking_code": "c", "shipped_at": "t", "delivered_at": "t", "estimated_delivery": "t" },
            "invoice": { "number": "1" }, "return": { "reason": "r", "opened_at": "t" }, "ticket_protocol": "p",
            "history": [{ "status": "s", "at": "t" }],
        });
        let exported = snapshot_keys(&seller_sale(&stored));
        let expected: Vec<String> = [
            "deadline.production_days",
            "deadline.ship_by",
            "history[].at",
            "history[].status",
            "id",
            "items[].customized",
            "items[].listing_id",
            "items[].photo_url",
            "items[].quantity",
            "items[].title",
            "items[].unit_price",
            "number",
            "order_id",
            "placed_at",
            "return.opened_at",
            "shipping.days",
            "shipping.delivered_at",
            "shipping.estimated_delivery",
            "shipping.label_available",
            "shipping.price",
            "shipping.service",
            "shipping.shipped_at",
            "status",
            "storefront_id",
            "storefront_name",
            "updated_at",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            exported, expected,
            "a venda de lojista mudou: revise (decisão R3) e atualize SELLER_SALE_FIELDS e este instantâneo"
        );
        assert!(SELLER_SALE_FIELDS.len() >= 20);
    }
}
