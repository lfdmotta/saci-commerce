//! A vitrine na exportação de dados (história 41): `lojista/vitrine`, só para
//! a pessoa responsável.
//!
//! | Tipo | O que sai |
//! | --- | --- |
//! | `vitrine` | O documento da vitrine como guardado (nome, endereço, frase, paleta, letras, logotipo e foto de abertura como arquivos, CNPJ mascarado e razão social) |
//! | `equipe` | Cada pessoa pela lista: primeiro nome (depois do aceite), CPF mascarado, situação e permissões. Sem conta, sem digital do CPF (CA 09) |
//! | `conferencias` | Só o tipo e a data de cada conferência (decisão R2: o resultado da Receita não sai) |
//!
//! O endereço do ateliê vai como referência (`address_refs`); o identity o abre no cofre.

use saci_commerce_kit::export::{ExportContext, PrivacyExporter, redacted, sink_problem};
use saci_commerce_kit::store::{DocumentStore, StoreExt};
use saci_commerce_kit::{BoxFut, Problem};
use saci_export::{Section, SectionCount, SectionStatus, allow_only};
use serde_json::{Value, json};

use crate::api::Sellers;

/// O que sai de cada pessoa da equipe (CA 09).
pub const TEAM_FIELDS: &[&str] = &["id", "cpf_masked", "status", "permissions", "added_at"];

/// O que sai de cada conferência (R2).
pub const CHECK_FIELDS: &[&str] = &["check_id", "kind", "at"];

impl Sellers {
    async fn export_storefronts(
        &self,
        ctx: &ExportContext<'_>,
    ) -> Result<Vec<SectionCount>, Problem> {
        let section = Section::SellerStorefront;
        let mut vitrine = ctx.writer(section, "vitrine", "saci-commerce/sellers");
        let mut team = ctx.writer(section, "equipe", "saci-commerce/sellers");
        let mut checks = ctx.writer(section, "conferencias", "saci-commerce/sellers");
        if !ctx.subject.is_owner() {
            vitrine.mark(
                SectionStatus::Unavailable,
                "Só a pessoa responsável pela vitrine pode exportar a vitrine.",
            );
        }
        let mut refs = Vec::new();
        for storefront in ctx
            .subject
            .storefront_ids
            .iter()
            .filter(|_| ctx.subject.is_owner())
        {
            for item in self
                .store
                .query_all(format!("STF#{storefront}"), String::new())
                .await?
            {
                if item.sk == "META" {
                    if let Some(r) = item.doc["business_address_ref"].as_str() {
                        refs.push(r.to_owned());
                    }
                    vitrine
                        .push(
                            storefront.clone(),
                            redacted(item.doc, &["business_address_ref"]),
                        )
                        .await
                        .map_err(sink_problem)?;
                } else if item.sk.starts_with("MEMBER#") {
                    let mut m = allow_only(&item.doc, TEAM_FIELDS);
                    if let Some(first) = item.doc["name"]
                        .as_str()
                        .and_then(|n| n.split_whitespace().next())
                    {
                        m["first_name"] = json!(first);
                    }
                    let id = m["id"].as_str().unwrap_or(&item.sk).to_owned();
                    team.push(id, m).await.map_err(sink_problem)?;
                }
            }
        }
        if ctx.subject.is_owner() {
            for item in self
                .store
                .query_all(format!("ACC#{}", ctx.subject.account_id), "CHECK#".into())
                .await?
            {
                let c: Value = allow_only(&item.doc, CHECK_FIELDS);
                checks
                    .push(item.sk.clone(), c)
                    .await
                    .map_err(sink_problem)?;
            }
        }
        ctx.address_refs(section, &refs).await?;
        Ok(vec![
            vitrine.finish().await.map_err(sink_problem)?,
            team.finish().await.map_err(sink_problem)?,
            checks.finish().await.map_err(sink_problem)?,
        ])
    }
}

impl PrivacyExporter for Sellers {
    fn domain(&self) -> &'static str {
        "sellers"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn sections(&self) -> &'static [Section] {
        &[Section::SellerStorefront]
    }

    fn export<'a>(
        &'a self,
        ctx: &'a ExportContext<'a>,
        _section: Section,
    ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>> {
        Box::pin(self.export_storefronts(ctx))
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

    use saci_commerce_kit::grants::MemoryGrants;

    use crate::api::Sellers;

    fn sellers(store: Arc<MemoryStore>) -> Sellers {
        Sellers {
            store,
            grants: Arc::new(MemoryGrants::default()),
            internal: Arc::new(LocalInternal::new()),
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            cdn_base_url: "https://cdn.saci.art.br".into(),
        }
    }

    /// CA 09 e R2: a equipe reduzida; das conferências, só o tipo e a data.
    #[tokio::test]
    async fn storefront_team_and_checks() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        put(&store, "STF#stf_01JC7Q", "META", json!({ "id": "stf_01JC7Q", "name": "Ateliê Barro Vivo", "logo_url": "https://cdn.saci.art.br/media/logo.png", "business_address_ref": "addr_atelie", "cnpj_masked": "11.***.***/0001-81" })).await?;
        put(&store, "STF#stf_01JC7Q", "MEMBER#tmb_1", json!({ "id": "tmb_1", "storefront_id": "stf_01JC7Q", "account_id": "acc_joana", "cpf_masked": "***.***.447-05", "cpf_fingerprint": "abc", "name": "Joana Lima", "status": "active", "permissions": ["anuncios"], "added_at": "t" })).await?;
        put(&store, "ACC#acc_1", "CHECK#chk_1", json!({ "check_id": "chk_1", "kind": "identity", "official_name": "HELENA DE SOUZA", "at": 1 })).await?;
        let sink = Arc::new(MemorySink::new());
        sink.add_source(
            ObjectRef {
                bucket: "cdn".into(),
                key: "media/logo.png".into(),
            },
            b"logo".to_vec(),
        );
        let res = vec![FileResolver::url(
            "https://cdn.saci.art.br/media/",
            "cdn",
            "media/",
        )];
        let counts = run_in_memory(
            sellers(store.clone()),
            "acc_1",
            vec![Section::SellerStorefront],
            true,
            res,
            sink.clone(),
        )
        .await
        .map_err(|p| p.code)?;
        assert_eq!(counts.iter().map(|c| c.records).sum::<u64>(), 3);
        let envs = sink.envelopes();
        let get = |k: &str| {
            envs.iter()
                .find(|e| e.kind == k)
                .map_or(Value::Null, |e| e.items[0].data.clone())
        };
        assert_eq!(get("equipe")["first_name"], "Joana");
        let team = get("equipe").to_string();
        assert!(
            !team.contains("Lima") && !team.contains("acc_joana") && !team.contains("abc"),
            "{team}"
        );
        assert!(get("conferencias").get("official_name").is_none());
        assert_eq!(get("address_refs")["address_ref"], "addr_atelie");
        assert_eq!(
            envs.iter()
                .find(|e| e.kind == "vitrine")
                .map(|e| e.items[0].files.len()),
            Some(1)
        );
        // Quem não é responsável não leva a vitrine.
        let sink = Arc::new(MemorySink::new());
        // Outro armazenamento: o mesmo pedido não é exportado duas vezes.
        let counts = run_in_memory(
            sellers(Arc::new(MemoryStore::new())),
            "acc_1",
            vec![Section::SellerStorefront],
            false,
            Vec::new(),
            sink.clone(),
        )
        .await
        .map_err(|p| p.code)?;
        assert_eq!(counts[0].status, SectionStatus::Unavailable);
        Ok(())
    }
}
