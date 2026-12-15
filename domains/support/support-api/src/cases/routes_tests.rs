//! As rotas do dono, comprovantes e histórico (tarefas 21 e 22).

use saci_commerce_kit::http::Request;
use saci_commerce_kit::store::{Item, StoreError, WriteOp};
use serde_json::json;

use super::super::record::{Status, case_pk};
use super::super::testing::*;

type Test = Result<(), String>;

/// Abre sem conta e devolve protocolo e código.
async fn guest(f: &Fixture) -> Result<(String, String), String> {
    let out = f
        .internal(
            "open_case",
            json!({
                "case_id": CASE, "conversation_id": CONVERSATION, "owner": { "guest_order_id": ORDER },
                "kind": "withdrawal", "config_version": "c1", "context_version": "d1",
            }),
        )
        .await?;
    let text = |v: &serde_json::Value| v.as_str().map(str::to_owned).ok_or("sem texto");
    Ok((text(&out["case"]["protocol"])?, text(&out["claim_code"])?))
}

fn lookup(protocol: &str, claim: &str, ip: &str) -> Request {
    let mut req = Request::new("POST", "/v1/support/cases/lookup")
        .with_header("x-case-claim", claim)
        .with_json(&json!({ "protocol": protocol }));
    req.source_ip = Some(ip.into());
    req
}

#[tokio::test]
async fn dono_ve_a_ficha_e_outra_conta_nao() -> Test {
    let f = fixture()?;
    f.complain().await?;
    let path = format!("/v1/support/cases/{CASE}");
    let r = f.get(&path).await;
    assert_eq!(r.header_value("cache-control"), Some("no-store"));
    let out = json_of(&r)?;
    assert_eq!(out["storefront_name"], "Ateliê Barro Vivo");
    assert_eq!(out["timeline"][0]["from"], json!(null));
    assert_eq!(out["timeline"].as_array().map(Vec::len), Some(3));
    for private in [
        "account_id",
        "claim_hash",
        "internal_due_at",
        "summary",
        "guest_order_id",
    ] {
        assert!(out.get(private).is_none(), "{private} na ficha");
    }
    assert!(!r.body.contains(BUYER));
    let other = saci_commerce_kit::auth::user_context("acc_OUTRA", 0, None);
    let denied = f.http(Request::new("GET", &path).with_auth(other)).await;
    let missing = f.get("/v1/support/cases/cas_NAOEXISTE").await;
    assert_eq!((denied.status, missing.status), (404, 404));
    assert_eq!(json_of(&denied)?["code"], json_of(&missing)?["code"]);
    assert_eq!(f.http(Request::new("GET", &path)).await.status, 404);
    for sub in ["receipts/1", "history"] {
        let req = Request::new("GET", &format!("{path}/{sub}"))
            .with_auth(saci_commerce_kit::auth::user_context("acc_OUTRA", 0, None));
        assert_eq!(f.http(req).await.body, denied.body, "{sub}");
    }
    Ok(())
}

#[tokio::test]
async fn protocolo_e_codigo_acham_e_os_erros_sao_iguais() -> Test {
    let f = fixture()?;
    let (protocol, claim) = guest(&f).await?;
    let r = f.http(lookup(&protocol, &claim, "10.0.0.1")).await;
    assert_eq!(json_of(&r)?["id"], CASE);
    let spaced = format!("{} {}", &protocol[..13], &protocol[13..]);
    assert_eq!(
        f.http(lookup(&spaced, &claim, "10.0.0.1")).await.status,
        200
    );
    let by_id = Request::new("GET", &format!("/v1/support/cases/{CASE}"))
        .with_header("x-case-claim", &claim.to_lowercase());
    assert_eq!(f.http(by_id).await.status, 200);
    let wrong_code = f
        .http(lookup(&protocol, "AAAA-AAAA-AAAA", "10.0.0.2"))
        .await;
    let wrong_number = f
        .http(lookup("20261215-00000000", &claim, "10.0.0.2"))
        .await;
    assert_eq!(wrong_code.status, 404);
    assert_eq!(wrong_code, wrong_number);
    // Sem o código, nem com o protocolo certo.
    let mut none = lookup(&protocol, "x", "10.0.0.3");
    none.headers.remove("x-case-claim");
    assert_eq!(f.http(none).await.status, 422);
    Ok(())
}

#[tokio::test]
async fn dez_erros_por_ip_bloqueiam_e_acertos_nao_contam() -> Test {
    let f = fixture()?;
    let (protocol, claim) = guest(&f).await?;
    let ip = "10.0.0.9";
    for _ in 0..15 {
        assert_eq!(f.http(lookup(&protocol, &claim, ip)).await.status, 200);
    }
    for _ in 0..10 {
        let r = f.http(lookup(&protocol, "AAAA-AAAA-AAAA", ip)).await;
        assert_eq!(r.status, 404);
    }
    let r = f.http(lookup(&protocol, &claim, ip)).await;
    assert_eq!(r.status, 429, "nem o certo passa");
    // O mesmo limite vale para tentar pelo id.
    let mut by_id = Request::new("GET", &format!("/v1/support/cases/{CASE}"))
        .with_header("x-case-claim", "AAAA-AAAA-AAAA");
    by_id.source_ip = Some(ip.into());
    assert_eq!(f.http(by_id).await.status, 429);
    assert_eq!(
        f.http(lookup(&protocol, &claim, "10.0.0.8")).await.status,
        200
    );
    f.clock.advance(3_600);
    assert_eq!(f.http(lookup(&protocol, &claim, ip)).await.status, 200);
    Ok(())
}

#[tokio::test]
async fn lista_da_conta_filtra_e_pagina() -> Test {
    let f = fixture()?;
    for i in 0..25 {
        let body = json!({
            "case_id": format!("cas_L{i:02}"), "conversation_id": CONVERSATION,
            "owner": { "account_id": BUYER }, "kind": "complaint", "order_id": ORDER,
            "config_version": "c1", "context_version": "d1",
        });
        f.internal("open_case", body).await?;
        f.clock.advance(1);
    }
    let first = json_of(&f.get("/v1/support/me/cases").await)?;
    let items = first["items"].as_array().ok_or("sem itens")?;
    assert_eq!(items.len(), 20);
    assert_eq!(items[0]["id"], "cas_L24", "os mais novos primeiro");
    assert_eq!(items[0]["title"], "Tigela de barro esmaltada");
    assert!(items[0].get("wake_at").is_none() && items[0].get("storefront_id").is_none());
    let cursor = first["next_cursor"].as_str().ok_or("sem cursor")?;
    let second = json_of(
        &f.get(&format!("/v1/support/me/cases?cursor={cursor}"))
            .await,
    )?;
    assert_eq!(second["items"].as_array().map(Vec::len), Some(5));
    assert!(second.get("next_cursor").is_none());
    let none = json_of(&f.get("/v1/support/me/cases?status=resolved").await)?;
    assert_eq!(none["items"], json!([]));
    let none = json_of(&f.get("/v1/support/me/cases?order_id=ord_X").await)?;
    assert_eq!(none["items"], json!([]));
    assert_eq!(f.get("/v1/support/me/cases?status=x").await.status, 422);
    assert_eq!(
        f.http(Request::new("GET", "/v1/support/me/cases"))
            .await
            .status,
        401
    );
    Ok(())
}

#[tokio::test]
async fn pedir_uma_pessoa_nao_passa_pelo_modelo_nem_se_repete() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let path = format!("/v1/support/cases/{CASE}/human");
    let a = f.post(&path, 1, json!({})).await;
    let b = f.post(&path, 1, json!({})).await;
    f.post(&path, 2, json!({})).await;
    assert_eq!((a.status, &a.body), (200, &b.body));
    let out = json_of(&a)?;
    assert_eq!(out["status"], "escalated");
    assert_eq!(out["human"]["mode"], "queue");
    assert_eq!(f.world.calls("case_messages").len(), 0);
    assert_eq!(f.world.events("support.case.escalated.v1").len(), 1);
    let no_key = Request::new("POST", &path).with_auth(buyer());
    assert_eq!(f.http(no_key).await.status, 422);
    Ok(())
}

#[tokio::test]
async fn mensagem_para_a_equipe_entra_mascarada_e_uma_vez() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let path = format!("/v1/support/cases/{CASE}/messages");
    let body = json!({ "text": "Meu CPF é 123.456.789-00. Achei a foto." });
    let a = f.post(&path, 1, body.clone()).await;
    assert_eq!(a.status, 201, "{}", a.body);
    assert!(!a.body.contains("123.456"));
    assert_eq!(f.post(&path, 1, body).await.body, a.body);
    assert_eq!(
        f.post(&path, 1, json!({ "text": "outra" })).await.status,
        422
    );
    for text in ["", "   ", &"a".repeat(2_001)] {
        assert_eq!(f.post(&path, 3, json!({ "text": text })).await.status, 422);
    }
    let id = json_of(&a)?["id"].as_str().ok_or("sem id")?.to_owned();
    let out = json_of(&f.get(&format!("/v1/support/cases/{CASE}")).await)?;
    assert_eq!(out["messages"].as_array().map(Vec::len), Some(1));
    let out = json_of(&f.get(&format!("/v1/support/cases/{CASE}?after={id}")).await)?;
    assert_eq!(out["messages"], json!([]));
    // Respondeu a quem esperava: volta para a equipe.
    f.support
        .change(CASE, |d| {
            d.case.status = Status::WaitingCustomer;
            Ok(())
        })
        .await
        .map_err(code)?;
    f.post(&path, 4, json!({ "text": "Aqui está." })).await;
    assert_eq!(f.case().await?.status, Status::InService);
    f.support
        .change(CASE, |d| d.resolve(super::Author::Team, "Fim."))
        .await
        .map_err(code)?;
    let r = f.post(&path, 5, json!({ "text": "E agora?" })).await;
    assert_eq!(json_of(&r)?["code"], "case-closed");
    Ok(())
}

#[tokio::test]
async fn comprovante_nasce_com_o_registro_e_nao_muda() -> Test {
    let f = fixture()?;
    f.complain().await?;
    let path = format!("/v1/support/cases/{CASE}/receipts/1");
    let receipt = json_of(&f.get(&path).await)?;
    let protocol = f.case().await?.protocol;
    assert_eq!(receipt["protocol"], protocol);
    assert_eq!(
        receipt["issued_at_text"],
        "15/12/2026, às 10h (horário de Brasília)"
    );
    assert_eq!(receipt["order_number"], "48301");
    assert_eq!(receipt["items"][0]["quantity"], 1);
    assert_eq!(
        receipt["summary"],
        "Reclamação registrada: Veio diferente do anúncio."
    );
    // Uma decisão nova gera outro, e o primeiro fica igual.
    f.accept("partial_refund", 1).await?;
    assert_eq!(json_of(&f.get(&path).await)?, receipt);
    let second = json_of(&f.get(&path.replace("/1", "/2")).await)?;
    assert_eq!(second["amount"], brl(3_600));
    assert_eq!(f.get(&path.replace("/1", "/3")).await.status, 404);
    assert_eq!(f.get(&path.replace("/1", "/x")).await.status, 404);
    let again = Item::new(case_pk(CASE), "RCP#0001", &json!({})).map_err(|e| e.to_string())?;
    assert!(matches!(
        f.support.store.write(vec![WriteOp::create(again)]).await,
        Err(StoreError::Conflict)
    ));
    Ok(())
}

/// Se a transação do registro falha, o comprovante não fica sozinho.
#[tokio::test]
async fn registro_e_comprovante_sao_uma_transacao() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let (case, version) = f.support.load_case(CASE).await.map_err(code)?;
    let mut stale = f.support.draft(case, version);
    f.human(CASE, json!({ "account_id": BUYER })).await?;
    stale
        .receipt(super::super::record::ReceiptKind::Complaint)
        .map_err(code)?;
    assert!(matches!(
        f.support.save(stale).await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(f.support.receipts(CASE).await.map_err(code)?.len(), 0);
    Ok(())
}

#[tokio::test]
async fn pdf_do_comprovante_e_do_historico_trazem_o_protocolo() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.accept("partial_refund", 1).await?;
    f.post(
        &format!("/v1/support/cases/{CASE}/messages"),
        9,
        json!({ "text": "x" }),
    )
    .await;
    let protocol = f.case().await?.protocol;
    for path in ["receipts/1", "history"] {
        let r = f
            .get(&format!("/v1/support/cases/{CASE}/{path}?format=pdf"))
            .await;
        assert_eq!(r.header_value("content-type"), Some("application/pdf"));
        assert!(r.body.starts_with("%PDF-1.4") && r.body.trim_end().ends_with("%%EOF"));
        assert!(r.body.contains(&protocol), "{path}");
        assert!(r.body.is_ascii());
    }
    let r = f.get(&format!("/v1/support/cases/{CASE}/history")).await;
    let out = json_of(&r)?;
    assert_eq!(out["receipts"].as_array().map(Vec::len), Some(2));
    assert_eq!(out["case"]["id"], CASE);
    assert!(out["exported_at"].is_string());
    assert_eq!(
        f.get(&format!("/v1/support/cases/{CASE}/history?format=doc"))
            .await
            .status,
        422
    );
    Ok(())
}

#[tokio::test]
async fn rotas_desconhecidas_sao_404() -> Test {
    let f = fixture()?;
    for (method, path) in [
        ("DELETE", "/v1/support/cases/cas_1"),
        ("POST", "/v1/support/me/cases"),
        ("GET", "/v1/support/cases/cas_1/solutions"),
    ] {
        assert_eq!(f.http(Request::new(method, path)).await.status, 404);
    }
    Ok(())
}
