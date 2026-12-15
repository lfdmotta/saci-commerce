//! Testes dos anúncios na exclusão de conta (história 40).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::LocalInternal;
use saci_commerce_kit::privacy::{PrivacyConsumer, PrivacySubject};
use saci_commerce_kit::store::{Item, MemoryStore, StoreExt, WriteOp};
use saci_commerce_kit::types::Money;

use crate::api::Catalog;
use crate::model::{ListingRecord, ListingStatus, Photo, keys};

const STF: &str = "stf_01JC7Q";

fn listing(id: &str, status: ListingStatus) -> ListingRecord {
    ListingRecord {
        id: id.into(),
        storefront_id: STF.into(),
        title: "Tigela".into(),
        description: "Cerâmica".into(),
        category: "ceramica".into(),
        category_path: None,
        price: Money {
            amount: 8_900,
            currency: "BRL".into(),
        },
        compare_at_price: None,
        quantity: 1,
        stock: 1,
        production_days: 0,
        customizable: false,
        customization: None,
        ships_abroad: false,
        attributes: vec![],
        photos: vec![Photo {
            photo_id: "pho_1".into(),
            url: "https://cdn.saci.art.br/p.jpg".into(),
            alt: String::new(),
            width: None,
            height: None,
        }],
        status,
        paused_by_closure: false,
        curated_badges: vec![],
        materials: vec![],
        tags: vec![],
        section: None,
        rank: 0,
        placements: vec![],
        sponsored: None,
        seq: 0,
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-01T00:00:00Z".into(),
        published_at: None,
    }
}

async fn catalog() -> Result<Catalog, String> {
    let c = Catalog {
        store: Arc::new(MemoryStore::new()),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        internal: Arc::new(LocalInternal::new()),
        cursors: CursorSigner::new(b"teste"),
    };
    let mut ops = Vec::new();
    for (id, status) in [
        ("lst_pub", ListingStatus::Published),
        ("lst_mine", ListingStatus::Paused),
    ] {
        let r = listing(id, status);
        ops.push(WriteOp::put(
            Item::new(keys::listing(id), keys::META, &r).map_err(|e| e.to_string())?,
        ));
        ops.push(WriteOp::put(
            Item::new(keys::storefront(STF), format!("LST#{id}"), &r.summary())
                .map_err(|e| e.to_string())?,
        ));
    }
    ops.push(WriteOp::put(
        Item::new(keys::ARTISANS, STF, &serde_json::json!({})).map_err(|e| e.to_string())?,
    ));
    c.store.write(ops).await.map_err(|e| e.to_string())?;
    Ok(c)
}

async fn status(c: &Catalog, id: &str) -> Result<(ListingStatus, usize), String> {
    let (r, _) = c
        .store
        .load::<ListingRecord>(&keys::listing(id), keys::META)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("sem anúncio")?;
    Ok((r.status, r.photos.len()))
}

#[tokio::test]
async fn closing_pauses_reopening_restores_only_what_it_paused() -> Result<(), String> {
    let c = catalog().await?;
    assert_eq!(c.pause_for_closure(STF).await.map_err(|p| p.code)?, 1);
    assert_eq!(status(&c, "lst_pub").await?.0, ListingStatus::Paused);
    assert!(
        c.store
            .get(keys::ARTISANS, STF)
            .await
            .map_err(|e| e.to_string())?
            .is_none(),
        "fora do diretório"
    );
    assert_eq!(c.resume_after_closure(STF).await.map_err(|p| p.code)?, 1);
    assert_eq!(status(&c, "lst_pub").await?.0, ListingStatus::Published);
    // O que a vitrine já tinha pausado continua pausado.
    assert_eq!(status(&c, "lst_mine").await?.0, ListingStatus::Paused);
    Ok(())
}

#[tokio::test]
async fn execution_withdraws_everything_without_photos() -> Result<(), String> {
    let c = catalog().await?;
    let consumer = PrivacyConsumer(c.clone());
    let s = PrivacySubject {
        request_id: "prv_1".into(),
        account_id: "acc_1".into(),
        kind: Some("delete".into()),
        roles: vec!["buyer".into(), "owner".into()],
        storefront_ids: vec![STF.into()],
    };
    consumer
        .on("identity.privacy.execute.v1", &s)
        .await
        .map_err(|p| p.code)?;
    assert_eq!(status(&c, "lst_pub").await?, (ListingStatus::Withdrawn, 0));
    assert_eq!(status(&c, "lst_mine").await?, (ListingStatus::Withdrawn, 0));
    // Repetir (restauração de backup) não é erro.
    consumer
        .on("identity.privacy.execute.v1", &s)
        .await
        .map_err(|p| p.code)?;
    Ok(())
}
