//! Exportação, exclusão e guarda (tarefa 24).

use std::sync::Arc;

use saci_commerce_kit::clock::Clock as _;
use saci_commerce_kit::export::run_in_memory;
use saci_commerce_kit::privacy::{PrivacyConsumer, PrivacySubject};
use saci_commerce_kit::store::StoreExt;
use saci_export::{MemorySink, Section};
use serde_json::{Value, json};

use super::super::testing::*;
use super::KEEP_SECS;
use crate::cases::record::case_pk;
use crate::privacy::BlockersRequest;

type Test = Result<(), String>;

async fn execute(f: &Fixture) -> Test {
    let subject = PrivacySubject {
        request_id: "prv_1".into(),
        account_id: BUYER.into(),
        kind: Some("delete".into()),
        ..PrivacySubject::default()
    };
    PrivacyConsumer(f.support.clone())
        .on("identity.privacy.execute.v1", &subject)
        .await
        .map_err(code)
}

async fn blockers(f: &Fixture) -> Result<Value, String> {
    let q: BlockersRequest =
        serde_json::from_value(json!({ "account_id": BUYER })).map_err(|e| e.to_string())?;
    f.support.closure_blockers(q).await.map_err(code)
}

/// Um atendimento de outra conta, com relato próprio.
async fn other(f: &Fixture) -> Test {
    f.internal(
        "open_case",
        json!({
            "case_id": "cas_OUTRA", "conversation_id": CONVERSATION,
            "owner": { "account_id": "acc_OUTRA" }, "kind": "complaint",
            "config_version": "c1", "context_version": "d1",
        }),
    )
    .await
    .map(|_| ())
}

#[tokio::test]
async fn exporta_os_atendimentos_da_conta_e_so_dela() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.accept("partial_refund", 1).await?;
    other(&f).await?;
    let sink = Arc::new(MemorySink::new());
    let counts = run_in_memory(
        f.support.clone(),
        BUYER,
        vec![Section::BuyerSupport],
        false,
        Vec::new(),
        sink.clone(),
    )
    .await
    .map_err(code)?;
    assert_eq!(counts.iter().map(|c| c.records).sum::<u64>(), 1);
    let all = sink.envelopes();
    let item = all
        .iter()
        .flat_map(|e| &e.items)
        .next()
        .ok_or("sem atendimento")?;
    let data = &item.data;
    assert_eq!(data["case"]["id"], CASE);
    assert_eq!(data["receipts"].as_array().map(Vec::len), Some(2));
    assert!(data["timeline"].as_array().is_some_and(|t| t.len() >= 4));
    assert_eq!(data["photos"][0]["upload_id"], "upl_01JF2M");
    for private in super::INTERNAL {
        assert!(data["case"].get(private).is_none(), "{private}");
    }
    assert!(!data.to_string().contains("cas_OUTRA"));
    Ok(())
}

#[tokio::test]
async fn atendimento_aberto_bloqueia_o_encerramento_da_conta() -> Test {
    let f = fixture()?;
    f.complain().await?;
    other(&f).await?;
    let b = blockers(&f).await?;
    assert_eq!(b["blockers"][0]["code"], "ticket-open");
    assert_eq!(b["blockers"][0]["count"], 1);
    assert_eq!(b["blockers"][0]["ref"], f.case().await?.protocol);
    f.accept("partial_refund", 1).await?;
    assert_eq!(blockers(&f).await?["blockers"], json!([]));
    Ok(())
}

#[tokio::test]
async fn ligado_a_pedido_fica_sem_a_conta() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.accept("partial_refund", 1).await?;
    execute(&f).await?;
    execute(&f).await?;
    let case = f.case().await?;
    assert!(case.account_id.is_none() && case.conversation_id.is_none());
    assert_eq!(f.count(&format!("CACC#{BUYER}")).await?, 0);
    assert_eq!(f.count(&format!("CORD#{ORDER}")).await?, 1);
    let items = f
        .support
        .store
        .query_all(case_pk(CASE), String::new())
        .await
        .map_err(|e| e.to_string())?;
    assert!(items.iter().all(|i| !i.doc.to_string().contains(BUYER)));
    assert!(
        items.iter().any(|i| i.sk.starts_with("RCP#")),
        "o comprovante fica"
    );
    assert_eq!(f.world.calls("discard_case_evidence").len(), 0);
    Ok(())
}

#[tokio::test]
async fn sem_pedido_tudo_e_apagado() -> Test {
    let f = fixture()?;
    f.human(CASE, json!({ "account_id": BUYER })).await?;
    let protocol = f.case().await?.protocol;
    for i in 0..60 {
        f.post(
            &format!("/v1/support/cases/{CASE}/messages"),
            i,
            json!({ "text": format!("mensagem {i}") }),
        )
        .await;
    }
    other(&f).await?;
    // Com o media fora, nada é apagado pela metade: a fila tenta de novo.
    f.world
        .fail("discard_case_evidence", 1, "service-unavailable");
    assert!(execute(&f).await.is_err());
    assert!(f.case().await.is_ok());
    execute(&f).await?;
    for pk in [
        case_pk(CASE),
        format!("CACC#{BUYER}"),
        format!("CPROTO#{protocol}"),
        "CQUEUE#equipe".into(),
    ] {
        assert_eq!(f.count(&pk).await?, 0, "{pk}");
    }
    assert_eq!(f.count("CMONTH#2026-12").await?, 1, "o da outra conta fica");
    Ok(())
}

#[tokio::test]
async fn tudo_o_que_se_grava_tem_prazo() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.post(
        &format!("/v1/support/cases/{CASE}/messages"),
        1,
        json!({ "text": "Oi" }),
    )
    .await;
    let protocol = f.case().await?.protocol;
    let at = f.clock.epoch() + KEEP_SECS;
    for pk in [
        case_pk(CASE),
        format!("CPROTO#{protocol}"),
        format!("CACC#{BUYER}"),
        format!("CORD#{ORDER}"),
    ] {
        let items = f
            .support
            .store
            .query_all(pk.clone(), String::new())
            .await
            .map_err(|e| e.to_string())?;
        assert_ne!(items.len(), 0);
        assert!(items.iter().all(|i| i.expires_at == Some(at)), "{pk}");
    }
    Ok(())
}
