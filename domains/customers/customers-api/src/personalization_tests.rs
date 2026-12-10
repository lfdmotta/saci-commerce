//! Personalização e favoritos para a Caipora (história 07).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
use saci_commerce_kit::store::{Item, MemoryStore, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use crate::Customers;

const ACC: &str = "acc_01MARINA";

/// O cofre: sem endereço e sem contato.
#[derive(Debug)]
struct Vault;

impl InternalHandler for Vault {
    fn call<'a>(&'a self, _op: &'a str, _body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move { reply(&json!({})) })
    }
}

fn customers() -> Customers {
    let local = Arc::new(LocalInternal::new());
    local.register("identity", Arc::new(Vault));
    Customers {
        store: Arc::new(MemoryStore::new()),
        internal: local,
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        cursors: CursorSigner::new(b"teste"),
        hash_key: b"teste".to_vec(),
    }
}

#[tokio::test]
async fn personalizacao_ligada_por_padrao_e_desligavel() -> Result<(), String> {
    let c = customers();
    let on = c
        .call("personalization", json!({ "account_id": ACC }))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(on, json!({ "enabled": true }));
    // Perfil antigo, gravado antes do campo existir: continua ligado.
    c.store
        .write(vec![WriteOp::put(
            Item::new(
                format!("ACC#{ACC}"),
                "PROFILE",
                &json!({ "created_at": "2026-01-01T00:00:00Z" }),
            )
            .map_err(|e| e.to_string())?,
        )])
        .await
        .map_err(|e| e.to_string())?;
    assert!(c.personalization(ACC).await.map_err(|p| p.code)?);
    let mut record = c.record(ACC).await.map_err(|p| p.code)?;
    record.personalization = false;
    c.store
        .write(vec![WriteOp::put(
            Item::new(format!("ACC#{ACC}"), "PROFILE", &record).map_err(|e| e.to_string())?,
        )])
        .await
        .map_err(|e| e.to_string())?;
    assert!(!c.personalization(ACC).await.map_err(|p| p.code)?);
    assert_eq!(
        c.profile(ACC).await.map_err(|p| p.code)?["personalization"],
        false
    );
    Ok(())
}

#[tokio::test]
async fn favoritos_so_ids_mais_recentes_primeiro() -> Result<(), String> {
    let c = customers();
    let mut ops = Vec::new();
    for (id, at) in [
        ("lst_a", "2026-10-01T00:00:00Z"),
        ("lst_b", "2026-12-01T00:00:00Z"),
        ("lst_c", "2026-11-01T00:00:00Z"),
    ] {
        ops.push(WriteOp::put(
            Item::new(
                format!("ACC#{ACC}"),
                format!("FAV#{id}"),
                &json!({ "at": at }),
            )
            .map_err(|e| e.to_string())?,
        ));
    }
    c.store.write(ops).await.map_err(|e| e.to_string())?;
    let out = c
        .call("favorite_ids", json!({ "account_id": ACC }))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(out, json!({ "listing_ids": ["lst_b", "lst_c", "lst_a"] }));
    let err = c
        .call("favorite_ids", json!({ "account_id": ACC, "cpf": "1" }))
        .await
        .err()
        .ok_or("aceitou campo fora do contrato")?;
    assert_eq!(err.code, "validation-failed");
    Ok(())
}

#[tokio::test]
async fn patch_me_grava_e_get_devolve() -> Result<(), String> {
    use saci_commerce_kit::auth::user_context;
    use saci_commerce_kit::http::{HttpService, Request};

    let c = customers();
    let mut patch =
        Request::new("PATCH", "/v1/customers/me").with_json(&json!({ "personalization": false }));
    patch.auth = Some(user_context(ACC, 1_800_000_000, None));
    let res = c.handle(patch).await;
    assert_eq!(res.status, 200, "{}", res.body);
    let mut get = Request::new("GET", "/v1/customers/me");
    get.auth = Some(user_context(ACC, 1_800_000_000, None));
    let res = c.handle(get).await;
    let body: Value = serde_json::from_str(&res.body).map_err(|e| e.to_string())?;
    assert_eq!(body["personalization"], false);
    assert!(!c.personalization(ACC).await.map_err(|p| p.code)?);
    Ok(())
}
