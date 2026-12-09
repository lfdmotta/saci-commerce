//! `public_listings` e `listing_details` para a Caipora (história 07): sem sinal pago.

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal};
use saci_commerce_kit::store::MemoryStore;
use serde_json::json;

use crate::api::Catalog;

#[tokio::test]
async fn public_listings_sem_patrocinio_nem_posicao() -> Result<(), String> {
    let c = Catalog {
        store: Arc::new(MemoryStore::new()),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        internal: Arc::new(LocalInternal::new()),
        cursors: CursorSigner::new(b"teste"),
    };
    crate::seed::migrate(&c, true).await.map_err(|p| p.code)?;
    let launch: serde_json::Value =
        serde_json::from_str(include_str!("../migrations/0001-launch-catalog.json"))
            .map_err(|e| e.to_string())?;
    // As três peças patrocinadas das sementes.
    let ids: Vec<_> = launch["listings"]
        .as_array()
        .ok_or("sem peças")?
        .iter()
        .filter(|l| l["sponsored"].is_string())
        .map(|l| l["id"].clone())
        .collect();
    assert_eq!(ids.len(), 3);
    let out = c
        .call("public_listings", json!({ "ids": ids }))
        .await
        .map_err(|p| p.code)?;
    let items = out["items"].as_array().ok_or("sem items")?;
    assert_eq!(items.len(), 3);
    for l in items {
        let o = l.as_object().ok_or("anúncio não é objeto")?;
        for field in ["sponsored", "placements", "rank"] {
            assert!(!o.contains_key(field), "{field} na saída");
        }
        assert!(o.contains_key("production_days"));
    }
    Ok(())
}

#[tokio::test]
async fn listing_details_traz_a_ficha_sem_patrocinio() -> Result<(), String> {
    let c = Catalog {
        store: Arc::new(MemoryStore::new()),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        internal: Arc::new(LocalInternal::new()),
        cursors: CursorSigner::new(b"teste"),
    };
    crate::seed::migrate(&c, true).await.map_err(|p| p.code)?;
    let launch: serde_json::Value =
        serde_json::from_str(include_str!("../migrations/0001-launch-catalog.json"))
            .map_err(|e| e.to_string())?;
    let mut ids: Vec<_> = launch["listings"]
        .as_array()
        .ok_or("sem peças")?
        .iter()
        .filter(|l| l["sponsored"].is_string())
        .map(|l| l["id"].clone())
        .collect();
    ids.push(json!("lst_nao_existe"));
    let out = c
        .call("listing_details", json!({ "ids": ids }))
        .await
        .map_err(|p| p.code)?;
    let items = out["items"].as_array().ok_or("sem items")?;
    assert_eq!(items.len(), 3, "o id que não existe é omitido");
    for l in items {
        let o = l.as_object().ok_or("ficha não é objeto")?;
        for field in ["sponsored", "placements", "rank"] {
            assert!(!o.contains_key(field), "{field} na saída");
        }
        for field in ["description", "customizable", "category_path", "attributes"] {
            assert!(o.contains_key(field), "{field} faltando");
        }
    }
    Ok(())
}
