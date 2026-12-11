//! Testes das rotas de quem pediu (tarefa 21).

use std::sync::Arc;

use saci_commerce_kit::auth::user_context;
use saci_commerce_kit::http::{HttpService, Request, Response};
use serde_json::{Value, json};

use crate::api::Orders;
use crate::customization::tests::{BUYER, Catalog, create, orders_with, request};

const OTHER: &str = "acc_01OUTRA";

pub(crate) fn body(r: &Response) -> Result<Value, String> {
    serde_json::from_str(&r.body).map_err(|e| format!("{} {e}", r.body))
}

pub(crate) async fn as_user(o: &Orders, account: &str, req: Request) -> Response {
    o.handle(req.with_auth(user_context(account, 1_796_904_000, None)))
        .await
}

/// Um pedido com conta e outro sem conta; devolve os comprovantes.
async fn two(o: &Orders) -> Result<(String, String), String> {
    let with = create(o, request("cus_01CONTA")).await?;
    let mut guest = request("cus_01SEMCONTA");
    guest.as_object_mut().ok_or("obj")?.remove("account_id");
    let without = create(o, guest).await?;
    let token = |v: &Value| {
        v["claim_token"]
            .as_str()
            .map(str::to_owned)
            .ok_or("sem comprovante")
    };
    Ok((token(&with)?, token(&without)?))
}

#[tokio::test]
async fn com_a_conta_ou_com_o_comprovante_ve_o_pedido() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let (_, guest_token) = two(&o).await?;

    let r = as_user(
        &o,
        BUYER,
        Request::new("GET", "/v1/orders/customizations/cus_01CONTA"),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.header_value("cache-control"), Some("no-store"));
    let v = body(&r)?;
    assert_eq!(v["status"], "awaiting_artisan");
    assert_eq!(v["listing"]["title"], "Pano de prato pintado à mão");
    assert_eq!(v["listing_price"]["amount"], 0);
    assert_eq!(v["estimated_days"], 7);
    assert_eq!(v["expires_at"], "2026-12-13T12:00:00Z");
    assert_eq!(
        v["options"][0],
        json!({ "name": "Cor do pano", "value": "Verde", "changed": true })
    );
    assert_eq!(v["image"], json!({ "format": "png" }));
    for hidden in [
        "account_id",
        "upload_id",
        "claim_digest",
        "claim_token",
        "storefront_id",
    ] {
        assert!(v.get(hidden).is_none(), "{hidden}");
    }

    // Sem conta: só com o comprovante no cabeçalho.
    let r = o
        .handle(
            Request::new("GET", "/v1/orders/customizations/cus_01SEMCONTA")
                .with_header("X-Customization-Claim", &guest_token),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(body(&r)?["id"], "cus_01SEMCONTA");
    Ok(())
}

#[tokio::test]
async fn comprovante_errado_ou_outra_conta_da_404() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let (account_token, _) = two(&o).await?;
    let cases = [
        // Comprovante de outro pedido.
        Request::new("GET", "/v1/orders/customizations/cus_01SEMCONTA")
            .with_header("X-Customization-Claim", &account_token),
        Request::new("GET", "/v1/orders/customizations/cus_01SEMCONTA").with_header(
            "X-Customization-Claim",
            "cl_00000000000000000000000000000000",
        ),
        Request::new("GET", "/v1/orders/customizations/cus_01SEMCONTA"),
        // Comprovante no endereço não vale.
        Request::new(
            "GET",
            &format!("/v1/orders/customizations/cus_01CONTA?claim_token={account_token}"),
        ),
        // Pedido que não existe: o mesmo 404.
        Request::new("GET", "/v1/orders/customizations/cus_01NADA")
            .with_header("X-Customization-Claim", &account_token),
    ];
    for req in cases {
        let r = o.handle(req).await;
        assert_eq!(r.status, 404, "{}", r.body);
    }
    let r = as_user(
        &o,
        OTHER,
        Request::new("GET", "/v1/orders/customizations/cus_01CONTA"),
    )
    .await;
    assert_eq!(r.status, 404);
    Ok(())
}

#[tokio::test]
async fn lista_da_conta_mais_novos_primeiro() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    two(&o).await?;
    let r = as_user(
        &o,
        BUYER,
        Request::new("GET", "/v1/orders/me/customizations"),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = body(&r)?;
    let ids: Vec<&str> = v["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert_eq!(ids, ["cus_01CONTA"], "o pedido sem conta não aparece");
    assert_eq!(v["items"][0]["expires_at"], "2026-12-13T12:00:00Z");
    let r = o
        .handle(Request::new("GET", "/v1/orders/me/customizations"))
        .await;
    assert_eq!(r.status, 401);
    Ok(())
}

#[tokio::test]
async fn claim_passa_o_pedido_a_conta() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let (account_token, guest_token) = two(&o).await?;
    let claim = |token: &str, key: &str| {
        Request::new("POST", "/v1/orders/customizations/cus_01SEMCONTA/claim")
            .with_header("X-Customization-Claim", token)
            .with_header("Idempotency-Key", key)
    };
    // Comprovante errado: 404.
    let r = as_user(&o, OTHER, claim(&account_token, &key(1))).await;
    assert_eq!(r.status, 404, "{}", r.body);
    let r = as_user(&o, OTHER, claim(&guest_token, &key(2))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // Agora aparece na lista e abre sem o comprovante.
    let list = body(
        &as_user(
            &o,
            OTHER,
            Request::new("GET", "/v1/orders/me/customizations"),
        )
        .await,
    )?;
    assert_eq!(list["items"][0]["id"], "cus_01SEMCONTA");
    let r = as_user(
        &o,
        OTHER,
        Request::new("GET", "/v1/orders/customizations/cus_01SEMCONTA"),
    )
    .await;
    assert_eq!(r.status, 200);
    // Outra conta, mesmo com o comprovante, não leva.
    let r = as_user(&o, BUYER, claim(&guest_token, &key(3))).await;
    assert_eq!(r.status, 404, "{}", r.body);
    // A dona repetir é o mesmo pedido.
    let r = as_user(&o, OTHER, claim(&guest_token, &key(4))).await;
    assert_eq!(r.status, 200);
    // Sem conta, 401.
    let r = o.handle(claim(&guest_token, &key(5))).await;
    assert_eq!(r.status, 401);
    Ok(())
}

#[tokio::test]
async fn claim_respeita_o_limite_da_conta() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let (_, guest_token) = two(&o).await?;
    for n in 0..4 {
        create(&o, request(&format!("cus_0{n}"))).await?;
    }
    let r = as_user(
        &o,
        BUYER,
        Request::new("POST", "/v1/orders/customizations/cus_01SEMCONTA/claim")
            .with_header("X-Customization-Claim", &guest_token)
            .with_header("Idempotency-Key", &key(1)),
    )
    .await;
    assert_eq!(r.status, 429, "{}", r.body);
    Ok(())
}

/// Uma `Idempotency-Key` válida.
fn key(n: u8) -> String {
    format!("00000000-0000-4000-8000-0000000000{n:02}")
}
