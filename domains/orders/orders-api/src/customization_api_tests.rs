//! Testes das rotas de quem pediu (tarefa 21).

use std::sync::Arc;

use saci_commerce_kit::auth::user_context;
use saci_commerce_kit::http::{HttpService, Request, Response};
use serde_json::{Value, json};

use crate::api::Orders;
use crate::customization::tests::{
    BUYER, Catalog, Media, STF, create, orders_with, orders_with_media, request,
};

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

/// A vitrine: com a seção `pedidos`, a dona; sem ela, um membro da equipe sem acesso a pedidos.
pub(crate) async fn as_storefront(
    o: &Orders,
    storefront: &str,
    sections: &[&str],
    req: Request,
) -> Response {
    let role = if sections.contains(&"pedidos") {
        "owner"
    } else {
        "member"
    };
    o.handle(req.with_auth(user_context(
        "acc_01ARTESA",
        1_796_904_000,
        Some((storefront, role, sections)),
    )))
    .await
}

#[tokio::test]
async fn vitrine_ve_o_pedido_sem_dado_de_quem_pediu() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    two(&o).await?;
    let r = as_storefront(
        &o,
        STF,
        &["pedidos"],
        Request::new("GET", "/v1/orders/me/customization-requests/cus_01CONTA"),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = body(&r)?;
    assert_eq!(v["quantity"], 1);
    assert_eq!(v["estimated_days"], 7);
    assert_eq!(v["expires_at"], "2026-12-13T12:00:00Z");
    assert_eq!(v["options"][1]["value"], "M");
    let text = r.body.clone();
    for leaked in [
        BUYER,
        "account",
        "upl_",
        "claim",
        "first_name",
        "city",
        "Recife",
        "order_id",
    ] {
        assert!(!text.contains(leaked), "{leaked} em {text}");
    }
    Ok(())
}

#[tokio::test]
async fn outra_vitrine_ou_sem_a_secao_pedidos_nao_ve() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    two(&o).await?;
    for path in [
        "/v1/orders/me/customization-requests/cus_01CONTA",
        "/v1/orders/me/customization-requests/cus_01CONTA/image",
    ] {
        let r = as_storefront(&o, "stf_01OUTRA", &["pedidos"], Request::new("GET", path)).await;
        assert_eq!(r.status, 404, "{path}");
        let r = as_storefront(&o, STF, &["anuncios"], Request::new("GET", path)).await;
        assert_eq!(r.status, 403, "{path}");
    }
    let list = body(
        &as_storefront(
            &o,
            "stf_01OUTRA",
            &["pedidos"],
            Request::new("GET", "/v1/orders/me/customization-requests"),
        )
        .await,
    )?;
    assert_eq!(list["items"], json!([]));
    Ok(())
}

#[tokio::test]
async fn lista_a_responder_vence_antes_primeiro() -> Result<(), String> {
    let catalog = Arc::new(Catalog::default());
    let o = orders_with(catalog);
    let clock = Arc::new(saci_commerce_kit::clock::FixedClock::at(1_796_904_000));
    let mut o = o;
    o.clock = clock.clone();
    for n in 0..12 {
        let mut b = request(&format!("cus_{n:02}"));
        b.as_object_mut().ok_or("obj")?.remove("account_id");
        create(&o, b).await?;
        clock.advance(60);
    }
    let page = |cursor: Option<String>| {
        let path = match cursor {
            Some(c) => {
                format!("/v1/orders/me/customization-requests?status=awaiting_artisan&cursor={c}")
            }
            None => "/v1/orders/me/customization-requests?status=awaiting_artisan".into(),
        };
        Request::new("GET", &path)
    };
    let first = body(&as_storefront(&o, STF, &["pedidos"], page(None)).await)?;
    let ids: Vec<&str> = first["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert_eq!(ids.len(), 10);
    assert_eq!(ids[0], "cus_00", "o mais antigo vence antes");
    let cursor = first["next_cursor"]
        .as_str()
        .ok_or("sem cursor")?
        .to_owned();
    let second = body(&as_storefront(&o, STF, &["pedidos"], page(Some(cursor))).await)?;
    let rest: Vec<&str> = second["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert_eq!(rest, ["cus_10", "cus_11"]);
    assert!(second.get("next_cursor").is_none_or(Value::is_null));
    // Todos, sem filtro: os mais novos primeiro.
    let all = body(
        &as_storefront(
            &o,
            STF,
            &["pedidos"],
            Request::new("GET", "/v1/orders/me/customization-requests"),
        )
        .await,
    )?;
    assert_eq!(all["items"][0]["id"], "cus_11");
    let r = as_storefront(
        &o,
        STF,
        &["pedidos"],
        Request::new("GET", "/v1/orders/me/customization-requests?status=pago"),
    )
    .await;
    assert_eq!(r.status, 422);
    Ok(())
}

#[tokio::test]
async fn imagem_e_so_a_previa_assinada() -> Result<(), String> {
    let media = Arc::new(Media::default());
    let o = orders_with_media(Arc::new(Catalog::default()), media.clone());
    two(&o).await?;
    let r = as_storefront(
        &o,
        STF,
        &["pedidos"],
        Request::new(
            "GET",
            "/v1/orders/me/customization-requests/cus_01CONTA/image",
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = body(&r)?;
    assert!(
        v["url"]
            .as_str()
            .is_some_and(|u| u.ends_with("preview.png?sig=teste"))
    );
    assert_eq!(v["expires_at"], "2026-12-10T12:05:00Z");
    assert!(
        !r.body.contains("upl_") || v["url"].as_str().is_some_and(|u| u.contains("upl_")),
        "upload_id só dentro do endereço"
    );
    let calls = media.0.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(
        calls,
        [(
            "customization_image_url".to_owned(),
            json!({ "upload_id": "upl_01JEX1", "variant": "preview" })
        )]
    );
    // Pedido sem imagem: 404.
    let mut no_image = request("cus_01SEMIMAGEM");
    no_image.as_object_mut().ok_or("obj")?.remove("upload_id");
    create(&o, no_image).await?;
    let r = as_storefront(
        &o,
        STF,
        &["pedidos"],
        Request::new(
            "GET",
            "/v1/orders/me/customization-requests/cus_01SEMIMAGEM/image",
        ),
    )
    .await;
    assert_eq!(r.status, 404);
    Ok(())
}
