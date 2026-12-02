//! O perfil na exportação de dados (história 41): `consumidor/dados-pessoais`. Tudo o que a conta guarda em `ACC#<conta>` (perfil, nome preferido, favoritos, novidades), como guardado.

use saci_commerce_kit::export::{ExportContext, PrivacyExporter, export_partition};
use saci_commerce_kit::store::DocumentStore;
use saci_commerce_kit::{BoxFut, Problem};
use saci_export::{Section, SectionCount};

use crate::Customers;

impl PrivacyExporter for Customers {
    fn domain(&self) -> &'static str {
        "customers"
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
                    "perfil",
                    "saci-commerce/customers",
                    &[],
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

    use saci_commerce_kit::cursor::CursorSigner;

    use crate::Customers;

    #[tokio::test]
    async fn the_whole_profile_partition_goes() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        put(
            &store,
            "ACC#acc_1",
            "PROFILE",
            json!({ "preferred_name": "Marina", "version": 3 }),
        )
        .await?;
        put(
            &store,
            "ACC#acc_1",
            "FAV#lst_1",
            json!({ "listing_id": "lst_1" }),
        )
        .await?;
        put(
            &store,
            "ACC#acc_2",
            "PROFILE",
            json!({ "preferred_name": "Outra" }),
        )
        .await?;
        let c = Customers {
            store,
            internal: Arc::new(LocalInternal::new()),
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            cursors: CursorSigner::new(b"teste"),
            hash_key: b"chave".to_vec(),
        };
        let sink = Arc::new(MemorySink::new());
        let counts = run_in_memory(
            c,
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
        assert!(
            text.contains("Marina") && !text.contains("Outra") && !text.contains("\"version\"")
        );
        Ok(())
    }
}
