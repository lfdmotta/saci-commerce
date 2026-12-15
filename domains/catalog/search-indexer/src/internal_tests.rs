//! Testes de `search_internal` com as sementes do catálogo (história 07).

use std::sync::Arc;
use std::time::Duration;

use saci_catalog_api::api::Catalog;
use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal};
use saci_commerce_kit::store::MemoryStore;
use serde_json::{Value, json};

use crate::indexer::Indexer;
use crate::internal::SearchInternal;
use crate::search::Search;

async fn handler() -> Result<SearchInternal, String> {
    let clock = Arc::new(FixedClock::at(1_800_000_000));
    let catalog = Catalog {
        store: Arc::new(MemoryStore::new()),
        clock: clock.clone(),
        internal: Arc::new(LocalInternal::new()),
        cursors: CursorSigner::new(b"teste"),
    };
    saci_catalog_api::seed::migrate(&catalog, true)
        .await
        .map_err(|p| p.code)?;
    let indexer = Indexer {
        catalog: Arc::clone(&catalog.store),
        search: Arc::new(MemoryStore::new()),
        clock: clock.clone(),
    };
    indexer.rebuild().await.map_err(|p| p.code)?;
    let search = Search::new(
        Arc::clone(&indexer.search),
        clock,
        CursorSigner::new(b"teste"),
        Duration::ZERO,
    );
    Ok(SearchInternal {
        indexer,
        search: Arc::new(search),
    })
}

async fn items(h: &SearchInternal, body: Value) -> Result<Vec<Value>, String> {
    let out = h.call("search_internal", body).await.map_err(|p| p.code)?;
    Ok(out["items"].as_array().cloned().unwrap_or_default())
}

#[tokio::test]
async fn cada_filtro_e_respeitado() -> Result<(), String> {
    let h = handler().await?;
    let all = items(&h, json!({ "filters": {}, "limit": 50 })).await?;
    let seeded = saci_catalog_api::seed::launch_json()
        .map_err(|p| p.code)?
        .get("listings")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert_eq!(all.len(), seeded);

    let cheap = items(
        &h,
        json!({ "filters": { "price_max": 10000 }, "limit": 50 }),
    )
    .await?;
    assert_ne!(cheap.len(), 0);
    assert!(
        cheap
            .iter()
            .all(|l| l["price"]["amount"].as_i64() <= Some(10_000))
    );

    let pricey = items(
        &h,
        json!({ "filters": { "price_min": 30000 }, "limit": 50 }),
    )
    .await?;
    assert!(
        pricey
            .iter()
            .all(|l| l["price"]["amount"].as_i64() >= Some(30_000))
    );

    let ne = items(
        &h,
        json!({ "filters": { "region": "Nordeste" }, "limit": 50 }),
    )
    .await?;
    assert_ne!(ne.len(), 0);
    assert!(ne.iter().all(|l| l["artisan"]["region"] == "Nordeste"));

    let pb = items(&h, json!({ "filters": { "state": "PB" }, "limit": 50 })).await?;
    assert!(pb.iter().all(|l| l["artisan"]["state"] == "PB"));

    let cat = all[0]["category"]["slug"].clone();
    let same = items(&h, json!({ "filters": { "category": cat }, "limit": 50 })).await?;
    assert!(same.iter().all(|l| l["category"]["slug"] == cat));

    let ready = items(
        &h,
        json!({ "filters": { "ready_to_ship": true }, "limit": 50 }),
    )
    .await?;
    // Todas menos as duas esgotadas das sementes.
    assert_eq!(ready.len(), seeded - 2);
    assert!(ready.iter().all(|l| l["availability"] == "ready_to_ship"));

    let quick = items(
        &h,
        json!({ "filters": { "max_production_days": 10 }, "limit": 50 }),
    )
    .await?;
    assert_eq!(quick.len(), seeded - 2);

    let one = all[1]["id"].clone();
    let by_id = items(&h, json!({ "filters": {}, "ids": [one], "limit": 5 })).await?;
    assert_eq!(by_id.len(), 1);

    let limited = items(&h, json!({ "filters": {}, "limit": 3 })).await?;
    assert_eq!(limited.len(), 3);
    Ok(())
}

#[tokio::test]
async fn sem_sinal_pago() -> Result<(), String> {
    let h = handler().await?;
    for l in items(&h, json!({ "filters": {}, "limit": 50 })).await? {
        let o = l.as_object().ok_or("anúncio não é objeto")?;
        for field in ["placements", "rank", "sponsored", "seq"] {
            assert!(!o.contains_key(field), "{field} na saída");
        }
    }
    Ok(())
}

#[tokio::test]
async fn recusa_pedido_fora_do_contrato() -> Result<(), String> {
    let h = handler().await?;
    for body in [
        json!({ "filters": {}, "limit": 51 }),
        json!({ "filters": {}, "limit": 0 }),
        json!({ "filters": { "region": "Marte" }, "limit": 5 }),
        json!({ "filters": { "placement": "home.hero" }, "limit": 5 }),
    ] {
        let err = h
            .call("search_internal", body)
            .await
            .err()
            .ok_or("aceitou")?;
        assert_eq!(err.code, "validation-failed");
    }
    Ok(())
}
