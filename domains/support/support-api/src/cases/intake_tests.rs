//! Protocolo, situações, mensagens, escalada e elegibilidade (tarefas 15 a 19).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};

use saci_commerce_kit::events::{Consumer, event};
use saci_commerce_kit::store::{Item, StoreError, StoreExt, WriteOp};
use serde_json::{Value, json};

use super::super::messages::CaseConversations;
use super::super::record::{Author, Kind, Status, case_pk, queue};
use super::super::testing::*;
use super::{Opening, Owner, format_protocol, valid_protocol};
use crate::rules::local_day;
use saci_commerce_kit::clock::Clock as _;

type Test = Result<(), String>;

#[tokio::test]
async fn mil_protocolos_em_paralelo_sao_distintos() -> Test {
    let f = fixture()?;
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..1_000 {
        let support = f.support.clone();
        tasks.spawn(async move {
            support
                .call_open(&format!("cas_P{i:04}"))
                .await
                .map_err(code)
        });
    }
    let mut seen = HashSet::new();
    while let Some(done) = tasks.join_next().await {
        let protocol = done.map_err(|e| e.to_string())??;
        assert!(protocol.starts_with("20261215-"), "{protocol}");
        assert!(valid_protocol(&protocol), "{protocol}");
        assert!(seen.insert(protocol));
    }
    assert_eq!(seen.len(), 1_000);
    Ok(())
}

impl crate::Support {
    async fn call_open(&self, id: &str) -> Result<String, saci_commerce_kit::Problem> {
        let owner = Owner::account(BUYER);
        let opening = Opening {
            case_id: id,
            protocol: None,
            conversation_id: CONVERSATION,
            owner: &owner,
            kind: Kind::Complaint,
            config_version: "c1",
            context_version: "d1",
        };
        self.create(&opening, super::eight_digits, |_| Ok(()))
            .await
            .map(|c| c.protocol)
    }
}

#[tokio::test]
async fn colisao_de_protocolo_e_refeita() -> Test {
    let f = fixture()?;
    let owner = Owner::account(BUYER);
    let opening = |id: &'static str| Opening {
        case_id: id,
        protocol: None,
        conversation_id: CONVERSATION,
        owner: &owner,
        kind: Kind::Complaint,
        config_version: "c1",
        context_version: "d1",
    };
    let digits = AtomicU32::new(0);
    // 7, 7, 7, 8: o segundo atendimento bate duas vezes no primeiro.
    let next = || Ok([7, 7, 7, 8][digits.fetch_add(1, Ordering::SeqCst) as usize % 4]);
    let a = f.support.create(&opening("cas_A"), next, |_| Ok(())).await;
    let b = f.support.create(&opening("cas_B"), next, |_| Ok(())).await;
    let (a, b) = (a.map_err(code)?, b.map_err(code)?);
    assert_eq!(a.protocol, "20261215-00000007");
    assert_eq!(b.protocol, "20261215-00000008");
    assert_eq!(digits.load(Ordering::SeqCst), 4);
    let day = local_day(f.clock.now());
    assert_eq!(format_protocol(day, 48_271_936), "20261215-48271936");
    Ok(())
}

#[tokio::test]
async fn abrir_cria_registro_indices_e_evento_juntos() -> Test {
    let f = fixture()?;
    let body = json!({
        "case_id": CASE, "conversation_id": CONVERSATION, "owner": { "account_id": BUYER },
        "kind": "complaint", "order_id": ORDER, "config_version": "c1", "context_version": "d1",
    });
    let a = f.internal("open_case", body.clone()).await?;
    // Pedido com uma venda só: não se pergunta a venda nem a vitrine.
    let case = f.case().await?;
    assert_eq!(case.sale_id.as_deref(), Some(SALE));
    assert_eq!(a["case"]["due_at"], "2026-12-22T13:00:00Z");
    assert_eq!(case.internal_due_at, "2026-12-18T13:00:00Z");
    assert_eq!(a["case"]["order_number"], "48301");
    assert!(a.get("claim_code").is_none(), "com conta não há código");
    for pk in [
        format!("CACC#{BUYER}"),
        "CSTF#stf_01JC7Q".into(),
        format!("CORD#{ORDER}"),
        "CMONTH#2026-12".into(),
        format!("CQUEUE#{}", queue::CAIPORA),
        format!("CPROTO#{}", case.protocol),
    ] {
        assert_eq!(f.count(&pk).await?, 1, "{pk}");
    }
    // Repetir devolve o mesmo, sem outro evento.
    assert_eq!(f.internal("open_case", body).await?, a);
    assert_eq!(f.world.events("support.case.opened.v1").len(), 1);
    // Outra conta com o mesmo id recebe a recusa de inexistente.
    let other = json!({
        "case_id": CASE, "conversation_id": CONVERSATION, "owner": { "account_id": "acc_OUTRA" },
        "kind": "complaint", "config_version": "c1", "context_version": "d1",
    });
    assert_eq!(
        f.internal("open_case", other).await,
        Err("not-found".into())
    );
    Ok(())
}

#[tokio::test]
async fn duvida_e_pedido_alheio_nao_abrem() -> Test {
    let f = fixture()?;
    assert_eq!(f.open("question").await, Err("validation-failed".into()));
    let base = json!({
        "case_id": CASE, "conversation_id": CONVERSATION, "kind": "complaint",
        "config_version": "c1", "context_version": "d1",
    });
    for (owner, order, expected) in [
        (json!({}), Value::Null, "validation-failed"),
        (
            json!({ "claim_code": "AAAA-BBBB-CCCC" }),
            Value::Null,
            "validation-failed",
        ),
        (
            json!({ "account_id": "acc_OUTRA" }),
            json!(ORDER),
            "not-found",
        ),
        (
            json!({ "guest_order_id": ORDER }),
            json!("ord_OUTRO"),
            "not-found",
        ),
    ] {
        let mut body = base.clone();
        body["owner"] = owner;
        if !order.is_null() {
            body["order_id"] = order;
        }
        assert_eq!(f.internal("open_case", body).await, Err(expected.into()));
    }
    let mut bad = base.clone();
    bad["owner"] = json!({ "account_id": BUYER });
    bad["protocol"] = json!("2026-1");
    assert_eq!(
        f.internal("open_case", bad).await,
        Err("validation-failed".into())
    );
    assert_eq!(f.count("CMONTH#2026-12").await?, 0, "nada ficou gravado");
    Ok(())
}

#[tokio::test]
async fn com_o_orders_fora_o_protocolo_sai_e_o_informado_vale() -> Test {
    let f = fixture()?;
    f.world.fail("support_orders", 1, "service-unavailable");
    let out = f
        .internal(
            "open_case",
            json!({
                "case_id": CASE, "protocol": "20261215-11223344", "conversation_id": CONVERSATION,
                "owner": { "account_id": BUYER }, "kind": "complaint", "order_id": ORDER,
                "config_version": "c1", "context_version": "d1",
            }),
        )
        .await?;
    assert_eq!(out["case"]["protocol"], "20261215-11223344");
    // O mesmo número em outro atendimento: sai outro.
    let other = f
        .internal(
            "open_case",
            json!({
                "case_id": "cas_OUTRO", "protocol": "20261215-11223344",
                "conversation_id": CONVERSATION, "owner": { "account_id": BUYER },
                "kind": "complaint", "config_version": "c1", "context_version": "d1",
            }),
        )
        .await?;
    assert_ne!(other["case"]["protocol"], "20261215-11223344");
    Ok(())
}

#[tokio::test]
async fn sem_conta_o_codigo_sai_uma_vez_e_fica_so_o_resumo() -> Test {
    let f = fixture()?;
    let body = json!({
        "case_id": CASE, "conversation_id": CONVERSATION, "owner": { "guest_order_id": ORDER },
        "kind": "withdrawal", "config_version": "c1", "context_version": "d1",
    });
    let out = f.internal("open_case", body.clone()).await?;
    let claim = out["claim_code"].as_str().ok_or("sem código")?.to_owned();
    assert_eq!(claim.len(), 14);
    assert_eq!(f.internal("open_case", body).await?["claim_code"], claim);
    let stored = serde_json::to_string(&f.case().await?).map_err(|e| e.to_string())?;
    assert!(!stored.contains(&claim) && !stored.contains(&claim.replace('-', "")));
    let case = f.case().await?;
    assert!(Owner::claim(&claim).proves(&case));
    assert!(Owner::claim(&claim.to_lowercase().replace('-', "")).proves(&case));
    assert!(!Owner::claim("AAAA-AAAA-AAAA").proves(&case));
    assert!(!Owner::default().proves(&case));
    Ok(())
}

#[tokio::test]
async fn transicoes_validas_e_proibidas() -> Test {
    use Status::*;
    let all = [
        Open,
        Proposed,
        Executing,
        Escalated,
        InService,
        WaitingCustomer,
        Resolved,
    ];
    let valid = [
        (Open, Proposed),
        (Open, Escalated),
        (Open, Resolved),
        (Proposed, Open),
        (Proposed, Executing),
        (Proposed, Escalated),
        (Executing, Resolved),
        (Executing, Escalated),
        (Executing, Open),
        (Escalated, InService),
        (Escalated, Proposed),
        (InService, WaitingCustomer),
        (InService, Proposed),
        (InService, Resolved),
        (InService, Escalated),
        (WaitingCustomer, InService),
        (WaitingCustomer, Resolved),
        (Resolved, Escalated),
    ];
    let f = fixture()?;
    f.open("complaint").await?;
    let (base, version) = f.support.load_case(CASE).await.map_err(code)?;
    for from in all {
        for to in all {
            let mut case = base.clone();
            case.status = from;
            let mut d = f.support.draft(case, version);
            let done = d.go(to, Author::System, "teste");
            assert_eq!(done.is_ok(), valid.contains(&(from, to)), "{from:?} {to:?}");
            if let Err(p) = done {
                assert_eq!(p.status, 409);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn cada_mudanca_tem_evento_com_autor_versoes_e_ordem() -> Test {
    let f = fixture()?;
    f.complain().await?;
    let events = f.support.timeline(CASE).await.map_err(code)?;
    let seen: Vec<(Option<Status>, Status)> = events.iter().map(|e| (e.from, e.to)).collect();
    assert_eq!(
        seen,
        [
            (None, Status::Open),
            (Some(Status::Open), Status::Open),
            (Some(Status::Open), Status::Proposed),
        ]
    );
    assert!(events.iter().all(|e| e.at == "2026-12-15T13:00:00Z"
        && e.rules_version == "2026-12-15.1"
        && e.config_version.as_deref() == Some("c1")));
    // Um evento gravado não pode ser trocado: a escrita exige que não exista.
    let items = f
        .support
        .store
        .query_all(case_pk(CASE), "EVT#".into())
        .await
        .map_err(|e| e.to_string())?;
    let again =
        Item::new(case_pk(CASE), items[0].sk.clone(), &json!({})).map_err(|e| e.to_string())?;
    assert!(matches!(
        f.support.store.write(vec![WriteOp::create(again)]).await,
        Err(StoreError::Conflict)
    ));
    Ok(())
}

/// A garantia da linha do tempo e dos comprovantes é do código: eles só entram
/// por `create`, e num lugar só.
#[test]
fn eventos_e_comprovantes_so_se_criam() {
    let draft = include_str!("draft.rs");
    // As únicas escritas sem `create` são o registro e os índices.
    assert_eq!(draft.matches("WriteOp::put(").count(), 1);
    assert_eq!(draft.matches("WriteOp::delete(").count(), 1);
    assert_eq!(draft.matches("WriteOp::replace(").count(), 1);
    for (name, source) in [
        ("intake", include_str!("intake.rs")),
        ("execution", include_str!("execution.rs")),
        ("routes", include_str!("routes.rs")),
        ("sweep", include_str!("sweep.rs")),
        ("messages", include_str!("messages.rs")),
    ] {
        assert!(!source.contains("\"EVT#"), "{name} mexe na linha do tempo");
        assert!(!source.contains("WriteOp::delete"), "{name} apaga");
    }
}

// --- mensagens -------------------------------------------------------------------------------

fn message(n: usize, author: &str, text: &str) -> Value {
    json!({ "id": format!("msg_{n:04}"), "author": author, "text": text,
        "created_at": format!("2026-12-15T13:{:02}:{:02}Z", n / 60, n % 60),
        "config_version": "c1", "context_version": "d1", "model": "fake" })
}

async fn advanced(f: &Fixture) -> Result<(), String> {
    let e = event(
        "assistant",
        "assistant.case.advanced.v1",
        CASE,
        &json!({ "conversation_id": CONVERSATION, "case_id": CASE }),
    )
    .map_err(code)?;
    CaseConversations(f.support.clone())
        .handle(&e)
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn mensagens_entram_mascaradas_e_sem_repetir() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let personal = "Meu CPF é 123.456.789-00, fone (85) 98765-1234, ana@exemplo.com, \
                    cartão 4111 1111 1111 1111, moro na Rua das Flores, 120";
    if let Ok(mut m) = f.world.messages.lock() {
        m.push(message(1, "customer", personal));
        m.push(message(
            2,
            "caipora",
            "Sinto muito. Pode me mandar uma foto?",
        ));
    }
    advanced(&f).await?;
    advanced(&f).await?;
    let all = f.support.messages_of(CASE, None).await.map_err(code)?;
    assert_eq!(all.len(), 2);
    for secret in ["123.456", "98765", "ana@", "4111", "Flores"] {
        assert!(!all[0].text.contains(secret), "{}", all[0].text);
    }
    assert_eq!(all[1].model.as_deref(), Some("fake"));
    assert!(all[1].public().get("model").is_none());
    assert_eq!(f.case().await?.last_message.as_deref(), Some("msg_0002"));
    Ok(())
}

#[tokio::test]
async fn leitura_retoma_depois_da_falha_e_le_todas_as_paginas() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    if let Ok(mut m) = f.world.messages.lock() {
        m.extend((0..230).map(|n| message(n, "customer", "oi")));
    }
    f.world.fail("case_messages", 1, "service-unavailable");
    assert!(advanced(&f).await.is_err(), "volta para a fila");
    advanced(&f).await?;
    let all = f.support.messages_of(CASE, None).await.map_err(code)?;
    assert_eq!(all.len(), 230);
    let rest = f.support.messages_of(CASE, Some("msg_0227")).await;
    assert_eq!(rest.map_err(code)?.len(), 2);
    Ok(())
}

// --- equipe ----------------------------------------------------------------------------------

#[tokio::test]
async fn pedir_uma_pessoa_dentro_do_horario_entra_na_fila() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let out = f.human(CASE, json!({ "account_id": BUYER })).await?;
    let human = &out["case"]["human"];
    assert_eq!(out["case"]["status"], "escalated");
    assert_eq!(human["mode"], "queue");
    assert_eq!(human["position"], 1);
    assert_eq!(human["estimated_minutes"], 5);
    // O prazo dito é o calculado, no horário de Brasília.
    assert!(
        human["message"]
            .as_str()
            .is_some_and(|m| m.contains("22 de dezembro, às 10h"))
    );
    assert_eq!(f.human(CASE, json!({ "account_id": BUYER })).await?, out);
    let sent = f.world.events("support.case.escalated.v1");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["trigger"], "customer");
    assert_eq!(sent[0]["priority"], "normal");
    // Quem chega depois fica em segundo.
    f.clock.advance(60);
    let second = f.human("cas_B", json!({})).await?;
    assert_eq!(second["case"]["human"]["position"], 2);
    Ok(())
}

#[tokio::test]
async fn fora_do_horario_e_feriado_viram_chamado_prioritario() -> Test {
    // 23h de Brasília: a equipe volta às 8h do dia seguinte.
    let f = fixture()?;
    f.clock.advance(13 * 3_600);
    f.open("complaint").await?;
    let out = f.human(CASE, json!({ "account_id": BUYER })).await?;
    let human = &out["case"]["human"];
    assert_eq!(human["mode"], "priority");
    assert_eq!(human["returns_at"], "2026-12-16T11:00:00Z");
    assert!(
        human["message"]
            .as_str()
            .is_some_and(|m| m.contains("amanhã, às 8h"))
    );
    assert!(human.get("position").is_none());
    assert_eq!(
        f.world.events("support.case.escalated.v1")[0]["priority"],
        "high"
    );

    let closed = RULES.replace("closed_dates: []", "closed_dates: [2026-12-15, 2026-12-16]");
    let f = fixture_with(&closed)?;
    f.open("complaint").await?;
    let out = f.human(CASE, json!({ "account_id": BUYER })).await?;
    assert_eq!(out["case"]["human"]["returns_at"], "2026-12-17T11:00:00Z");
    assert!(
        out["case"]["human"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("em 17 de dezembro, às 8h"))
    );
    Ok(())
}

#[tokio::test]
async fn atendente_sem_pedido_ganha_protocolo_sem_pedir_nada() -> Test {
    let f = fixture()?;
    let out = f.human(CASE, json!({})).await?;
    assert_eq!(out["case"]["kind"], "question");
    assert_eq!(out["case"]["status"], "escalated");
    let claim = out["claim_code"].as_str().ok_or("sem código")?;
    // A resposta se perdeu e o `assistant` repete, ainda sem o código.
    assert_eq!(f.human(CASE, json!({})).await?["claim_code"], claim);
    assert_eq!(
        f.human(CASE, json!({ "claim_code": "AAAA-AAAA-AAAA" }))
            .await,
        Err("not-found".into())
    );
    assert!(f.human(CASE, json!({ "claim_code": claim })).await.is_ok());
    assert_eq!(
        f.human("cas_NOVO", json!({ "claim_code": claim })).await,
        Err("not-found".into())
    );
    Ok(())
}

#[tokio::test]
async fn quinta_etapa_sem_desfecho_passa_para_a_equipe() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let vague = json!({ "kind": "complaint" });
    for steps in 1..5 {
        let out = f.evaluate_at(vague.clone(), steps).await?;
        assert_eq!(out["escalated"], false, "etapa {steps}");
        assert_eq!(out["missing"], json!(["reason"]));
    }
    let out = f.evaluate_at(vague, 5).await?;
    assert_eq!(out["escalated"], true);
    assert_eq!(
        f.world.events("support.case.escalated.v1")[0]["trigger"],
        "max_steps"
    );
    // A contagem nunca diminui.
    let out = f.evaluate_at(json!({ "kind": "complaint" }), 2).await?;
    assert_eq!(out["case"]["steps"], 5);
    Ok(())
}

#[tokio::test]
async fn quem_espera_a_equipe_ainda_resolve_com_a_caipora() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    f.human(CASE, json!({ "account_id": BUYER })).await?;
    let out = f.evaluate(divergence()).await?;
    assert_eq!(out["case"]["status"], "proposed");
    assert_eq!(out["solutions"].as_array().map(Vec::len), Some(3));
    // E continua no lugar dela na fila.
    assert_eq!(out["case"]["human"]["position"], 1);
    assert_eq!(f.count(&format!("CQUEUE#{}", queue::TEAM)).await?, 1);
    Ok(())
}

#[tokio::test]
async fn continuar_em_outra_conversa_traz_o_relato() -> Test {
    let f = fixture()?;
    f.complain().await?;
    let ask =
        |owner: Value| json!({ "case_id": CASE, "owner": owner, "conversation_id": "cnv_NOVA" });
    let out = f
        .internal("case_context", ask(json!({ "account_id": BUYER })))
        .await?;
    assert_eq!(out["report"]["reason"], "not_as_described");
    assert_eq!(out["report"]["items"][0]["listing_id"], LISTING);
    assert_eq!(out["report"]["upload_ids"], json!(["upl_01JF2M"]));
    assert_eq!(out["solutions"].as_array().map(Vec::len), Some(3));
    assert_eq!(f.case().await?.conversation_id.as_deref(), Some("cnv_NOVA"));
    for owner in [json!({ "account_id": "acc_OUTRA" }), json!({})] {
        assert_eq!(
            f.internal("case_context", ask(owner)).await,
            Err("not-found".into())
        );
    }
    Ok(())
}

// --- elegibilidade ---------------------------------------------------------------------------

fn types(out: &Value) -> Vec<&str> {
    out["solutions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["type"].as_str())
        .collect()
}

#[tokio::test]
async fn arrependimento_vale_ate_o_fim_do_setimo_dia() -> Test {
    // Aberto em 15/12. Entregas às 23h59 de Brasília do dia dado.
    for (delivered, ok) in [
        (Some("2026-12-16T02:59:00Z"), true),  // hoje
        (Some("2026-12-09T02:59:00Z"), true),  // 08/12: 7 dias
        (Some("2026-12-08T02:59:00Z"), false), // 07/12: 8 dias
        (None, true),                          // sem entrega registrada
    ] {
        let f = fixture()?;
        f.world.sale(|s| {
            s["delivered_at"] = json!(delivered);
            if delivered.is_none() {
                s["status"] = json!("shipped");
            }
        });
        f.open("withdrawal").await?;
        let out = f.evaluate(json!({ "kind": "withdrawal" })).await?;
        assert_eq!(out["missing"], json!([]), "não pede motivo nem foto");
        if ok {
            assert_eq!(types(&out), ["return_refund"], "{delivered:?}");
            assert_eq!(out["solutions"][0]["amount"], brl(13_800));
            assert_eq!(out["case"]["receipts"], json!([]));
        } else {
            assert_eq!(out["explanation"]["code"], "withdrawal_expired");
            assert!(
                out["explanation"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("14 de dezembro") && t.contains("defeito"))
            );
            assert_eq!(out["case"]["status"], "open");
        }
    }
    Ok(())
}

#[tokio::test]
async fn quem_abriu_no_ultimo_dia_nao_perde_o_prazo_na_conversa() -> Test {
    let f = fixture()?;
    f.world
        .sale(|s| s["delivered_at"] = json!("2026-12-08T15:00:00Z"));
    f.open("withdrawal").await?;
    f.clock.advance(DAY);
    let out = f.evaluate(json!({ "kind": "withdrawal" })).await?;
    assert_eq!(types(&out), ["return_refund"]);
    Ok(())
}

#[tokio::test]
async fn parte_das_pecas_volta_com_o_frete_proporcional() -> Test {
    let f = fixture()?;
    f.world.sale(|s| {
        s["items"] = json!([
            { "listing_id": LISTING, "title": "Tigela", "quantity": 2, "unit_price": brl(6_000) },
            { "listing_id": "lst_B", "title": "Caneca", "quantity": 1, "unit_price": brl(6_000) },
        ]);
    });
    f.open("withdrawal").await?;
    let out = f.evaluate(json!({ "kind": "withdrawal" })).await?;
    assert_eq!(
        out["missing"],
        json!(["items"]),
        "com várias peças, pergunta quais"
    );
    let mut report =
        json!({ "kind": "withdrawal", "items": [{ "listing_id": LISTING, "quantity": 1 }] });
    let out = f.evaluate(report.clone()).await?;
    assert_eq!(out["solutions"][0]["amount"], brl(6_600));
    let id = out["solutions"][0]["id"].clone();
    // Outra escolha: a mesma solução, em outra versão.
    report["items"][0]["quantity"] = json!(2);
    let out = f.evaluate(report.clone()).await?;
    assert_eq!(out["solutions"][0]["amount"], brl(13_200));
    assert_eq!(out["solutions"][0]["id"], id);
    assert_eq!(out["solutions"][0]["version"], 2);
    report["items"][0]["quantity"] = json!(3);
    let out = f.evaluate(report).await?;
    assert_eq!(out["missing"], json!(["items"]), "mais do que comprou");
    assert_eq!(out["case"]["status"], "open");
    Ok(())
}

#[tokio::test]
async fn antes_do_envio_o_caminho_e_o_cancelamento() -> Test {
    for kind in ["cancellation", "withdrawal", "complaint"] {
        let f = fixture()?;
        f.world.sale(|s| {
            s["status"] = json!("awaiting_shipment");
            s["cancellable"] = json!(true);
            s["shipped_at"] = Value::Null;
            s["delivered_at"] = Value::Null;
        });
        f.open(kind).await?;
        let out = f.evaluate(json!({ "kind": kind })).await?;
        assert_eq!(types(&out), ["cancellation"], "{kind}");
        assert_eq!(out["solutions"][0]["amount"], brl(13_800));
        if kind != "cancellation" {
            assert_eq!(out["explanation"]["code"], "use_cancellation");
        }
        assert_eq!(f.world.calls("open_return").len(), 0);
    }
    Ok(())
}

#[tokio::test]
async fn cancelamento_recusado_explica_a_situacao() -> Test {
    for (change, code, text) in [
        (
            json!({ "status": "shipped", "delivered_at": null }),
            "not_delivered_yet",
            "já foi enviado",
        ),
        (
            json!({ "status": "in_production", "shipped_at": null, "delivered_at": null,
                "production_started_at": "2026-12-14T12:00:00Z", "customized": true }),
            "not_cancellable",
            "produção dessa peça",
        ),
        (
            json!({ "status": "cancelled", "shipped_at": null, "delivered_at": null }),
            "not_cancellable",
            "não pode mais",
        ),
    ] {
        let f = fixture()?;
        f.world.sale(|s| {
            for (k, v) in change.as_object().into_iter().flatten() {
                if k == "customized" {
                    s["items"][0]["customized"] = v.clone();
                } else {
                    s[k] = v.clone();
                }
            }
        });
        f.open("cancellation").await?;
        let out = f.evaluate(json!({ "kind": "cancellation" })).await?;
        assert_eq!(out["explanation"]["code"], code);
        assert!(
            out["explanation"]["text"]
                .as_str()
                .is_some_and(|t| t.contains(text)),
            "{out}"
        );
        assert_eq!(types(&out).len(), 0);
    }
    // Já entregue: quem pede cancelamento tem o arrependimento.
    let f = fixture()?;
    f.open("cancellation").await?;
    let out = f.evaluate(json!({ "kind": "cancellation" })).await?;
    assert_eq!(types(&out), ["return_refund"]);
    Ok(())
}

#[tokio::test]
async fn pedido_de_varias_vitrines_cancela_inteiro_ou_pergunta_a_parte() -> Test {
    let f = fixture()?;
    f.world.order(|o| {
        let mut a = o["sales"][0].clone();
        a["cancellable"] = json!(true);
        a["delivered_at"] = Value::Null;
        a["shipped_at"] = Value::Null;
        a["status"] = json!("awaiting_shipment");
        let mut b = a.clone();
        b["sale_id"] = json!("sal_B");
        b["storefront_id"] = json!("stf_B");
        o["sales"] = json!([a, b]);
    });
    f.open("cancellation").await?;
    let out = f.evaluate(json!({ "kind": "cancellation" })).await?;
    assert_eq!(out["solutions"][0]["amount"], brl(27_600));
    // Uma já foi enviada: a pessoa escolhe a parte.
    f.world.order(|o| {
        o["sales"][1]["cancellable"] = json!(false);
        o["sales"][1]["shipped_at"] = json!("2026-12-14T12:00:00Z");
    });
    let out = f.evaluate(json!({ "kind": "cancellation" })).await?;
    assert_eq!(out["missing"], json!(["sale_id"]));
    let out = f
        .evaluate(json!({ "kind": "cancellation", "sale_id": SALE }))
        .await?;
    assert_eq!(out["solutions"][0]["amount"], brl(13_800));
    // Sem pagamento, o pedido é um só e nada volta.
    f.world.order(|o| {
        for i in 0..2 {
            o["sales"][i]["status"] = json!("pending_payment");
            o["sales"][i]["cancellable"] = json!(true);
        }
    });
    let out = f
        .evaluate(json!({ "kind": "cancellation", "sale_id": SALE }))
        .await?;
    assert!(out["solutions"][0].get("amount").is_none());
    assert_eq!(f.case().await?.sale_id, None);
    Ok(())
}

#[tokio::test]
async fn divergencia_com_foto_oferece_as_tres_e_retem_o_repasse() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let out = f
        .evaluate(json!({ "kind": "complaint", "reason": "not_as_described" }))
        .await?;
    assert_eq!(out["missing"], json!(["description", "evidence"]));
    assert_eq!(f.world.calls("open_return").len(), 0);
    let out = f.evaluate(divergence()).await?;
    assert_eq!(
        types(&out),
        ["partial_refund", "return_refund", "replacement"]
    );
    // 30% de R$ 120,00.
    assert_eq!(out["solutions"][0]["amount"], brl(3_600));
    assert_eq!(out["solutions"][0]["refund_method"], "pix");
    assert_eq!(out["case"]["receipts"][0]["kind"], "complaint");
    assert!(out["solutions"][0].get("rules_version").is_none());
    let hold = f.world.calls("open_return");
    assert_eq!(hold.len(), 1);
    assert!(hold[0].get("shipment").is_none());
    assert!(!f.case().await?.hold_pending);
    assert_eq!(f.world.events("support.case.updated.v1").len(), 1);
    // Repetir o relato não repete comprovante, aviso nem retenção.
    let again = f.evaluate(divergence()).await?;
    assert_eq!(again["solutions"], out["solutions"]);
    assert_eq!(f.case().await?.receipts.len(), 1);
    assert_eq!(f.world.calls("open_return").len(), 1);
    Ok(())
}

#[tokio::test]
async fn sem_foto_segue_para_a_equipe_sem_ser_barrado() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    let out = f
        .evaluate(json!({ "kind": "complaint", "reason": "defective",
            "description": "Veio trincada.", "photo_unavailable": true }))
        .await?;
    assert_eq!(out["escalated"], true);
    assert_eq!(out["explanation"]["code"], "team_decides");
    assert_eq!(out["case"]["receipts"][0]["kind"], "complaint");
    // Uma pessoa decide: a Caipora não oferece mais nada aqui.
    let out = f.evaluate(divergence()).await?;
    assert_eq!(out["solutions"], json!([]));
    assert_eq!(out["escalated"], true);
    assert_eq!(f.case().await?.evidence, ["upl_01JF2M"]);
    Ok(())
}

#[tokio::test]
async fn alcadas_na_fronteira() -> Test {
    // (preço, frete, estoque) → soluções na alçada.
    for (price, freight, stock, expected) in [
        // 30% de R$ 333,33 = R$ 99,99; de R$ 333,34 = R$ 100,00; de R$ 333,37 = R$ 100,01.
        (33_333, 0, 0, vec!["partial_refund", "return_refund"]),
        (33_334, 0, 0, vec!["partial_refund", "return_refund"]),
        (33_337, 0, 0, vec!["return_refund"]),
        (33_337, 16_663, 0, vec!["return_refund"]), // R$ 500,00
        (33_337, 16_664, 0, vec![]),                // R$ 500,01
        (
            20_000,
            0,
            1,
            vec!["partial_refund", "return_refund", "replacement"],
        ),
        (20_001, 0, 1, vec!["partial_refund", "return_refund"]),
        (20_000, 0, 0, vec!["partial_refund", "return_refund"]),
    ] {
        let f = fixture()?;
        f.world.sale(|s| {
            s["items"][0]["unit_price"] = brl(price);
            s["items"][0]["ready_stock"] = json!(stock);
            s["shipping_price"] = brl(freight);
        });
        f.open("complaint").await?;
        let out = f.evaluate(divergence()).await?;
        assert_eq!(types(&out), expected, "{price} + {freight}");
        assert_eq!(out["escalated"], expected.is_empty());
        if expected.is_empty() {
            assert_eq!(out["explanation"]["code"], "above_limit");
            let text = out["explanation"]["text"].as_str().unwrap_or_default();
            assert!(text.contains("vai decidir") && !text.contains("negad"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn terceiro_estorno_sem_devolucao_em_90_dias_vai_para_a_equipe() -> Test {
    let late = |f: &Fixture| {
        f.world.sale(|s| {
            s["status"] = json!("shipped");
            s["delivered_at"] = Value::Null;
            s["estimated_delivery"] = json!("2026-12-14T12:00:00Z");
            s["items"][0]["ready_stock"] = json!(0);
        });
    };
    for (age, expected) in [(0, "escalated"), (91, "proposed")] {
        let f = fixture()?;
        late(&f);
        for i in 0..2 {
            let entry = json!({ "id": format!("cas_V{i}"), "protocol": "x", "kind": "complaint",
                "status": "resolved", "opened_at": "x", "updated_at": "x", "due_at": "x",
                "money_at": saci_commerce_kit::clock::rfc3339_epoch((NOW - age * DAY) as u64) });
            let item = Item::new(format!("CACC#{BUYER}"), format!("2026#{i}"), &entry)
                .map_err(|e| e.to_string())?;
            f.support
                .store
                .write(vec![WriteOp::put(item)])
                .await
                .map_err(|e| e.to_string())?;
        }
        f.open("complaint").await?;
        let out = f
            .evaluate(json!({ "kind": "complaint", "reason": "not_received" }))
            .await?;
        assert_eq!(out["case"]["status"], expected, "{out}");
    }
    Ok(())
}

#[tokio::test]
async fn prazo_de_reclamacao_por_tipo_de_bem() -> Test {
    for (days, durable, ok) in [
        (90, true, true),
        (91, true, false),
        (30, false, true),
        (31, false, false),
    ] {
        let f = fixture()?;
        f.world.sale(|s| {
            let at = saci_commerce_kit::clock::rfc3339_epoch((NOW - days * DAY) as u64);
            s["delivered_at"] = json!(at);
            s["items"][0]["durable"] = json!(durable);
        });
        f.open("complaint").await?;
        let out = f.evaluate(divergence()).await?;
        assert_eq!(!types(&out).is_empty(), ok, "{days} {durable}");
        if !ok {
            assert_eq!(out["explanation"]["code"], "claim_expired");
        }
    }
    Ok(())
}

#[tokio::test]
async fn nao_chegou_e_faltou_peca() -> Test {
    let f = fixture()?;
    f.world.sale(|s| {
        s["status"] = json!("shipped");
        s["delivered_at"] = Value::Null;
        s["estimated_delivery"] = json!("2026-12-15T20:00:00Z");
    });
    f.open("complaint").await?;
    let report = json!({ "kind": "complaint", "reason": "not_received" });
    let out = f.evaluate(report.clone()).await?;
    assert_eq!(out["explanation"]["code"], "not_delivered_yet");
    assert!(
        out["explanation"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("15 de dezembro"))
    );
    // No dia seguinte o prazo venceu: estorno ou reenvio, sem foto nem relato.
    f.clock.advance(DAY);
    let out = f.evaluate(report.clone()).await?;
    assert_eq!(types(&out), ["refund", "replacement"]);
    assert_eq!(out["solutions"][0]["amount"], brl(13_800));
    // Entrega registrada e contestada: uma pessoa confere.
    f.world
        .sale(|s| s["delivered_at"] = json!("2026-12-15T15:00:00Z"));
    let out = f.evaluate(report).await?;
    assert_eq!(out["escalated"], true);

    let f = fixture()?;
    f.open("complaint").await?;
    let out = f
        .evaluate(json!({ "kind": "complaint", "reason": "missing_item",
            "description": "Faltou a tampa." }))
        .await?;
    assert_eq!(types(&out), ["refund", "replacement"]);
    Ok(())
}

#[tokio::test]
async fn cobranca_indevida_tem_48_horas_e_retem_na_hora() -> Test {
    let f = fixture()?;
    f.open("billing").await?;
    let out = f
        .evaluate(json!({ "kind": "billing", "description": "Cobraram a mais." }))
        .await?;
    assert_eq!(out["escalated"], true);
    assert_eq!(out["case"]["due_at"], "2026-12-17T13:00:00Z");
    assert_eq!(f.world.calls("open_return")[0]["kind"], "billing");
    assert_eq!(
        f.world.events("support.case.escalated.v1")[0]["priority"],
        "high"
    );
    Ok(())
}

#[tokio::test]
async fn cobranca_em_dobro_comprovada_ja_oferece_o_estorno() -> Test {
    let charge =
        |id: &str, kind: &str| json!({ "kind": kind, "charge_id": id, "amount": brl(13_800) });
    for (records, offered) in [
        (
            vec![charge("chg_1", "pix.paid"), charge("chg_2", "pix.paid")],
            true,
        ),
        // O mesmo pagamento confirmado duas vezes não é dobro.
        (
            vec![charge("chg_1", "pix.paid"), charge("chg_1", "pix.paid")],
            false,
        ),
        // Já devolvida.
        (
            vec![
                charge("chg_1", "pix.paid"),
                charge("chg_2", "pix.paid"),
                json!({ "kind": "refund.done", "amount": brl(13_800) }),
            ],
            false,
        ),
    ] {
        let f = fixture()?;
        if let Ok(mut r) = f.world.records.lock() {
            *r = records;
        }
        f.open("complaint").await?;
        let out = f
            .evaluate(json!({ "kind": "complaint", "reason": "wrong_charge",
                "description": "Veio duas vezes no extrato." }))
            .await?;
        assert_eq!(out["case"]["kind"], "billing");
        assert_eq!(types(&out) == ["refund"], offered, "{out}");
        assert_eq!(out["escalated"], !offered);
    }
    Ok(())
}

#[tokio::test]
async fn versao_nova_das_regras_vale_conforme_a_vigencia() -> Test {
    let second = |applies: bool| {
        let body = RULES.split_once("versions:\n").map_or("", |(_, b)| b);
        let newer = body
            .replacen("2026-12-15.1", "2026-12-16.1", 1)
            .replacen(
                "effective_from: 2026-12-01",
                "effective_from: 2026-12-16",
                1,
            )
            .replacen(
                "applies_to_open: false",
                &format!("applies_to_open: {applies}"),
                1,
            )
            .replacen("partial_percent: 30", "partial_percent: 10", 1);
        format!("versions:\n{body}{newer}")
    };
    for (applies, amount) in [(false, 3_600), (true, 1_200)] {
        let f = fixture_with(&second(applies))?;
        let out = f.complain().await?;
        assert_eq!(out["solutions"][0]["amount"], brl(3_600), "ainda não vale");
        f.clock.advance(DAY);
        let out = f.evaluate(divergence()).await?;
        assert_eq!(out["solutions"][0]["amount"], brl(amount));
        let used = f.case().await?.offers[0].rules_version.clone();
        assert_eq!(used == "2026-12-16.1", applies);
    }
    Ok(())
}

#[tokio::test]
async fn relato_invalido_ou_de_outra_pessoa_e_recusado() -> Test {
    let f = fixture()?;
    f.open("complaint").await?;
    for (report, expected) in [
        (json!({ "kind": "question" }), "validation-failed"),
        (
            json!({ "kind": "complaint", "upload_ids": ["../segredo"] }),
            "validation-failed",
        ),
        (
            json!({ "kind": "complaint", "description": "a".repeat(2_001) }),
            "validation-failed",
        ),
        (
            json!({ "kind": "complaint", "items": [{ "listing_id": LISTING, "quantity": 0 }] }),
            "validation-failed",
        ),
        (json!({ "kind": "complaint", "cpf": "1" }), "internal-error"),
        (
            json!({ "kind": "complaint", "order_id": "ord_OUTRO" }),
            "not-found",
        ),
    ] {
        assert_eq!(f.evaluate(report).await, Err(expected.into()));
    }
    let stranger = json!({
        "case_id": CASE, "owner": { "account_id": "acc_OUTRA" }, "report": { "kind": "complaint" },
        "steps": 1, "config_version": "c1", "context_version": "d1",
    });
    assert_eq!(
        f.internal("evaluate", stranger).await,
        Err("not-found".into())
    );
    assert_eq!(
        f.support.load_case("cas_X").await.map_err(code).err(),
        Some("not-found".into())
    );
    Ok(())
}

#[tokio::test]
async fn quem_avisar_leva_so_o_primeiro_nome() -> Test {
    let f = fixture()?;
    f.complain().await?;
    let out = f
        .internal("case_parties", json!({ "case_id": CASE }))
        .await?;
    assert_eq!(out["first_name"], "Marina");
    assert_eq!(out["amount"], brl(13_800));
    assert_eq!(out["photo_count"], 1);
    assert_eq!(out["sale_number"], "48301-1");
    assert!(!out.to_string().contains("Alves"));
    Ok(())
}
