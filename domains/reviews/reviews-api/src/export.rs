//! As avaliações na exportação de dados (história 41): `consumidor/avaliacoes`.
//!
//! Pelo índice da conta (`ACC#<conta>`, da história 40), cada avaliação sai
//! **como guardada** (sem os campos internos), e as fotos e os vídeos que ela
//! cita vão como arquivos. Um campo novo (vídeos, por exemplo) sai sozinho.

use saci_commerce_kit::export::{ExportContext, PrivacyExporter, redacted, sink_problem};
use saci_commerce_kit::store::{DocumentStore, StoreExt};
use saci_commerce_kit::{BoxFut, Problem};
use saci_export::{Section, SectionCount};
use serde_json::Value;

use crate::Reviews;
use crate::privacy::account_key;

impl Reviews {
    async fn export_reviews(&self, ctx: &ExportContext<'_>) -> Result<Vec<SectionCount>, Problem> {
        let mut w = ctx.writer(Section::BuyerReviews, "avaliacoes", "saci-commerce/reviews");
        for item in self
            .store
            .query_all(account_key(&ctx.subject.account_id), String::new())
            .await?
        {
            let index: Value = item.parse()?;
            let storefront = index["storefront_id"].as_str().unwrap_or_default();
            let sk = index["sk"].as_str().unwrap_or(&item.sk);
            let (pk, sk) = if index["status"] == "published" {
                (format!("STF#{storefront}"), sk.to_owned())
            } else {
                (format!("REVIEW#{}", item.sk), "META".to_owned())
            };
            if let Some(doc) = self.store.get(&pk, &sk).await? {
                w.push(item.sk.clone(), redacted(doc.doc, &[]))
                    .await
                    .map_err(sink_problem)?;
            }
        }
        Ok(vec![w.finish().await.map_err(sink_problem)?])
    }
}

impl PrivacyExporter for Reviews {
    fn domain(&self) -> &'static str {
        "reviews"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn sections(&self) -> &'static [Section] {
        &[Section::BuyerReviews]
    }

    fn export<'a>(
        &'a self,
        ctx: &'a ExportContext<'a>,
        _section: Section,
    ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>> {
        Box::pin(self.export_reviews(ctx))
    }
}

#[cfg(test)]
#[allow(unused_imports, clippy::case_sensitive_file_extension_comparisons)]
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

    use crate::Reviews;

    /// CA 07: um campo novo (vídeos) sai sem mudar o exportador, com o arquivo.
    #[tokio::test]
    async fn reviews_go_with_photos_and_new_videos() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        put(&store, "ACC#acc_1", "rev_1", json!({ "sale_id": "sal_1", "storefront_id": "stf_1", "sk": "2026#rev_1", "status": "published" })).await?;
        put(
            &store,
            "STF#stf_1",
            "2026#rev_1",
            json!({
                "review_id": "rev_1", "rating": 5, "title": "Linda", "body": "Chegou bem.",
                "photos": [{ "url": "https://cdn.saci.art.br/media/a.webp" }],
                "videos": [{ "url": "https://cdn.saci.art.br/media/v.mp4" }],
                "account_id": "acc_1"
            }),
        )
        .await?;
        let sink = Arc::new(MemorySink::new());
        sink.add_source(
            ObjectRef {
                bucket: "cdn".into(),
                key: "media/a.webp".into(),
            },
            b"foto".to_vec(),
        );
        sink.add_source(
            ObjectRef {
                bucket: "cdn".into(),
                key: "media/v.mp4".into(),
            },
            b"video".to_vec(),
        );
        let r = Reviews {
            store,
            internal: Arc::new(LocalInternal::new()),
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            cursors: CursorSigner::new(b"teste"),
        };
        let res = vec![FileResolver::url(
            "https://cdn.saci.art.br/media/",
            "cdn",
            "media/",
        )];
        let counts = run_in_memory(
            r,
            "acc_1",
            vec![Section::BuyerReviews],
            false,
            res,
            sink.clone(),
        )
        .await
        .map_err(|p| p.code)?;
        assert_eq!(
            (counts[0].records, counts[0].files, counts[0].status),
            (1, 2, SectionStatus::Complete)
        );
        let item = &sink.envelopes()[0].items[0];
        assert_eq!(
            item.data["videos"][0]["url"],
            "https://cdn.saci.art.br/media/v.mp4"
        );
        assert!(item.files.iter().any(|f| f.path.ends_with(".mp4")));
        Ok(())
    }
}
