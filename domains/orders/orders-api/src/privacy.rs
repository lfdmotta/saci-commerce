//! Pedidos e vendas na exclusão de conta (história 40).
//!
//! **`closure_blockers`** (`{ account_id, storefront_ids? }`):
//!
//! | Código | Quando |
//! | --- | --- |
//! | `purchase-in-progress` | Compra aguardando pagamento, em produção, aguardando envio ou a caminho |
//! | `purchase-return-open` | Compra com devolução aberta |
//! | `sale-in-progress` | Venda paga das vitrines informadas, ainda não entregue |
//! | `sale-return-open` | Venda com devolução aberta |
//!
//! Cada pendência leva o `ref` do pedido (ou da venda) mais antigo.
//!
//! **Pedidos de personalização** (história 08): os não comprados se encerram
//! (`account_closed` ou `storefront_closed`) e a imagem é apagada; os
//! comprados ficam com a venda, e a imagem segue a guarda legal dos pedidos
//! (`orders/` no `media`). O índice da conta (`ACC#…/CUS#`) sai.
//!
//! **Execução**: o pedido e a venda ficam (valores, linhas, nota, `address_ref`)
//! pelos prazos fiscal e do consumidor, com o `acc_` como pseudônimo. Saem o
//! índice das compras da conta (`ACC#`) e o primeiro nome de quem comprou nas
//! vendas. Os endereços de pedidos com nota fiscal vão para a guarda legal
//! (`retain_addresses` no cofre).

use std::collections::BTreeMap;

use saci_commerce_kit::clock::parse_rfc3339;
use saci_commerce_kit::internal;
use saci_commerce_kit::privacy::{Counts, PrivacyParticipant, PrivacySubject};
use saci_commerce_kit::store::{DocumentStore, Item, StoreExt, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::Orders;
use crate::model::{OrderRecord, SaleRecord, keys, sale_status as st};

/// Pedido do `closure_blockers`.
#[derive(Debug, Deserialize)]
pub(crate) struct BlockersRequest {
    account_id: String,
    #[serde(default)]
    storefront_ids: Vec<String>,
}

#[derive(Default)]
struct Tally(BTreeMap<&'static str, (u64, String)>);

impl Tally {
    fn add(&mut self, code: &'static str, reference: &str) {
        let entry = self.0.entry(code).or_insert((0, reference.to_owned()));
        entry.0 += 1;
    }

    fn blockers(self) -> Vec<Value> {
        self.0
            .into_iter()
            .map(|(code, (count, reference))| {
                json!({ "domain": "orders", "code": code, "count": count, "ref": reference })
            })
            .collect()
    }
}

impl Orders {
    async fn account_orders(&self, account: &str) -> Result<Vec<(Item, OrderRecord)>, Problem> {
        let mut out = Vec::new();
        // Em ordem de data: a primeira pendência achada é a mais antiga.
        for item in self
            .store
            .query_all(keys::account(account), "ORD#".into())
            .await?
        {
            let Some(order_id) = item.sk.rsplit('#').next().map(str::to_owned) else {
                continue;
            };
            if let Some((o, _)) = self
                .store
                .load::<OrderRecord>(&keys::order(&order_id), keys::META)
                .await?
            {
                out.push((item, o));
            }
        }
        Ok(out)
    }

    async fn sale_record(&self, id: &str) -> Result<Option<(SaleRecord, u64)>, Problem> {
        Ok(self
            .store
            .load::<SaleRecord>(&keys::sale(id), keys::META)
            .await?)
    }

    pub(crate) async fn closure_blockers(&self, q: BlockersRequest) -> Result<Value, Problem> {
        let mut tally = Tally::default();
        for (_, order) in self.account_orders(&q.account_id).await? {
            if order.status == "awaiting-payment" {
                tally.add("purchase-in-progress", &order.id);
                continue;
            }
            for sale_id in &order.sale_ids {
                let Some((sale, _)) = self.sale_record(sale_id).await? else {
                    continue;
                };
                match sale.status.as_str() {
                    st::PENDING_PAYMENT
                    | st::IN_PRODUCTION
                    | st::AWAITING_SHIPMENT
                    | st::SHIPPED => {
                        tally.add("purchase-in-progress", &order.id);
                    }
                    st::RETURN_OPENED => tally.add("purchase-return-open", &order.id),
                    _ => {}
                }
            }
        }
        for storefront in &q.storefront_ids {
            for item in self
                .store
                .query_all(keys::storefront(storefront), "SAL#".into())
                .await?
            {
                let status = item.parse::<Value>()?["status"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let sale_id = item.sk.trim_start_matches("SAL#");
                match status.as_str() {
                    st::IN_PRODUCTION | st::AWAITING_SHIPMENT | st::SHIPPED => {
                        tally.add("sale-in-progress", sale_id);
                    }
                    st::RETURN_OPENED => tally.add("sale-return-open", sale_id),
                    _ => {}
                }
            }
        }
        Ok(json!({ "blockers": tally.blockers() }))
    }
}

impl PrivacyParticipant for Orders {
    fn domain(&self) -> &'static str {
        "orders"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn execute<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<Counts, Problem>> {
        Box::pin(async move {
            let mut counts = Counts::default();
            // Pedidos de personalização ainda não comprados (história 08): a
            // conta que sai e as vitrines que fecham encerram os seus.
            let account_pk = keys::account(&s.account_id);
            let closed = self
                .close_customizations_of(&account_pk, "account_closed", "storefront")
                .await?;
            counts.erased += closed as u64;
            for entry in self
                .store
                .query_all(account_pk.clone(), "CUS#".into())
                .await?
            {
                let id = entry.sk.rsplit('#').next().unwrap_or_default();
                // Comprado: a imagem fica com a guarda da venda.
                if let Some((r, _)) = self.customization(id).await?
                    && r.order_id.is_some()
                {
                    counts.retained += 1;
                }
                self.store
                    .write(vec![WriteOp::delete(entry.pk, entry.sk)])
                    .await?;
            }
            for storefront in &s.storefront_ids {
                self.close_customizations_of(
                    &keys::storefront(storefront),
                    "storefront_closed",
                    "customer",
                )
                .await?;
            }
            let mut to_hold = Vec::new();
            for (index, order) in self.account_orders(&s.account_id).await? {
                let mut invoiced_at: Option<u64> = None;
                for sale_id in &order.sale_ids {
                    let Some((mut sale, version)) = self.sale_record(sale_id).await? else {
                        continue;
                    };
                    if sale.invoice.is_some() {
                        invoiced_at = parse_rfc3339(&sale.updated_at).or(invoiced_at);
                    }
                    if sale.buyer.get("first_name").is_some_and(|n| !n.is_null()) {
                        if let Some(b) = sale.buyer.as_object_mut() {
                            b.remove("first_name");
                        }
                        self.store
                            .write(vec![WriteOp::replace(
                                Item::new(keys::sale(sale_id), keys::META, &sale)?,
                                version,
                            )])
                            .await?;
                        counts.anonymized += 1;
                    }
                }
                if let (Some(at), Some(address)) = (invoiced_at, &order.address_ref) {
                    to_hold.push(json!({ "ref": address, "order_id": order.id, "event_at": at }));
                }
                self.store
                    .write(vec![WriteOp::delete(index.pk, index.sk)])
                    .await?;
                counts.erased += 1;
                counts.retained += 1;
            }
            if !to_hold.is_empty() {
                // O cofre separa o endereço para a guarda legal na conclusão.
                let _: Value = internal::call(
                    self.internal.as_ref(),
                    "identity",
                    "retain_addresses",
                    &json!({ "account_id": s.account_id, "items": to_hold }),
                )
                .await?;
            }
            Ok(counts)
        })
    }
}

#[cfg(test)]
#[path = "privacy_tests.rs"]
mod tests;
