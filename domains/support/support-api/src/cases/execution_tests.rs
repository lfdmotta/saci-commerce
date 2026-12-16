//! Aceite e execução (tarefa 20).

use serde_json::json;

use super::super::record::{ReceiptKind, Status};
use super::super::testing::*;

type Test = Result<(), String>;

#[tokio::test]
async fn aceitar_executa_uma_vez_e_encerra() -> Test {
    let f = fixture()?;
    f.complain().await?;
    let r = f.accept("partial_refund", 1).await?;
    assert_eq!(r.status, 200, "{}", r.body);
    let out = json_of(&r)?;
    assert_eq!(out["status"], "resolved");
    assert_eq!(out["solution"]["amount"], brl(3_600));
    assert!(out["solution"]["completed_at"].is_string());
    assert_eq!(out["solutions"], json!([]));
    assert_eq!(out["receipts"][1]["kind"], "solution");
    // Repetir: a mesma chave e outra chave.
    assert_eq!(json_of(&f.accept("partial_refund", 1).await?)?, out);
    assert_eq!(json_of(&f.accept("partial_refund", 2).await?)?, out);
    let calls = f.world.calls("refund_sale");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["amount"], brl(3_600));
    let done = f.world.events("support.case.resolved.v1");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["outcome"], "partially_refunded");
    // Guarda o texto exato e as regras do aceite.
    let case = f.case().await?;
    let s = case.solution.ok_or("sem aceite")?;
    assert!(s.offer.description.contains("R$ 36,00"));
    assert_eq!(s.offer.rules_version, "2026-12-15.1");
    Ok(())
}

#[tokio::test]
async fn versao_antiga_e_solucao_desconhecida_sao_recusadas() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let path = |id: &str| format!("/v1/support/cases/{CASE}/solutions/{id}/accept");
    let r = f.post(&path("sol_X"), 1, json!({ "version": 1 })).await;
    assert_eq!(r.status, 409);
    assert_eq!(json_of(&r)?["code"], "solution-not-allowed");
    f.evaluate(divergence()).await?;
    let id = f.case().await?.offers[0].id.clone();
    let r = f.post(&path(&id), 2, json!({ "version": 9 })).await;
    let body = json_of(&r)?;
    assert_eq!(
        (r.status, body["code"].as_str()),
        (409, Some("solution-changed"))
    );
    assert_eq!(body["case"]["status"], "proposed");
    for bad in [
        json!({}),
        json!({ "version": 0 }),
        json!({ "version": 1, "texto": "aceito" }),
    ] {
        assert_eq!(f.post(&path(&id), 3, bad).await.status, 422);
    }
    assert_eq!(f.world.calls("refund_sale").len(), 0);
    Ok(())
}

#[tokio::test]
async fn proposta_que_mudou_desde_o_cartao_volta_409_com_a_atual() -> Test {
    let f = fixture()?;
    f.complain().await?;
    // Já houve outro estorno nesta venda: sobra menos.
    f.world.sale(|s| s["refunded"] = brl(10_000));
    let old = f.case().await?.offers[1].clone();
    let r = f.accept("return_refund", 1).await?;
    let body = json_of(&r)?;
    assert_eq!(body["code"], "solution-changed", "{body}");
    let fresh = body["case"]["solutions"]
        .as_array()
        .and_then(|s| s.iter().find(|s| s["type"] == "return_refund"))
        .ok_or("sem a nova")?;
    assert_eq!(fresh["amount"], brl(3_800));
    assert_eq!(fresh["id"], old.id);
    assert_eq!(fresh["version"], 2);
    let r = f.accept("return_refund", 2).await?;
    assert_eq!(r.status, 200, "{}", r.body);
    Ok(())
}

#[tokio::test]
async fn devolucao_espera_a_remessa_e_o_orders_encerra() -> Test {
    let f = fixture()?;
    f.open("withdrawal").await?;
    f.evaluate(json!({ "kind": "withdrawal" })).await?;
    let out = json_of(&f.accept("return_refund", 1).await?)?;
    assert_eq!(out["status"], "executing");
    assert_eq!(out["return"]["status"], "awaiting_post");
    assert!(out["return"]["label_url"].is_string());
    assert_eq!(out["receipts"][0]["kind"], "withdrawal");
    let asked = &f.world.calls("open_return")[0];
    assert_eq!(asked["kind"], "withdrawal");
    assert_eq!(asked["reason"], "changed_mind");
    assert_eq!(asked["shipment"]["paid_by"], "saci");
    assert_eq!(asked["shipment"]["refund_trigger"], "posted");
    assert_eq!(asked["shipment"]["post_within_days"], 10);
    f.return_closed("refunded").await?;
    f.return_closed("refunded").await?;
    assert_eq!(f.case().await?.status, Status::Resolved);
    assert_eq!(f.world.events("support.case.resolved.v1").len(), 1);
    let out = json_of(&f.get(&format!("/v1/support/cases/{CASE}")).await)?;
    assert_eq!(out["return"]["status"], "closed");
    Ok(())
}

#[tokio::test]
async fn devolucao_por_defeito_tem_etiqueta_da_vitrine() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.accept("return_refund", 1).await?;
    let calls = f.world.calls("open_return");
    assert_eq!(calls.len(), 2, "a retenção e depois a remessa");
    assert_eq!(calls[0]["case_id"], calls[1]["case_id"]);
    assert_ne!(calls[0]["resolution_id"], calls[1]["resolution_id"]);
    assert_eq!(calls[1]["shipment"]["paid_by"], "artisan");
    assert_eq!(f.case().await?.receipts[1].kind, ReceiptKind::Solution);
    Ok(())
}

#[tokio::test]
async fn falha_passageira_a_varredura_conclui() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.world.fail("refund_sale", 3, "service-unavailable");
    let out = json_of(&f.accept("partial_refund", 1).await?)?;
    assert_eq!(out["status"], "executing", "o aceite vale");
    for _ in 0..3 {
        assert_eq!(f.case().await?.status, Status::Executing);
        // Antes da hora, nada acontece.
        f.support.sweep_cases().await.map_err(code)?;
        f.clock.advance(300);
        f.support.sweep_cases().await.map_err(code)?;
    }
    assert_eq!(f.case().await?.status, Status::Resolved);
    let calls = f.world.calls("refund_sale");
    assert_eq!(calls.len(), 4);
    assert!(
        calls
            .iter()
            .all(|c| c["resolution_id"] == calls[0]["resolution_id"])
    );
    Ok(())
}

#[tokio::test]
async fn seis_falhas_passam_para_a_equipe_e_avisam() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.world.fail("refund_sale", 99, "service-unavailable");
    f.accept("partial_refund", 1).await?;
    for _ in 0..8 {
        f.clock.advance(300);
        f.support.sweep_cases().await.map_err(code)?;
    }
    assert_eq!(f.world.calls("refund_sale").len(), 6);
    assert_eq!(f.case().await?.status, Status::Escalated);
    let sent = f.world.events("support.case.escalated.v1");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["trigger"], "execution_failed");
    assert_eq!(
        f.world.events("support.case.updated.v1")[1]["change"],
        "execution_failed"
    );
    Ok(())
}

#[tokio::test]
async fn recusa_definitiva_vai_direto_para_a_equipe() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.world
        .fail("create_replacement", 1, "solution-not-allowed");
    let out = json_of(&f.accept("replacement", 1).await?)?;
    assert_eq!(out["status"], "escalated");
    assert_eq!(out["human"]["mode"], "queue");
    Ok(())
}

fn unshipped(f: &Fixture) {
    f.world.sale(|s| {
        s["status"] = json!("awaiting_shipment");
        s["cancellable"] = json!(true);
        s["shipped_at"] = json!(null);
        s["delivered_at"] = json!(null);
    });
}

#[tokio::test]
async fn cancelamento_da_comprovante_na_hora() -> Test {
    let f = fixture()?;
    unshipped(&f);
    f.open("cancellation").await?;
    f.evaluate(json!({ "kind": "cancellation" })).await?;
    let out = json_of(&f.accept("cancellation", 1).await?)?;
    assert_eq!(out["status"], "resolved");
    assert_eq!(out["receipts"][0]["kind"], "cancellation");
    assert_eq!(f.world.calls("cancel_sale")[0]["sale_id"], SALE);
    let r = f.get(&format!("/v1/support/cases/{CASE}/receipts/1")).await;
    let receipt = json_of(&r)?;
    assert!(
        receipt["notes"][0]
            .as_str()
            .is_some_and(|n| n.contains("vale a partir deste registro"))
    );
    assert_eq!(receipt["amount"], brl(13_800));
    Ok(())
}

#[tokio::test]
async fn a_vitrine_enviou_primeiro_e_o_cancelamento_e_recusado() -> Test {
    let f = fixture()?;
    unshipped(&f);
    f.open("cancellation").await?;
    f.evaluate(json!({ "kind": "cancellation" })).await?;
    f.world.fail("cancel_sale", 1, "sale-not-cancellable");
    let r = f.accept("cancellation", 1).await?;
    assert_eq!(r.status, 409);
    let body = json_of(&r)?;
    assert_eq!(body["code"], "sale-not-cancellable");
    assert!(body.to_string().contains("já foi enviado"), "{body}");
    let case = f.case().await?;
    assert_eq!(case.status, Status::Open);
    assert!(case.receipts.is_empty(), "sem comprovante de cancelamento");
    assert!(case.solution.is_none());
    Ok(())
}

#[tokio::test]
async fn com_o_orders_fora_o_aceite_vale_e_conclui_depois() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.world.fail("support_orders", 1, "service-unavailable");
    f.world.fail("refund_sale", 1, "service-unavailable");
    assert_eq!(f.accept("partial_refund", 1).await?.status, 200);
    f.clock.advance(301);
    f.support.sweep_cases().await.map_err(code)?;
    assert_eq!(f.case().await?.status, Status::Resolved);
    Ok(())
}

#[tokio::test]
async fn pediu_uma_pessoa_durante_a_execucao_fica_com_a_equipe() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.accept("return_refund", 1).await?;
    let out = f.human(CASE, json!({ "account_id": BUYER })).await?;
    assert_eq!(out["case"]["status"], "executing");
    assert_eq!(out["case"]["human"]["position"], 1);
    f.return_closed("refunded").await?;
    let case = f.case().await?;
    assert_eq!(case.status, Status::Escalated);
    assert!(case.solution.is_some_and(|s| s.completed_at.is_some()));
    Ok(())
}

#[tokio::test]
async fn cobranca_em_dobro_estorna_pelo_payments() -> Test {
    let f = fixture()?;
    if let Ok(mut r) = f.world.records.lock() {
        for id in ["chg_1", "chg_2"] {
            r.push(json!({ "kind": "pix.paid", "charge_id": id, "amount": brl(13_800) }));
        }
    }
    f.open("billing").await?;
    f.evaluate(json!({ "kind": "billing" })).await?;
    let out = json_of(&f.accept("refund", 1).await?)?;
    assert_eq!(out["status"], "resolved");
    assert_eq!(f.world.calls("refund_sale").len(), 0);
    let asked = &f.world.calls("refund")[0];
    assert_eq!(asked["source"], "support");
    assert!(
        asked["refund_id"]
            .as_str()
            .is_some_and(|i| i == format!("rfd_{}D", ORDER.trim_start_matches("ord_")))
    );
    Ok(())
}

#[tokio::test]
async fn nao_resolveu_reabre_ate_o_trigesimo_dia() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.accept("partial_refund", 1).await?;
    let path = format!("/v1/support/cases/{CASE}/reopen");
    f.clock.advance(30 * DAY);
    let out = json_of(&f.post(&path, 2, json!({})).await)?;
    assert_eq!(out["status"], "escalated");
    assert_eq!(out["handled_by"], "team");
    assert_eq!(out["due_at"], "2027-01-21T13:00:00Z", "o prazo recomeça");
    assert!(out.get("resolved_at").is_none());
    assert_eq!(
        f.world.events("support.case.escalated.v1")[0]["trigger"],
        "not_resolved"
    );
    let protocol = out["protocol"].clone();
    assert_eq!(
        json_of(&f.post(&path, 3, json!({})).await)?["protocol"],
        protocol
    );

    let f = fixture()?;
    f.complain().await?;
    f.accept("partial_refund", 1).await?;
    f.clock.advance(30 * DAY + 1);
    let r = f.post(&path, 2, json!({})).await;
    assert_eq!(
        (r.status, json_of(&r)?["code"].as_str()),
        (409, Some("case-closed"))
    );
    Ok(())
}

#[tokio::test]
async fn aceites_simultaneos_estornam_uma_vez() -> Test {
    let f = std::sync::Arc::new(fixture()?);
    f.complain().await?;
    let mut tasks = tokio::task::JoinSet::new();
    for key in 1..=8 {
        let f = std::sync::Arc::clone(&f);
        tasks.spawn(async move { f.accept("partial_refund", key).await.map(|r| r.status) });
    }
    while let Some(r) = tasks.join_next().await {
        assert_eq!(r.map_err(|e| e.to_string())??, 200);
    }
    let calls = f.world.calls("refund_sale");
    assert!(
        calls
            .iter()
            .all(|c| c["resolution_id"] == calls[0]["resolution_id"])
    );
    assert_eq!(f.world.events("support.case.resolved.v1").len(), 1);
    assert_eq!(f.case().await?.receipts.len(), 2);
    Ok(())
}
