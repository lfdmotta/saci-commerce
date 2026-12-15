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
    assert_eq!(
        v["image"],
        json!({ "format": "png", "width": 1800, "height": 1800 })
    );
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
    no_image.as_object_mut().ok_or("obj")?.remove("image");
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

async fn answer(o: &Orders, id: &str, n: u8, decision: &Value) -> Response {
    as_storefront(
        o,
        STF,
        &["pedidos"],
        Request::new(
            "POST",
            &format!("/v1/orders/me/customization-requests/{id}/response"),
        )
        .with_header("Idempotency-Key", &key(n))
        .with_json(decision),
    )
    .await
}

async fn stored(o: &Orders, id: &str) -> Result<crate::customization::CustomizationRecord, String> {
    Ok(o.customization(id)
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?
        .0)
}

#[tokio::test]
async fn as_tres_respostas_levam_a_situacao_certa() -> Result<(), String> {
    let catalog = Arc::new(Catalog::default());
    *catalog.price.lock().map_err(|e| e.to_string())? = 4800;
    let media = Arc::new(Media::default());
    let sink = Arc::new(crate::customization::tests::Sink::default());
    let store = Arc::new(saci_commerce_kit::store::MemoryStore::new());
    store.set_sink(sink.clone());
    let mut o = orders_with_media(catalog.clone(), media.clone());
    o.store = store;
    for id in ["cus_01A", "cus_01B", "cus_01C", "cus_01D"] {
        create(&o, request(id)).await?;
    }
    // O preço do anúncio muda depois do pedido: o combinado não muda.
    *catalog.price.lock().map_err(|e| e.to_string())? = 9900;

    let r = answer(&o, "cus_01A", 1, &json!({ "decision": "approve" })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let approved = stored(&o, "cus_01A").await?;
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.agreed_price.map(|p| p.amount), Some(4800));
    assert_eq!(approved.agreed_days, Some(7));
    assert_eq!(
        approved.expires_at, "2026-12-15T12:00:00Z",
        "120 h a partir da resposta"
    );

    let r = answer(
        &o,
        "cus_01B",
        2,
        &json!({ "decision": "propose_change",
        "unit_price": { "amount": 6200, "currency": "BRL" }, "price_reason": "labor",
        "production_days": 12, "days_reason": "drying_or_finishing" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let proposed = stored(&o, "cus_01B").await?;
    assert_eq!(proposed.status, "change_proposed");
    assert_eq!(proposed.proposed_price.map(|p| p.amount), Some(6200));
    assert_eq!(proposed.proposed_days, Some(12));
    assert_eq!(proposed.agreed_price, None);

    // Só o prazo: o evento leva o nome da vitrine e o prazo para responder.
    let r = answer(
        &o,
        "cus_01C",
        3,
        &json!({ "decision": "propose_change",
        "production_days": 15, "days_reason": "busy_schedule" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);

    let r = answer(
        &o,
        "cus_01D",
        4,
        &json!({ "decision": "decline", "decline_reason": "no_schedule" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let declined = stored(&o, "cus_01D").await?;
    assert_eq!(
        (declined.status.as_str(), declined.closed_reason.as_deref()),
        ("closed", Some("declined"))
    );
    let calls = media.0.lock().map_err(|e| e.to_string())?.clone();
    assert!(calls.contains(&(
        "discard_customization_image".to_owned(),
        json!({ "upload_id": "upl_01JEX1", "reason": "rejected" })
    )));

    let events = sink.0.lock().map_err(|e| e.to_string())?.clone();
    let answered: Vec<&Value> = events
        .iter()
        .filter(|(t, _)| t == "orders.customization.answered.v1")
        .map(|(_, d)| d)
        .collect();
    assert_eq!(answered.len(), 4);
    assert_eq!(answered[0]["decision"], "approved");
    assert_eq!(answered[1]["changed"], "price_and_days");
    assert_eq!(answered[2]["changed"], "days");
    assert_eq!(answered[2]["storefront_name"], "Ateliê Barro Vivo");
    assert_eq!(answered[2]["proposed_days"], 15);
    assert_eq!(answered[2]["estimated_days"], 7);
    assert_eq!(answered[2]["respond_by"], "2026-12-15T12:00:00Z");
    assert_eq!(answered[2]["account_id"], BUYER);
    assert_eq!(answered[3]["decision"], "declined");
    Ok(())
}

#[tokio::test]
async fn preco_zero_negativo_ou_motivo_fora_da_lista_da_422() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    create(&o, request("cus_01A")).await?;
    let cases = [
        json!({ "decision": "propose_change", "unit_price": { "amount": 0, "currency": "BRL" }, "price_reason": "labor" }),
        json!({ "decision": "propose_change", "unit_price": { "amount": -100, "currency": "BRL" }, "price_reason": "labor" }),
        json!({ "decision": "propose_change", "unit_price": { "amount": 10_000_001, "currency": "BRL" }, "price_reason": "labor" }),
        json!({ "decision": "propose_change", "unit_price": { "amount": 6200, "currency": "BRL" }, "price_reason": "porque sim" }),
        json!({ "decision": "propose_change", "production_days": 181, "days_reason": "quantity" }),
        json!({ "decision": "propose_change", "production_days": 12, "days_reason": "me liga" }),
        json!({ "decision": "propose_change" }),
        json!({ "decision": "approve", "unit_price": { "amount": 1, "currency": "BRL" } }),
        json!({ "decision": "decline", "decline_reason": "me chama no zap" }),
        json!({ "decision": "decline" }),
        json!({ "decision": "approve", "message": "oi" }),
        json!({ "decision": "talvez" }),
    ];
    for (n, case) in cases.iter().enumerate() {
        let r = answer(
            &o,
            "cus_01A",
            u8::try_from(n).map_err(|e| e.to_string())?,
            case,
        )
        .await;
        assert_eq!(r.status, 422, "{case} {}", r.body);
    }
    assert_eq!(stored(&o, "cus_01A").await?.status, "awaiting_artisan");
    Ok(())
}

#[tokio::test]
async fn proposta_sem_motivo_e_aceita() -> Result<(), String> {
    // S-29 e S-31: o motivo é opcional; a tela diz "se quiser contar".
    let o = orders_with(Arc::new(Catalog::default()));
    create(&o, request("cus_01A")).await?;
    let r = answer(
        &o,
        "cus_01A",
        0,
        &json!({ "decision": "propose_change", "unit_price": { "amount": 6200, "currency": "BRL" }, "production_days": 12 }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let record = stored(&o, "cus_01A").await?;
    assert_eq!(record.status, "change_proposed");
    assert_eq!(record.price_reason, None);
    assert_eq!(record.days_reason, None);
    Ok(())
}

#[tokio::test]
async fn duas_respostas_ao_mesmo_tempo_dao_uma_409() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    create(&o, request("cus_01A")).await?;
    let (rec, version) = o
        .customization("cus_01A")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?;
    let first = o
        .answer_customization(
            rec.clone(),
            version,
            crate::customization::ArtisanResponse::Approve {},
        )
        .await;
    let second = o
        .answer_customization(
            rec,
            version,
            crate::customization::ArtisanResponse::Decline {
                decline_reason: "other".into(),
            },
        )
        .await;
    assert!(first.is_ok());
    assert_eq!(
        second.err().map(|p| p.code).as_deref(),
        Some("customization-already-answered")
    );
    // Pela rota, a segunda resposta também dá 409.
    let r = answer(&o, "cus_01A", 9, &json!({ "decision": "approve" })).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(body(&r)?["code"], "customization-already-answered");
    Ok(())
}

#[tokio::test]
async fn resposta_depois_das_72_horas_e_recusada() -> Result<(), String> {
    let clock = Arc::new(saci_commerce_kit::clock::FixedClock::at(1_796_904_000));
    let mut o = orders_with(Arc::new(Catalog::default()));
    o.clock = clock.clone();
    create(&o, request("cus_01A")).await?;
    clock.advance(72 * 3600);
    let r = answer(&o, "cus_01A", 1, &json!({ "decision": "approve" })).await;
    assert_eq!(r.status, 409);
    assert_eq!(body(&r)?["code"], "customization-unavailable");
    Ok(())
}

#[tokio::test]
async fn retirar_so_antes_do_cliente_responder() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    create(&o, request("cus_01A")).await?;
    create(&o, request("cus_01B")).await?;
    let withdraw = |id: &str, n: u8| {
        Request::new(
            "POST",
            &format!("/v1/orders/me/customization-requests/{id}/withdraw"),
        )
        .with_header("Idempotency-Key", &key(n))
    };
    // Sem proposta ainda: não há o que retirar.
    let r = as_storefront(&o, STF, &["pedidos"], withdraw("cus_01A", 1)).await;
    assert_eq!(r.status, 409);
    answer(
        &o,
        "cus_01A",
        2,
        &json!({ "decision": "propose_change", "production_days": 12, "days_reason": "quantity" }),
    )
    .await;
    let r = as_storefront(&o, STF, &["pedidos"], withdraw("cus_01A", 3)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let a = stored(&o, "cus_01A").await?;
    assert_eq!(
        (a.status.as_str(), a.closed_reason.as_deref()),
        ("closed", Some("withdrawn"))
    );
    // Depois do aceite, não retira.
    answer(&o, "cus_01B", 4, &json!({ "decision": "approve" })).await;
    let r = as_storefront(&o, STF, &["pedidos"], withdraw("cus_01B", 5)).await;
    assert_eq!(r.status, 409);
    assert_eq!(body(&r)?["code"], "customization-already-answered");
    Ok(())
}

async fn accept(o: &Orders, id: &str, n: u8, price: i64, days: u32) -> Response {
    as_user(
        o,
        BUYER,
        Request::new("POST", &format!("/v1/orders/customizations/{id}/acceptance"))
            .with_header("Idempotency-Key", &key(n))
            .with_json(&json!({ "unit_price": { "amount": price, "currency": "BRL" }, "production_days": days })),
    )
    .await
}

#[tokio::test]
async fn aceitar_fixa_preco_e_prazo_e_valor_diferente_da_409() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    create(&o, request("cus_01A")).await?;
    answer(
        &o,
        "cus_01A",
        1,
        &json!({ "decision": "propose_change",
        "unit_price": { "amount": 6200, "currency": "BRL" }, "price_reason": "labor",
        "production_days": 12, "days_reason": "quantity" }),
    )
    .await;
    // A tela velha mostrava outro preço.
    let r = accept(&o, "cus_01A", 2, 4800, 12).await;
    assert_eq!(r.status, 409, "{}", r.body);
    let v = body(&r)?;
    assert_eq!(v["code"], "customization-changed");
    assert_eq!(v["customization"]["proposed_price"]["amount"], 6200);
    assert_eq!(stored(&o, "cus_01A").await?.status, "change_proposed");

    let r = accept(&o, "cus_01A", 3, 6200, 12).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rec = stored(&o, "cus_01A").await?;
    assert_eq!(rec.status, "approved");
    assert_eq!(rec.agreed_price.map(|p| p.amount), Some(6200));
    assert_eq!(rec.agreed_days, Some(12));
    assert_eq!(
        rec.expires_at, "2026-12-15T12:00:00Z",
        "o aceite não reinicia as 120 h"
    );
    // Aceitar de novo com outra chave: já respondido.
    let r = accept(&o, "cus_01A", 4, 6200, 12).await;
    assert_eq!(body(&r)?["code"], "customization-already-answered");
    Ok(())
}

#[tokio::test]
async fn so_o_prazo_mudou_e_sem_aceite_nao_chega_a_approved() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    create(&o, request("cus_01A")).await?;
    answer(&o, "cus_01A", 1, &json!({ "decision": "propose_change", "production_days": 12, "days_reason": "busy_schedule" })).await;
    let rec = stored(&o, "cus_01A").await?;
    assert_eq!(rec.status, "change_proposed");
    assert_eq!(rec.agreed_days, None);
    // O preço visto é o do anúncio, e o prazo é o novo.
    let r = accept(&o, "cus_01A", 2, 0, 7).await;
    assert_eq!(r.status, 422, "preço zero");
    let r = accept(&o, "cus_01A", 3, rec.listing_price.amount.max(1), 7).await;
    assert_eq!(r.status, 409, "o prazo visto é o velho");
    Ok(())
}

#[tokio::test]
async fn recusar_ou_desistir_encerra_e_apaga_a_imagem() -> Result<(), String> {
    let media = Arc::new(Media::default());
    let o = orders_with_media(Arc::new(Catalog::default()), media.clone());
    let (_, guest_token) = two(&o).await?;
    answer(
        &o,
        "cus_01CONTA",
        1,
        &json!({ "decision": "propose_change", "production_days": 12, "days_reason": "quantity" }),
    )
    .await;
    let cancel = |id: &str, n: u8| {
        Request::new("POST", &format!("/v1/orders/customizations/{id}/cancel"))
            .with_header("Idempotency-Key", &key(n))
    };
    let r = as_user(&o, BUYER, cancel("cus_01CONTA", 2)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rec = stored(&o, "cus_01CONTA").await?;
    assert_eq!(
        (rec.status.as_str(), rec.closed_reason.as_deref()),
        ("closed", Some("customer_declined_proposal"))
    );
    // Sem conta, pelo comprovante: desiste enquanto espera o artesão.
    let r = o
        .handle(cancel("cus_01SEMCONTA", 3).with_header("X-Customization-Claim", &guest_token))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rec = stored(&o, "cus_01SEMCONTA").await?;
    assert_eq!(rec.closed_reason.as_deref(), Some("customer_cancelled"));
    // Repetir num encerrado devolve o mesmo.
    let r = as_user(&o, BUYER, cancel("cus_01CONTA", 4)).await;
    assert_eq!(r.status, 200);
    // Comprovante errado: 404.
    let r = o
        .handle(cancel("cus_01CONTA", 5).with_header("X-Customization-Claim", &guest_token))
        .await;
    assert_eq!(r.status, 404);
    let discards = media
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|(op, _)| op == "discard_customization_image")
        .count();
    assert_eq!(discards, 2);
    // A vitrine não responde mais a um encerrado.
    let r = answer(&o, "cus_01SEMCONTA", 6, &json!({ "decision": "approve" })).await;
    assert_eq!(r.status, 409);
    Ok(())
}

#[tokio::test]
async fn varredura_encerra_vencidos_sem_cobrar_e_apaga_a_imagem() -> Result<(), String> {
    let clock = Arc::new(saci_commerce_kit::clock::FixedClock::at(1_796_904_000));
    let media = Arc::new(Media::default());
    let sink = Arc::new(crate::customization::tests::Sink::default());
    let store = Arc::new(saci_commerce_kit::store::MemoryStore::new());
    store.set_sink(sink.clone());
    let mut o = orders_with_media(Arc::new(Catalog::default()), media.clone());
    o.clock = clock.clone();
    o.store = store;
    for id in [
        "cus_01ARTESAO",
        "cus_01CLIENTE",
        "cus_01APROVADO",
        "cus_01EMDIA",
    ] {
        create(&o, request(id)).await?;
    }
    answer(
        &o,
        "cus_01CLIENTE",
        1,
        &json!({ "decision": "propose_change", "production_days": 12, "days_reason": "quantity" }),
    )
    .await;
    answer(&o, "cus_01APROVADO", 2, &json!({ "decision": "approve" })).await;
    assert_eq!(
        o.sweep_customizations().await.map_err(|p| p.code)?,
        0,
        "nada venceu"
    );

    // 72 h: o artesão que não respondeu perde o pedido; o em dia também (72 h).
    clock.advance(72 * 3600);
    // Antes da varredura, a rota já recusa.
    let r = answer(&o, "cus_01ARTESAO", 3, &json!({ "decision": "approve" })).await;
    assert_eq!(body(&r)?["code"], "customization-unavailable");
    assert_eq!(o.sweep_customizations().await.map_err(|p| p.code)?, 2);
    assert_eq!(
        stored(&o, "cus_01ARTESAO").await?.closed_reason.as_deref(),
        Some("artisan_timeout")
    );

    // 120 h depois da resposta: quem pediu não aceitou nem comprou.
    clock.advance(48 * 3600);
    let r = accept(&o, "cus_01CLIENTE", 4, 0, 12).await;
    assert_eq!(r.status, 422);
    let rec = stored(&o, "cus_01CLIENTE").await?;
    let r = accept(&o, "cus_01CLIENTE", 5, rec.listing_price.amount.max(1), 12).await;
    assert_eq!(
        body(&r)?["code"],
        "customization-unavailable",
        "vencido antes da varredura"
    );
    assert_eq!(o.sweep_customizations().await.map_err(|p| p.code)?, 2);
    for id in ["cus_01CLIENTE", "cus_01APROVADO"] {
        let rec = stored(&o, id).await?;
        assert_eq!(
            (
                rec.status.as_str(),
                rec.closed_reason.as_deref(),
                rec.order_id.as_deref()
            ),
            ("closed", Some("customer_timeout"), None)
        );
    }
    assert_eq!(
        o.sweep_customizations().await.map_err(|p| p.code)?,
        0,
        "nada mais aberto"
    );

    let discards = media
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|(op, _)| op == "discard_customization_image")
        .count();
    assert_eq!(discards, 4);
    let events = sink.0.lock().map_err(|e| e.to_string())?.clone();
    let closed: Vec<(String, String)> = events
        .iter()
        .filter(|(t, _)| t == "orders.customization.closed.v1")
        .map(|(_, d)| {
            (
                d["reason"].as_str().unwrap_or_default().to_owned(),
                d["notify"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        closed
            .iter()
            .filter(|(r, n)| r == "artisan_timeout" && n == "customer")
            .count(),
        2
    );
    assert_eq!(
        closed
            .iter()
            .filter(|(r, n)| r == "customer_timeout" && n == "storefront")
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn excluir_a_conta_ou_fechar_a_vitrine_encerra_os_nao_comprados() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    two(&o).await?;
    let n = o
        .close_customizations_of(
            &crate::model::keys::account(BUYER),
            "account_closed",
            "storefront",
        )
        .await
        .map_err(|p| p.code)?;
    assert_eq!(n, 1);
    assert_eq!(
        stored(&o, "cus_01CONTA").await?.closed_reason.as_deref(),
        Some("account_closed")
    );
    assert_eq!(
        stored(&o, "cus_01SEMCONTA").await?.status,
        "awaiting_artisan"
    );
    let n = o
        .close_customizations_of(
            &crate::model::keys::storefront(STF),
            "storefront_closed",
            "customer",
        )
        .await
        .map_err(|p| p.code)?;
    assert_eq!(n, 1, "o já encerrado não conta de novo");
    assert_eq!(
        stored(&o, "cus_01SEMCONTA").await?.closed_reason.as_deref(),
        Some("storefront_closed")
    );
    Ok(())
}
