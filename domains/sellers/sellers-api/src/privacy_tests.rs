//! Testes das vitrines na exclusão de conta (história 40).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::grants::{Grant, GrantStore, MemoryGrants};
use saci_commerce_kit::http::{HttpService, Request};
use saci_commerce_kit::internal::LocalInternal;
use saci_commerce_kit::privacy::{PrivacyConsumer, PrivacySubject};
use saci_commerce_kit::store::{Item, MemoryStore, WriteOp};
use serde_json::json;

use crate::api::Sellers;
use crate::model::{Location, MemberRecord, Membership, StorefrontRecord, UrlRecord, keys};
use crate::privacy::CLOSED;

const OWNER: &str = "acc_01OWNER";
const MATE: &str = "acc_01MATE";
const STF: &str = "stf_01JC7Q";

fn item<T: serde::Serialize>(pk: String, sk: &str, doc: &T) -> Result<WriteOp, String> {
    Ok(WriteOp::put(
        Item::new(pk, sk, doc).map_err(|e| e.to_string())?,
    ))
}

async fn sellers() -> Result<(Sellers, Arc<MemoryGrants>), String> {
    let store = Arc::new(MemoryStore::new());
    let grants = Arc::new(MemoryGrants::new());
    let s = Sellers {
        store: store.clone(),
        grants: grants.clone(),
        internal: Arc::new(LocalInternal::new()),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        cdn_base_url: "https://cdn.saci.art.br".into(),
    };
    let record = StorefrontRecord {
        id: STF.into(),
        owner_account_id: OWNER.into(),
        brand_name: "Barro Vivo".into(),
        slogan: Some("Cerâmica do Cariri".into()),
        url_name: "barro-vivo".into(),
        sells_with: "cpf".into(),
        status: "published".into(),
        paused_from: None,
        location: Location {
            city: "Juazeiro do Norte".into(),
            state: "CE".into(),
            country: None,
        },
        business_address_ref: Some("addr_01".into()),
        cnpj_masked: None,
        palette: None,
        font_option_id: None,
        logo_url: Some("https://cdn.saci.art.br/logo.png".into()),
        hero_image_url: None,
        accepted_seller_terms_version: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: None,
    };
    let member = |id: &str, account: Option<&str>, status: &str| MemberRecord {
        id: id.into(),
        storefront_id: STF.into(),
        account_id: account.map(str::to_owned),
        cpf_masked: "***.456.789-**".into(),
        cpf_fingerprint: Some(format!("fp-{id}")),
        name: None,
        status: status.into(),
        permissions: vec!["pedidos".into()],
        added_at: "2026-01-01T00:00:00Z".into(),
    };
    let ops = vec![
        item(keys::storefront(STF), keys::META, &record)?,
        item(
            keys::url("barro-vivo"),
            keys::META,
            &UrlRecord {
                storefront_id: STF.into(),
                redirect_to: None,
            },
        )?,
        item(
            keys::account(OWNER),
            keys::MEMBERSHIP,
            &Membership {
                storefront_id: STF.into(),
                role: "owner".into(),
                permissions: vec![],
            },
        )?,
        item(
            keys::account(MATE),
            keys::MEMBERSHIP,
            &Membership {
                storefront_id: STF.into(),
                role: "member".into(),
                permissions: vec!["pedidos".into()],
            },
        )?,
        item(
            keys::storefront(STF),
            "MEMBER#tmb_1",
            &member("tmb_1", Some(MATE), "active"),
        )?,
        item(
            keys::storefront(STF),
            "MEMBER#tmb_2",
            &member("tmb_2", None, "invited"),
        )?,
    ];
    s.store.write(ops).await.map_err(|e| e.to_string())?;
    grants
        .put(
            MATE,
            &Grant {
                storefront_id: STF.into(),
                role: "member".into(),
                sections: vec!["pedidos".into()],
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok((s, grants))
}

fn owner(request: &str) -> PrivacySubject {
    PrivacySubject {
        request_id: request.into(),
        account_id: OWNER.into(),
        kind: Some("delete".into()),
        roles: vec!["buyer".into(), "owner".into()],
        storefront_ids: vec![STF.into()],
    }
}

async fn public_status(s: &Sellers) -> u16 {
    s.handle(Request::new("GET", "/v1/sellers/storefronts/barro-vivo"))
        .await
        .status
}

#[tokio::test]
async fn closure_blockers_tell_roles_and_effects() -> Result<(), String> {
    let (s, _) = sellers().await?;
    let owner = s.closure_blockers(OWNER).await.map_err(|p| p.code)?;
    assert_eq!(owner["roles"], json!(["buyer", "owner"]));
    assert_eq!(owner["storefront_ids"], json!([STF]));
    let codes: Vec<_> = owner["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| e["code"].clone())
        .collect();
    assert_eq!(
        codes,
        [
            json!("storefront-closes"),
            json!("team-loses-access"),
            json!("invites-cancelled")
        ]
    );
    // Quem é só da equipe: a vitrine não entra (R10).
    let mate = s.closure_blockers(MATE).await.map_err(|p| p.code)?;
    assert_eq!(mate["roles"], json!(["buyer", "member"]));
    assert_eq!(mate["storefront_ids"], json!([]));
    assert_eq!(mate["member_of"], json!([STF]));
    Ok(())
}

#[tokio::test]
async fn the_storefront_goes_off_air_comes_back_and_closes() -> Result<(), String> {
    let (s, grants) = sellers().await?;
    let c = PrivacyConsumer(s.clone());
    assert_eq!(public_status(&s).await, 200);
    c.on("identity.privacy.requested.v1", &owner("prv_1"))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(public_status(&s).await, 404, "fora do ar na janela");
    assert!(
        grants.get(MATE).await.map_err(|e| e.to_string())?.is_none(),
        "equipe suspensa"
    );

    c.on("identity.privacy.cancelled.v1", &owner("prv_1"))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(public_status(&s).await, 200, "reativada, volta");
    assert!(
        grants.get(MATE).await.map_err(|e| e.to_string())?.is_some(),
        "equipe de volta"
    );
    assert_eq!(
        s.storefront(STF).await.map_err(|p| p.code)?.0.status,
        "published"
    );

    c.on("identity.privacy.requested.v1", &owner("prv_2"))
        .await
        .map_err(|p| p.code)?;
    c.on("identity.privacy.execute.v1", &owner("prv_2"))
        .await
        .map_err(|p| p.code)?;
    let (closed, _) = s.storefront(STF).await.map_err(|p| p.code)?;
    assert_eq!(closed.status, CLOSED);
    assert_eq!(
        closed.brand_name, "Barro Vivo",
        "o nome fica pelo prazo fiscal"
    );
    assert!(
        closed.logo_url.is_none()
            && closed.slogan.is_none()
            && closed.business_address_ref.is_none()
    );
    assert_eq!(public_status(&s).await, 404);
    assert!(
        s.members(STF).await.map_err(|p| p.code)?.is_empty(),
        "equipe e convites removidos"
    );
    assert!(s.membership(MATE).await.map_err(|p| p.code)?.is_none());
    // O endereço da vitrine continua reservado.
    assert!(
        s.store
            .get(&keys::url("barro-vivo"), keys::META)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn a_member_only_leaves_the_team_and_the_storefront_stays() -> Result<(), String> {
    let (s, grants) = sellers().await?;
    let c = PrivacyConsumer(s.clone());
    let mate = PrivacySubject {
        request_id: "prv_3".into(),
        account_id: MATE.into(),
        kind: Some("delete".into()),
        roles: vec!["buyer".into(), "member".into()],
        storefront_ids: vec![],
    };
    c.on("identity.privacy.requested.v1", &mate)
        .await
        .map_err(|p| p.code)?;
    assert_eq!(
        public_status(&s).await,
        200,
        "a pessoa da equipe não tira a vitrine do ar"
    );
    c.on("identity.privacy.execute.v1", &mate)
        .await
        .map_err(|p| p.code)?;
    assert_eq!(public_status(&s).await, 200);
    assert!(s.membership(MATE).await.map_err(|p| p.code)?.is_none());
    assert!(grants.get(MATE).await.map_err(|e| e.to_string())?.is_none());
    assert_eq!(
        s.members(STF).await.map_err(|p| p.code)?.len(),
        1,
        "só o convite pendente de outra pessoa"
    );
    Ok(())
}
