//! Venda de reposição (história 09, S-5 e S-6): preço zero, ligada à original,
//! na fila "A fazer" da vitrine, com o estoque reservado pelo mesmo caminho da
//! compra (`reserve`, `commit`, `release` do `catalog`).

use saci_commerce_kit::Problem;
use saci_commerce_kit::business_days::Calendar;
use saci_commerce_kit::clock::rfc3339;
use saci_commerce_kit::internal;
use saci_commerce_kit::problem::{internal as internal_error, invalid, not_found, problem};
use saci_commerce_kit::store::{Item, StoreError, StoreExt, WriteOp};
use saci_commerce_kit::types::Money;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::Orders;
use crate::model::{
    OrderRecord, ReturnItem, SaleItem, SaleRecord, SaleShipping, keys, sale_status as st,
};
use crate::returns::{ATTEMPTS, Change, chosen, derived, finish, reused};

/// Validade da reserva de estoque, em segundos.
const RESERVE_TTL: u64 = 900;

/// Pedido de `create_replacement`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReplacement {
    /// Resolução.
    pub resolution_id: String,
    /// Venda original.
    pub sale_id: String,
    /// Peças.
    pub items: Vec<ReturnItem>,
}

impl Orders {
    /// Cria a reposição e encerra a devolução. Repetir devolve a mesma venda.
    ///
    /// # Errors
    /// `solution-not-allowed` com peça personalizada, sob encomenda ou sem
    /// estoque, com uma remessa de volta em curso e na segunda reposição da
    /// mesma venda.
    pub async fn create_replacement(&self, r: &CreateReplacement) -> Result<Value, Problem> {
        let id = derived("sal", &r.resolution_id)?;
        let existing = self
            .store
            .load::<SaleRecord>(&keys::sale(&id), keys::META)
            .await?;
        match existing {
            Some((found, _)) if found.replacement_of.as_deref() == Some(r.sale_id.as_str()) => {}
            Some(_) => return Err(reused()),
            None => self.reserve_and_create(r, &id).await?,
        }
        // Repetir é inofensivo: sem reserva, não há o que confirmar.
        let _: Value = internal::call(
            self.internal.as_ref(),
            "catalog",
            "commit",
            &json!({ "order_id": r.resolution_id }),
        )
        .await?;
        self.change_sale(&r.sale_id, |sale, at| {
            if sale.open_return().is_none() {
                return Ok(Change::Keep);
            }
            Ok(Change::Save(finish(sale, "replaced", at)?))
        })
        .await?;
        Ok(json!({
            "resolution_id": r.resolution_id, "sale_id": id, "original_sale_id": r.sale_id,
        }))
    }

    /// As peças da reposição, com preço zero, se a venda e o estoque permitem.
    async fn replacement_items(
        &self,
        r: &CreateReplacement,
        original: &SaleRecord,
    ) -> Result<Vec<SaleItem>, Problem> {
        if original.replacement_of.is_some()
            || !matches!(
                original.status.as_str(),
                st::SHIPPED | st::DELIVERED | st::INVOICED | st::RETURN_OPENED
            )
            || original.open_return().is_some_and(|x| x.shipment.is_some())
        {
            return Err(problem("solution-not-allowed"));
        }
        chosen(original, &r.items).ok_or_else(|| invalid("items", "Confira as peças da venda."))?;
        let mut items = Vec::with_capacity(r.items.len());
        for wanted in &r.items {
            let source = original
                .items
                .iter()
                .find(|i| {
                    i.listing_id == wanted.listing_id
                        && i.customization.is_none()
                        && i.quantity >= wanted.quantity
                })
                .ok_or_else(|| problem("solution-not-allowed"))?;
            items.push(SaleItem {
                quantity: wanted.quantity,
                unit_price: Money::zero(),
                ..source.clone()
            });
        }
        // Pronta-entrega: sem dias de produção. O estoque é conferido na reserva.
        let catalog: Value = internal::call(
            self.internal.as_ref(),
            "catalog",
            "checkout_items",
            &json!({ "items": r.items }),
        )
        .await?;
        let ready = |listing: &str| {
            catalog["items"].as_array().is_some_and(|list| {
                list.iter().any(|c| {
                    c["listing_id"] == listing
                        && c["available"] == true
                        && c["production_days"].as_u64() == Some(0)
                })
            })
        };
        if !r.items.iter().all(|w| ready(&w.listing_id)) {
            return Err(problem("solution-not-allowed"));
        }
        Ok(items)
    }

    async fn reserve_and_create(&self, r: &CreateReplacement, id: &str) -> Result<(), Problem> {
        let (original, _) = self.sale(&r.sale_id).await?;
        let items = self.replacement_items(r, &original).await?;
        internal::call::<_, Value>(
            self.internal.as_ref(),
            "catalog",
            "reserve",
            &json!({ "order_id": r.resolution_id, "items": r.items, "ttl_secs": RESERVE_TTL }),
        )
        .await
        .map_err(|p| {
            if p.code == "item-unavailable" {
                problem("solution-not-allowed")
            } else {
                p
            }
        })?;
        let written = self.write_replacement(&original, &items, id).await;
        if written.is_err() {
            // A repetição reserva de novo.
            let released: Result<Value, Problem> = internal::call(
                self.internal.as_ref(),
                "catalog",
                "release",
                &json!({ "order_id": r.resolution_id }),
            )
            .await;
            if let Err(p) = released {
                tracing::warn!(resolution = %r.resolution_id, code = %p.code, "reserva da reposição não foi solta");
            }
        }
        written
    }

    async fn write_replacement(
        &self,
        original: &SaleRecord,
        items: &[SaleItem],
        id: &str,
    ) -> Result<(), Problem> {
        let calendar = Calendar::anbima().map_err(|e| internal_error(&e))?;
        // Como na compra de pronta-entrega: 2 dias úteis para embalar.
        let ship_by = calendar
            .add_to_instant(self.clock.now(), 2)
            .map_err(|e| internal_error(&e))?;
        let eta = calendar
            .add_to_instant(ship_by, original.shipping.days.max)
            .map_err(|e| internal_error(&e))?;
        let at = self.clock.rfc3339();
        for _ in 0..ATTEMPTS {
            let (mut order, version) = self
                .store
                .load::<OrderRecord>(&keys::order(&original.order_id), keys::META)
                .await?
                .ok_or_else(not_found)?;
            if order.sale_ids.iter().any(|s| s == id) {
                return Ok(());
            }
            // Uma reposição por venda. A versão do pedido, conferida na gravação,
            // fecha a corrida entre dois atendimentos.
            for other in &order.sale_ids {
                if self.sale(other).await?.0.replacement_of.as_ref() == Some(&original.id) {
                    return Err(problem("solution-not-allowed"));
                }
            }
            let sale = SaleRecord {
                id: id.to_owned(),
                order_id: order.id.clone(),
                number: format!("{}-{}", order.number, order.sale_ids.len() + 1),
                storefront_id: original.storefront_id.clone(),
                storefront_name: original.storefront_name.clone(),
                account_id: order.account_id.clone().or(original.account_id.clone()),
                status: st::IN_PRODUCTION.into(),
                placed_at: at.clone(),
                updated_at: at.clone(),
                buyer: original.buyer.clone(),
                items: items.to_vec(),
                deadline: json!({ "ship_by": rfc3339(ship_by), "source": "listing", "production_days": 0 }),
                shipping: SaleShipping {
                    service: original.shipping.service.clone(),
                    price: Money::zero(),
                    days: original.shipping.days,
                    label_available: false,
                    tracking_code: None,
                    shipped_at: None,
                    delivered_at: None,
                    estimated_delivery: Some(rfc3339(eta)),
                },
                address_ref: original.address_ref.clone(),
                address_fixture: original.address_fixture.clone(),
                invoice: Some(json!({ "required": false })),
                return_info: None,
                returns: Vec::new(),
                refunded: 0,
                production_started_at: None,
                production_started_by: None,
                replacement_of: Some(original.id.clone()),
                ticket_protocol: None,
                history: vec![json!({ "status": st::IN_PRODUCTION, "at": at })],
            };
            order.sale_ids.push(sale.id.clone());
            order.updated_at.clone_from(&at);
            let mut ops = crate::internal::index_ops(&sale)?;
            ops.push(WriteOp::replace(
                Item::new(keys::order(&order.id), keys::META, &order)?,
                version,
            ));
            match self.store.write(ops).await {
                Ok(()) => return self.schedule_ship_reminder(&sale).await,
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }
}
