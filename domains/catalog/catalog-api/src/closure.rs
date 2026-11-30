//! Os anúncios na exclusão de conta da pessoa responsável (história 40).
//!
//! | Evento | O catálogo... |
//! | --- | --- |
//! | `sellers.storefront.closing.v1` | pausa os anúncios publicados (marcados como pausados pela exclusão) e tira a vitrine do diretório |
//! | `sellers.storefront.reopened.v1` | publica de novo só os que ele mesmo pausou e devolve a vitrine ao diretório |
//! | `sellers.storefront.closed.v1` | retira todos os anúncios (`withdrawn`, sem fotos: título e preço ficam ligados às vendas) e apaga o perfil do diretório |
//!
//! Cada mudança publica o `catalog.listing.*.v1` de sempre, e o
//! `search-indexer` tira (ou devolve) a peça da busca.

use saci_commerce_kit::events::{ConsumeError, Consumer, Event, data};
use saci_commerce_kit::store::{Item, StoreExt, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde::Deserialize;

use crate::api::{Catalog, listing_event};
use crate::model::{ListingRecord, ListingStatus, keys};

#[derive(Debug, Deserialize)]
struct StorefrontEvent {
    storefront_id: String,
}

impl Catalog {
    async fn storefront_listings(&self, storefront: &str) -> Result<Vec<String>, Problem> {
        Ok(self
            .store
            .query_all(keys::storefront(storefront), "LST#".into())
            .await?
            .into_iter()
            .filter_map(|i| i.sk.strip_prefix("LST#").map(str::to_owned))
            .collect())
    }

    /// `closing`: pausa o que está publicado e tira do diretório.
    pub async fn pause_for_closure(&self, storefront: &str) -> Result<usize, Problem> {
        let mut paused = 0;
        for id in self.storefront_listings(storefront).await? {
            let Some((mut r, version)) = self
                .store
                .load::<ListingRecord>(&keys::listing(&id), keys::META)
                .await?
            else {
                continue;
            };
            if r.status != ListingStatus::Published {
                continue;
            }
            r.status = ListingStatus::Paused;
            r.paused_by_closure = true;
            r.updated_at = self.clock.rfc3339();
            self.store
                .write(vec![
                    WriteOp::replace(Item::new(keys::listing(&id), keys::META, &r)?, version),
                    WriteOp::put(Item::new(
                        keys::storefront(storefront),
                        format!("LST#{id}"),
                        &r.summary(),
                    )?),
                    WriteOp::Publish(listing_event("paused", &r)?),
                ])
                .await?;
            paused += 1;
        }
        self.store
            .write(vec![WriteOp::delete(keys::ARTISANS, storefront)])
            .await?;
        Ok(paused)
    }

    /// `reopened`: publica de novo só o que a exclusão pausou.
    pub async fn resume_after_closure(&self, storefront: &str) -> Result<usize, Problem> {
        let mut resumed = 0;
        for id in self.storefront_listings(storefront).await? {
            let Some((mut r, version)) = self
                .store
                .load::<ListingRecord>(&keys::listing(&id), keys::META)
                .await?
            else {
                continue;
            };
            if !(r.status == ListingStatus::Paused && r.paused_by_closure) {
                continue;
            }
            r.status = ListingStatus::Published;
            r.paused_by_closure = false;
            r.updated_at = self.clock.rfc3339();
            self.store
                .write(vec![
                    WriteOp::replace(Item::new(keys::listing(&id), keys::META, &r)?, version),
                    WriteOp::put(Item::new(
                        keys::storefront(storefront),
                        format!("LST#{id}"),
                        &r.summary(),
                    )?),
                    WriteOp::Publish(listing_event("published", &r)?),
                ])
                .await?;
            resumed += 1;
        }
        if self
            .store
            .get(&keys::artisan(storefront), keys::META)
            .await?
            .is_some()
        {
            self.store
                .write(vec![WriteOp::put(Item::new(
                    keys::ARTISANS,
                    storefront,
                    &serde_json::json!({}),
                )?)])
                .await?;
        }
        Ok(resumed)
    }

    /// `closed`: retira tudo e apaga o perfil do diretório. Idempotente.
    pub async fn withdraw_for_closure(&self, storefront: &str) -> Result<usize, Problem> {
        let mut withdrawn = 0;
        for id in self.storefront_listings(storefront).await? {
            let mut ops = vec![WriteOp::delete(
                keys::storefront(storefront),
                format!("LST#{id}"),
            )];
            if let Some((mut r, version)) = self
                .store
                .load::<ListingRecord>(&keys::listing(&id), keys::META)
                .await?
            {
                r.status = ListingStatus::Withdrawn;
                r.paused_by_closure = false;
                r.photos.clear();
                r.updated_at = self.clock.rfc3339();
                ops.push(WriteOp::replace(
                    Item::new(keys::listing(&id), keys::META, &r)?,
                    version,
                ));
                ops.push(WriteOp::Publish(listing_event("withdrawn", &r)?));
            }
            self.store.write(ops).await?;
            withdrawn += 1;
        }
        self.store
            .write(vec![
                WriteOp::delete(keys::ARTISANS, storefront),
                WriteOp::delete(keys::artisan(storefront), keys::META),
            ])
            .await?;
        Ok(withdrawn)
    }
}

/// O consumidor das situações da vitrine na exclusão de conta.
#[derive(Debug, Clone)]
pub struct StorefrontClosure(pub Catalog);

impl Consumer for StorefrontClosure {
    fn name(&self) -> &'static str {
        "catalog-storefront-closure"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &[
            "sellers.storefront.closing.v1",
            "sellers.storefront.reopened.v1",
            "sellers.storefront.closed.v1",
        ]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            let e: StorefrontEvent = data(event)?;
            let n = match event.event_type.as_str() {
                "sellers.storefront.closing.v1" => self.0.pause_for_closure(&e.storefront_id).await,
                "sellers.storefront.reopened.v1" => {
                    self.0.resume_after_closure(&e.storefront_id).await
                }
                _ => self.0.withdraw_for_closure(&e.storefront_id).await,
            }
            .map_err(ConsumeError::from)?;
            tracing::info!(storefront = %e.storefront_id, event = %event.event_type, listings = n, "anúncios ajustados à exclusão de conta");
            Ok(())
        })
    }
}

impl saci_commerce_kit::privacy::PrivacyParticipant for Catalog {
    fn domain(&self) -> &'static str {
        "catalog"
    }

    fn store(&self) -> &dyn saci_commerce_kit::store::DocumentStore {
        self.store.as_ref()
    }

    /// Os anúncios saem pelos eventos da vitrine; aqui, a garantia de que
    /// saíram (o `closed` pode ter se perdido) e a confirmação ao identity.
    fn execute<'a>(
        &'a self,
        s: &'a saci_commerce_kit::privacy::PrivacySubject,
    ) -> BoxFut<'a, Result<saci_commerce_kit::privacy::Counts, Problem>> {
        Box::pin(async move {
            let mut counts = saci_commerce_kit::privacy::Counts::default();
            if s.is_owner() {
                for id in &s.storefront_ids {
                    counts.retained += self.withdraw_for_closure(id).await? as u64;
                    counts.erased += 1;
                }
            }
            Ok(counts)
        })
    }
}

#[cfg(test)]
#[path = "closure_tests.rs"]
mod tests;
