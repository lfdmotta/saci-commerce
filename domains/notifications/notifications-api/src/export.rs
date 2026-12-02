//! As preferências e os aparelhos na exportação de dados (história 41): `consumidor/dados-pessoais`. O token de push não sai: ele não identifica a pessoa e só serve para enviar avisos.

use saci_commerce_kit::export::{ExportContext, PrivacyExporter, export_partition};
use saci_commerce_kit::store::DocumentStore;
use saci_commerce_kit::{BoxFut, Problem};
use saci_export::{Section, SectionCount};

use crate::Notifications;

impl PrivacyExporter for Notifications {
    fn domain(&self) -> &'static str {
        "notifications"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn sections(&self) -> &'static [Section] {
        &[Section::BuyerPersonal]
    }

    fn export<'a>(
        &'a self,
        ctx: &'a ExportContext<'a>,
        section: Section,
    ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>> {
        Box::pin(async move {
            let pk = format!("ACC#{}", ctx.subject.account_id);
            Ok(vec![
                export_partition(
                    ctx,
                    self.store.as_ref(),
                    pk,
                    section,
                    "avisos",
                    "saci-commerce/notifications",
                    &["push_token", "token"],
                )
                .await?,
            ])
        })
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

    use crate::Notifications;

    /// O token de push nunca sai.
    #[tokio::test]
    async fn devices_go_without_the_push_token() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        put(&store, "ACC#acc_1", "DEVICE#i1", json!({ "installation_id": "i1", "platform": "ios", "push_token": "ExponentPushToken[segredo]", "updated_at": "t" })).await?;
        put(&store, "ACC#acc_1", "PREFS", json!({ "marketing": false })).await?;
        let n = Notifications {
            store,
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            hash_key: b"chave".to_vec(),
        };
        let sink = Arc::new(MemorySink::new());
        let counts = run_in_memory(
            n,
            "acc_1",
            vec![Section::BuyerPersonal],
            false,
            Vec::new(),
            sink.clone(),
        )
        .await
        .map_err(|p| p.code)?;
        assert_eq!(counts[0].records, 2);
        let text = serde_json::to_string(&sink.envelopes()).map_err(|e| e.to_string())?;
        assert!(text.contains("ios") && !text.contains("segredo"), "{text}");
        let _ = SectionStatus::Complete;
        Ok(())
    }
}
