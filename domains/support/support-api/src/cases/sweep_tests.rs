//! Prazos, alertas e retomadas (tarefa 23).

use serde_json::json;

use super::super::record::Status;
use super::super::testing::*;

type Test = Result<(), String>;

#[tokio::test]
async fn avisa_com_50_80_e_no_vencimento() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let week = 7 * DAY;
    let mut at = 0;
    for (until, expected) in [
        (week / 2 - 1, 0),
        (week / 2, 1),
        (week * 8 / 10 - 1, 1),
        (week * 8 / 10, 2),
        (week - 1, 2),
        (week, 3),
        (week + DAY, 3),
    ] {
        f.clock.advance(until - at);
        at = until;
        f.support.sweep_cases().await.map_err(code)?;
        let sent = f.world.events("support.case.deadline_alert.v1");
        assert_eq!(sent.len(), expected, "em {until}");
    }
    let sent = f.world.events("support.case.deadline_alert.v1");
    let marks: Vec<_> = sent
        .iter()
        .map(|e| (e["percent"].as_u64(), e["audience"].as_str()))
        .collect();
    assert_eq!(
        marks,
        [
            (Some(50), Some("team")),
            (Some(80), Some("team")),
            (Some(100), Some("supervisor")),
        ]
    );
    assert_eq!(
        f.world.events("support.case.updated.v1"),
        [json!({ "case_id": CASE, "change": "deadline_missed" })]
    );
    Ok(())
}

#[tokio::test]
async fn alerta_nao_leva_dado_pessoal_nem_relato() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.human(CASE, json!({ "account_id": BUYER })).await?;
    f.clock.advance(8 * DAY);
    f.support.sweep_cases().await.map_err(code)?;
    let mut all = f.world.events("support.case.deadline_alert.v1");
    assert_eq!(
        all.len(),
        1,
        "varredura atrasada manda só a marca mais alta"
    );
    all.extend(f.world.events("support.case.escalated.v1"));
    assert_eq!(all.len(), 2);
    for e in &all {
        let text = e.to_string();
        for private in [BUYER, "Marina", "tigela", "Tigela", ORDER, "stf_"] {
            assert!(!text.contains(private), "{text}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn proposta_aceite_e_fim_param_o_relogio() -> Test {
    let f = fixture()?;
    f.complain().await?;
    f.clock.advance(8 * DAY);
    f.support.sweep_cases().await.map_err(code)?;
    assert_eq!(f.world.events("support.case.deadline_alert.v1").len(), 0);
    Ok(())
}

#[tokio::test]
async fn cobranca_tem_o_prazo_proprio() -> Test {
    let f = fixture()?;
    f.open("billing").await?;
    f.evaluate(json!({ "kind": "billing", "description": "Cobraram a mais." }))
        .await?;
    f.clock.advance(DAY);
    f.support.sweep_cases().await.map_err(code)?;
    assert_eq!(
        f.world.events("support.case.deadline_alert.v1")[0]["percent"],
        50
    );
    Ok(())
}

#[tokio::test]
async fn retencao_que_falhou_e_refeita() -> Test {
    let f = fixture()?;
    f.world.fail("open_return", 1, "service-unavailable");
    f.complain().await?;
    assert!(f.case().await?.hold_pending);
    f.clock.advance(300);
    f.support.sweep_cases().await.map_err(code)?;
    assert!(!f.case().await?.hold_pending);
    let calls = f.world.calls("open_return");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    // Venda sem repasse a reter (recusa definitiva): não insiste.
    let f = fixture()?;
    f.world.fail("open_return", 9, "invalid-state");
    f.complain().await?;
    assert!(!f.case().await?.hold_pending);
    Ok(())
}

#[tokio::test]
async fn lembra_de_postar_uma_vez() -> Test {
    for (status, reminders) in [("awaiting_post", 1), ("posted", 0)] {
        let f = fixture()?;
        f.open("withdrawal").await?;
        f.evaluate(json!({ "kind": "withdrawal" })).await?;
        f.accept("return_refund", 1).await?;
        f.world.sale(|s| s["return"]["status"] = json!(status));
        f.clock.advance(10 * DAY - 1);
        f.support.sweep_cases().await.map_err(code)?;
        assert_eq!(f.world.events("support.case.updated.v1").len(), 0);
        for _ in 0..3 {
            f.clock.advance(300);
            f.support.sweep_cases().await.map_err(code)?;
        }
        let sent = f.world.events("support.case.updated.v1");
        assert_eq!(sent.len(), reminders, "{status}");
        assert_eq!(f.case().await?.status, Status::Executing);
    }
    Ok(())
}

#[tokio::test]
async fn so_a_duvida_se_encerra_por_silencio() -> Test {
    let f = fixture()?;
    f.human(CASE, json!({})).await?;
    // A equipe respondeu e espera a pessoa.
    f.support
        .change(CASE, |d| {
            d.case.human = None;
            d.go(Status::InService, super::Author::Team, "Assumiu.")?;
            d.go(Status::WaitingCustomer, super::Author::Team, "Respondeu.")
        })
        .await
        .map_err(code)?;
    f.clock.advance(DAY - 1);
    f.support.sweep_cases().await.map_err(code)?;
    assert_eq!(f.case().await?.status, Status::WaitingCustomer);
    f.clock.advance(1);
    f.support.sweep_cases().await.map_err(code)?;
    assert_eq!(f.case().await?.status, Status::Resolved);
    assert_eq!(
        f.world.events("support.case.resolved.v1")[0]["outcome"],
        "answered"
    );
    // E pode ser reaberta.
    f.support.reopen(CASE).await.map_err(code)?;

    let f = fixture()?;
    f.open("complaint").await?;
    f.clock.advance(60 * DAY);
    f.support.sweep_cases().await.map_err(code)?;
    assert_eq!(f.case().await?.status, Status::Open);
    Ok(())
}

#[tokio::test]
async fn um_atendimento_com_erro_nao_para_os_outros() -> Test {
    let f = fixture()?;
    f.open("withdrawal").await?;
    f.evaluate(json!({ "kind": "withdrawal" })).await?;
    f.accept("return_refund", 1).await?;
    f.human("cas_B", json!({})).await?;
    f.clock.advance(11 * DAY);
    f.world.fail("support_orders", 1, "service-unavailable");
    let swept = f.support.sweep_cases().await.map_err(code)?;
    assert_eq!((swept.seen, swept.failed), (2, 1));
    assert_eq!(f.world.events("support.case.deadline_alert.v1").len(), 1);
    Ok(())
}
