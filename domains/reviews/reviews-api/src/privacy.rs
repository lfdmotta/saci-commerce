//! As avaliações na exclusão de conta (história 40, decisão D1).
//!
//! A avaliação **continua publicada** (texto, nota, fotos, vídeos e o selo de
//! compra verificada), com o autor **"Um usuário"**: saem o nome, a cidade, a
//! UF e a ligação com a conta e com a venda. O resumo das notas não muda.
//!
//! Tabela (além do que está em `lib.rs`):
//!
//! | `pk` | `sk` | Documento |
//! | --- | --- | --- |
//! | `ACC#<conta>` | `<avaliação>` | `{ sale_id, storefront_id, sk, status }`: onde a avaliação está |

use saci_commerce_kit::privacy::{Counts, PrivacyParticipant, PrivacySubject};
use saci_commerce_kit::store::{DocumentStore, Item, StoreExt, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde::Deserialize;
use serde_json::json;

use crate::{ReviewRecord, Reviews};

/// O autor depois da exclusão da conta.
pub const ANONYMOUS: &str = "Um usuário";

/// O índice das avaliações da conta.
pub fn account_key(account: &str) -> String {
    format!("ACC#{account}")
}

#[derive(Debug, Deserialize)]
struct Where {
    sale_id: String,
    storefront_id: String,
    sk: String,
    status: String,
}

fn anonymize(r: &mut ReviewRecord) {
    r.author = json!({ "display_name": ANONYMOUS });
    r.account_id = None;
}

impl Reviews {
    async fn rewrite(&self, pk: String, sk: &str) -> Result<bool, Problem> {
        let Some((mut r, version)) = self.store.load::<ReviewRecord>(&pk, sk).await? else {
            return Ok(false);
        };
        anonymize(&mut r);
        self.store
            .write(vec![WriteOp::replace(Item::new(pk, sk, &r)?, version)])
            .await?;
        Ok(true)
    }
}

impl PrivacyParticipant for Reviews {
    fn domain(&self) -> &'static str {
        "reviews"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn execute<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<Counts, Problem>> {
        Box::pin(async move {
            let mut counts = Counts::default();
            for item in self
                .store
                .query_all(account_key(&s.account_id), String::new())
                .await?
            {
                let w: Where = item.parse()?;
                let changed = if w.status == "published" {
                    let a = self
                        .rewrite(format!("STF#{}", w.storefront_id), &w.sk)
                        .await?;
                    let b = self
                        .rewrite(format!("STFP#{}", w.storefront_id), &w.sk)
                        .await?;
                    a || b
                } else {
                    self.rewrite(format!("REVIEW#{}", item.sk), "META").await?
                };
                // Sai a ligação com a venda e com a conta.
                self.store
                    .write(vec![
                        WriteOp::delete(format!("SALE#{}", w.sale_id), "REVIEW"),
                        WriteOp::delete(item.pk.clone(), item.sk.clone()),
                    ])
                    .await?;
                if changed {
                    counts.anonymized += 1;
                }
            }
            Ok(counts)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use saci_commerce_kit::clock::FixedClock;
    use saci_commerce_kit::cursor::CursorSigner;
    use saci_commerce_kit::http::{HttpService, Request};
    use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
    use saci_commerce_kit::privacy::PrivacyConsumer;
    use saci_commerce_kit::store::MemoryStore;
    use serde_json::Value;

    use super::*;

    #[derive(Debug)]
    struct Sellers;
    impl InternalHandler for Sellers {
        fn call<'a>(&'a self, _op: &'a str, _b: Value) -> BoxFut<'a, Result<Value, Problem>> {
            Box::pin(async {
                reply(
                    &json!({ "storefront_id": "stf_01JC7Q", "brand_name": "Barro Vivo", "url_name": "barro-vivo" }),
                )
            })
        }
    }

    fn review(id: &str, account: Option<&str>) -> ReviewRecord {
        ReviewRecord {
            review_id: id.into(),
            storefront_id: "stf_01JC7Q".into(),
            rating: 5,
            title: "Linda".into(),
            body: "Chegou perfeita".into(),
            author: json!({ "display_name": "Marina S.", "city": "Fortaleza", "state": "CE" }),
            created_at: "2026-11-01T12:00:00Z".into(),
            verified_purchase: true,
            photos: Some(vec![json!({ "url": "https://cdn.saci.art.br/r.jpg" })]),
            status: "published".into(),
            account_id: account.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn the_review_stays_published_as_um_usuario() -> Result<(), String> {
        let local = Arc::new(LocalInternal::new());
        local.register("sellers", Arc::new(Sellers));
        let r = Reviews {
            store: Arc::new(MemoryStore::new()),
            internal: local,
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            cursors: CursorSigner::new(b"teste"),
        };
        r.save("sal_1", &review("rev_1", Some("acc_01BUYER")))
            .await
            .map_err(|p| p.code)?;
        r.save("sal_2", &review("rev_2", Some("acc_01OTHER")))
            .await
            .map_err(|p| p.code)?;
        let c = PrivacyConsumer(r.clone());
        let s = PrivacySubject {
            request_id: "prv_1".into(),
            account_id: "acc_01BUYER".into(),
            kind: Some("delete".into()),
            ..PrivacySubject::default()
        };
        c.on("identity.privacy.execute.v1", &s)
            .await
            .map_err(|p| p.code)?;
        let page = r
            .handle(Request::new("GET", "/v1/reviews/storefronts/barro-vivo"))
            .await;
        assert_eq!(page.status, 200, "{}", page.body);
        let body: Value = serde_json::from_str(&page.body).map_err(|e| e.to_string())?;
        let items = body["items"].as_array().cloned().unwrap_or_default();
        assert_eq!(items.len(), 2, "as duas continuam publicadas");
        let mine = items
            .iter()
            .find(|i| i["review_id"] == "rev_1")
            .ok_or("sem a avaliação")?;
        assert_eq!(mine["author"], json!({ "display_name": ANONYMOUS }));
        assert_eq!(mine["body"], "Chegou perfeita");
        assert_eq!(mine["verified_purchase"], true);
        assert!(mine["photos"].as_array().is_some_and(|p| !p.is_empty()));
        assert!(mine.get("account_id").is_none());
        let other = items
            .iter()
            .find(|i| i["review_id"] == "rev_2")
            .ok_or("sem a outra")?;
        assert_eq!(other["author"]["display_name"], "Marina S.");
        assert_eq!(body["summary"]["total_reviews"], 2, "o resumo não muda");
        // A ligação com a venda saiu.
        assert!(
            r.store
                .get("SALE#sal_1", "REVIEW")
                .await
                .map_err(|e| e.to_string())?
                .is_none()
        );
        Ok(())
    }
}
