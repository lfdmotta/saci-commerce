//! Os anúncios na exportação de dados (história 41): `lojista/anuncios`, só
//! para a pessoa responsável pela vitrine.
//!
//! Todos os anúncios ainda guardados (publicados, pausados e retirados), pelo
//! índice da vitrine (`STF#<vitrine>`), cada um como guardado, com as fotos (e
//! vídeos) como arquivos; e o perfil do diretório (`ART#<vitrine>`).

use saci_commerce_kit::export::{ExportContext, PrivacyExporter, redacted, sink_problem};
use saci_commerce_kit::store::{DocumentStore, StoreExt};
use saci_commerce_kit::{BoxFut, Problem};
use saci_export::{Section, SectionCount, SectionStatus};

use crate::api::Catalog;
use crate::model::keys;

impl Catalog {
    async fn export_listings(&self, ctx: &ExportContext<'_>) -> Result<Vec<SectionCount>, Problem> {
        let section = Section::SellerListings;
        let mut listings = ctx.writer(section, "anuncios", "saci-commerce/catalog");
        let mut profile = ctx.writer(section, "perfil_do_diretorio", "saci-commerce/catalog");
        if !ctx.subject.is_owner() {
            listings.mark(
                SectionStatus::Unavailable,
                "Só a pessoa responsável pela vitrine pode exportar os anúncios.",
            );
        }
        for storefront in ctx
            .subject
            .storefront_ids
            .iter()
            .filter(|_| ctx.subject.is_owner())
        {
            for item in self
                .store
                .query_all(keys::storefront(storefront), "LST#".into())
                .await?
            {
                let id = item.sk.trim_start_matches("LST#").to_owned();
                if let Some(doc) = self.store.get(&keys::listing(&id), "META").await? {
                    listings
                        .push(id, redacted(doc.doc, &[]))
                        .await
                        .map_err(sink_problem)?;
                }
            }
            if let Some(doc) = self.store.get(&keys::artisan(storefront), "META").await? {
                profile
                    .push(storefront.clone(), redacted(doc.doc, &[]))
                    .await
                    .map_err(sink_problem)?;
            }
        }
        Ok(vec![
            listings.finish().await.map_err(sink_problem)?,
            profile.finish().await.map_err(sink_problem)?,
        ])
    }
}

impl PrivacyExporter for Catalog {
    fn domain(&self) -> &'static str {
        "catalog"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn sections(&self) -> &'static [Section] {
        &[Section::SellerListings]
    }

    fn export<'a>(
        &'a self,
        ctx: &'a ExportContext<'a>,
        _section: Section,
    ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>> {
        Box::pin(self.export_listings(ctx))
    }
}

#[cfg(test)]
#[allow(unused_imports)]
mod tests {
    use std::sync::Arc;

    use saci_commerce_kit::clock::FixedClock;
    use saci_commerce_kit::export::run_in_memory;
    use saci_commerce_kit::internal::LocalInternal;
    use saci_commerce_kit::store::{DocumentStore, Item, MemoryStore, WriteOp};
    use saci_export::{FileResolver, MemorySink, ObjectRef, Section, SectionStatus};
    use serde_json::{Value, json};

    async fn put(store: &MemoryStore, pk: &str, sk: &str, doc: Value) -> Result<(), String> {
        store
            .write(vec![WriteOp::put(
                Item::new(pk, sk, &doc).map_err(|e| e.to_string())?,
            )])
            .await
            .map_err(|e| e.to_string())
    }

    use saci_commerce_kit::cursor::CursorSigner;

    use crate::api::Catalog;

    /// Todos os anúncios, em qualquer situação, e o perfil do diretório; 2.500
    /// anúncios saem em 3 páginas.
    #[tokio::test]
    async fn every_listing_in_pages() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        for i in 0..2_500 {
            let id = format!("lst_{i:05}");
            let status = ["published", "paused", "withdrawn"][i % 3];
            put(&store, "STF#stf_01JC7Q", &format!("LST#{id}"), json!({})).await?;
            put(
                &store,
                &format!("LST#{id}"),
                "META",
                json!({ "id": id, "title": "Vaso", "status": status }),
            )
            .await?;
        }
        put(
            &store,
            "ART#stf_01JC7Q",
            "META",
            json!({ "storefront_id": "stf_01JC7Q", "bio": "Barro" }),
        )
        .await?;
        let c = Catalog {
            store,
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            internal: Arc::new(LocalInternal::new()),
            cursors: CursorSigner::new(b"teste"),
        };
        let sink = Arc::new(MemorySink::new());
        let counts = run_in_memory(
            c,
            "acc_1",
            vec![Section::SellerListings],
            true,
            Vec::new(),
            sink.clone(),
        )
        .await
        .map_err(|p| p.code)?;
        assert_eq!(counts.iter().map(|c| c.records).sum::<u64>(), 2_501);
        let pages = sink
            .envelopes()
            .iter()
            .filter(|e| e.kind == "anuncios")
            .count();
        assert_eq!(pages, 3);
        let statuses: std::collections::BTreeSet<String> = sink
            .envelopes()
            .iter()
            .filter(|e| e.kind == "anuncios")
            .flat_map(|e| {
                e.items
                    .iter()
                    .map(|i| i.data["status"].as_str().unwrap_or_default().to_owned())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(statuses.len(), 3);
        Ok(())
    }
}
