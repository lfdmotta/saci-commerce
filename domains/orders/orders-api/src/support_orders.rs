//! Pedidos para o atendimento (história 09, S-3): o que a Caipora e o `support`
//! veem de uma compra. **Nunca** sai endereço, cidade nem nome de quem comprou.
//!
//! Pedido de outra pessoa e pedido inexistente respondem o mesmo `not-found`.

use std::collections::BTreeMap;

use saci_commerce_kit::Problem;
use saci_commerce_kit::internal;
use saci_commerce_kit::problem::{invalid, not_found};
use saci_commerce_kit::store::{Query, StoreExt};
use saci_commerce_kit::types::Money;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Orders, order_status};
use crate::model::{OrderRecord, SaleRecord, keys};

/// Pedido de `support_orders`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportOrders {
    /// Conta.
    #[serde(default)]
    pub account_id: Option<String>,
    /// Pedido de um acesso de visitante já conferido por quem chama.
    #[serde(default)]
    pub guest_order_id: Option<String>,
    /// Só este pedido, com a devolução e a etiqueta de volta.
    #[serde(default)]
    pub order_id: Option<String>,
    /// De 1 a 20.
    pub limit: usize,
}

/// O que o catálogo diz da peça hoje.
#[derive(Debug, Clone, Copy)]
struct Listing {
    durable: bool,
    ready_stock: u64,
}

impl Orders {
    /// Os pedidos da conta (os mais novos primeiro) ou o do acesso de visitante.
    ///
    /// # Errors
    /// `validation-failed` com dono ausente, dobrado ou limite fora da faixa;
    /// `not-found` quando `order_id` não é da pessoa.
    pub async fn support_orders(&self, r: &SupportOrders) -> Result<Value, Problem> {
        if !(1..=20).contains(&r.limit) {
            return Err(invalid("limit", "Use de 1 a 20."));
        }
        let orders = match (&r.account_id, &r.guest_order_id) {
            (Some(account), None) => self.orders_of_account(account, r).await?,
            (None, Some(guest)) => {
                if r.order_id.as_ref().is_some_and(|o| o != guest) {
                    return Err(not_found());
                }
                self.load_order(guest).await?.into_iter().collect()
            }
            _ => return Err(invalid("account_id", "Informe um dono só.")),
        };
        if r.order_id.is_some() && orders.is_empty() {
            return Err(not_found());
        }
        let mut loaded = Vec::with_capacity(orders.len());
        for order in orders {
            let mut sales = Vec::with_capacity(order.sale_ids.len());
            for id in &order.sale_ids {
                sales.push(self.sale(id).await?.0);
            }
            loaded.push((order, sales));
        }
        let listings = self.listings(&loaded).await;
        let mut items = Vec::with_capacity(loaded.len());
        for (order, sales) in &loaded {
            let mut views = Vec::with_capacity(sales.len());
            for sale in sales {
                let mut v = sale_view(sale, &listings);
                if let Some(current) = sale.returns.last() {
                    v["return"] = if r.order_id.is_some() {
                        self.return_state(sale, current).await?
                    } else {
                        json!({ "return_id": current.id, "sale_id": sale.id, "status": current.status })
                    };
                }
                views.push(v);
            }
            items.push(json!({
                "order_id": order.id, "number": order.number, "status": order_status(order, sales),
                "placed_at": order.created_at, "payment_method": order.payment_method,
                "total": order.total, "sales": views,
            }));
        }
        Ok(json!({ "items": items }))
    }

    async fn load_order(&self, id: &str) -> Result<Option<OrderRecord>, Problem> {
        Ok(self
            .store
            .load::<OrderRecord>(&keys::order(id), keys::META)
            .await?
            .map(|(o, _)| o))
    }

    async fn orders_of_account(
        &self,
        account: &str,
        r: &SupportOrders,
    ) -> Result<Vec<OrderRecord>, Problem> {
        if let Some(id) = &r.order_id {
            return Ok(self
                .load_order(id)
                .await?
                .into_iter()
                .filter(|o| o.account_id.as_deref() == Some(account))
                .collect());
        }
        let page = self
            .store
            .query(
                Query::prefix(keys::account(account), "ORD#")
                    .limit(r.limit)
                    .desc(),
            )
            .await?;
        let mut out = Vec::with_capacity(page.items.len());
        for entry in &page.items {
            let id = entry.sk.rsplit('#').next().unwrap_or_default();
            out.extend(self.load_order(id).await?);
        }
        Ok(out)
    }

    /// Durabilidade e pronta-entrega das peças. Sem resposta do catálogo, vale o
    /// mais favorável a quem comprou (bem durável) e nenhuma reposição.
    async fn listings(
        &self,
        orders: &[(OrderRecord, Vec<SaleRecord>)],
    ) -> BTreeMap<String, Listing> {
        let mut ids: Vec<&str> = orders
            .iter()
            .flat_map(|(_, sales)| sales)
            .flat_map(|s| &s.items)
            .map(|i| i.listing_id.as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return BTreeMap::new();
        }
        let wanted: Vec<Value> = ids
            .iter()
            .map(|id| json!({ "listing_id": id, "quantity": 1 }))
            .collect();
        let found: Result<Value, Problem> = internal::call(
            self.internal.as_ref(),
            "catalog",
            "checkout_items",
            &json!({ "items": wanted }),
        )
        .await;
        match found {
            Ok(v) => v["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    let ready = c["available"] == true && c["production_days"].as_u64() == Some(0);
                    Some((
                        c["listing_id"].as_str()?.to_owned(),
                        Listing {
                            durable: c["durable"].as_bool().unwrap_or(true),
                            ready_stock: if ready {
                                c["stock"].as_u64().unwrap_or(0)
                            } else {
                                0
                            },
                        },
                    ))
                })
                .collect(),
            Err(p) => {
                tracing::warn!(code = %p.code, "catálogo sem resposta para o atendimento");
                BTreeMap::new()
            }
        }
    }
}

fn sale_view(s: &SaleRecord, listings: &BTreeMap<String, Listing>) -> Value {
    let items: Vec<Value> = s
        .items
        .iter()
        .map(|i| {
            let listing = listings.get(&i.listing_id);
            let customized = i.customization.is_some();
            json!({
                "listing_id": i.listing_id, "title": i.title, "quantity": i.quantity,
                "unit_price": i.unit_price, "customized": customized,
                "durable": listing.is_none_or(|l| l.durable),
                "ready_stock": listing.filter(|_| !customized).map_or(0, |l| l.ready_stock),
            })
        })
        .collect();
    let mut v = json!({
        "sale_id": s.id, "number": s.number, "storefront_id": s.storefront_id,
        "storefront_name": s.storefront_name, "status": s.status, "cancellable": s.cancellable(),
        "items": items, "shipping_price": s.shipping.price, "refunded": Money::brl(s.refunded),
    });
    for (key, value) in [
        ("production_started_at", &s.production_started_at),
        ("shipped_at", &s.shipping.shipped_at),
        ("estimated_delivery", &s.shipping.estimated_delivery),
        ("delivered_at", &s.shipping.delivered_at),
    ] {
        if let Some(value) = value {
            v[key] = json!(value);
        }
    }
    v
}
