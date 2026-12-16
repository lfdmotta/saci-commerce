//! Segurança do atendimento (história 09, tarefa 50): posse em todas as rotas,
//! rotas internas fora do HTTP e eventos sem dado pessoal.

use saci_commerce_kit::auth::user_context;
use saci_commerce_kit::http::Request;
use saci_commerce_kit::internal::InternalRequest;
use saci_commerce_kit::store::{Item, StoreError, WriteOp};
use serde_json::{Value, json};

use super::super::testing::*;
use crate::ASSISTANT_OPS;

type Test = Result<(), String>;

/// Todas as rotas de um atendimento. Rota nova entra aqui.
fn routes(offer: &str) -> Vec<(&'static str, String, Value)> {
    let path = format!("/v1/support/cases/{CASE}");
    vec![
        ("GET", path.clone(), Value::Null),
        (
            "POST",
            format!("{path}/messages"),
            json!({ "text": "Oi, sou a dona." }),
        ),
        ("POST", format!("{path}/human"), json!({})),
        ("POST", format!("{path}/reopen"), json!({})),
        (
            "POST",
            format!("{path}/solutions/{offer}/accept"),
            json!({ "version": 1 }),
        ),
        ("GET", format!("{path}/receipts/1"), Value::Null),
        ("GET", format!("{path}/receipts/1?format=pdf"), Value::Null),
        ("GET", format!("{path}/history"), Value::Null),
        ("GET", format!("{path}/history?format=pdf"), Value::Null),
    ]
}

fn request(method: &str, path: &str, body: &Value) -> Request {
    let req = Request::new(method, path).with_header("idempotency-key", &idempotency_key(7));
    if body.is_null() {
        req
    } else {
        req.with_json(body)
    }
}

/// A conta alheia, o código errado, o código de outro atendimento e ninguém
/// recebem a mesma resposta de um atendimento que não existe, e nada muda.
#[tokio::test]
async fn nenhuma_rota_responde_a_quem_nao_e_dono() -> Test {
    let f = fixture()?;
    f.complain().await?;
    // Outro atendimento, de quem comprou sem conta, com o próprio código.
    let mut foreign = order();
    foreign["order_id"] = json!("ord_01JCC9");
    if let Ok(mut orders) = f.world.orders.lock() {
        orders.insert("ord_01JCC9".into(), foreign);
    }
    let other = f
        .internal(
            "open_case",
            json!({
                "case_id": "cas_01JF2X", "conversation_id": "cnv_01JF2X",
                "owner": { "guest_order_id": "ord_01JCC9" }, "kind": "withdrawal",
                "config_version": "c1", "context_version": "d1",
            }),
        )
        .await?;
    let claim = other["claim_code"].as_str().ok_or("sem código")?.to_owned();
    let before = f.case().await?;
    let messages = f.count(&format!("CASE#{CASE}")).await?;
    let offer = before.offers.first().ok_or("sem oferta")?.id.clone();
    let missing = f.get("/v1/support/cases/cas_NAOEXISTE").await;
    assert_eq!(missing.status, 404);

    for (n, (method, path, body)) in routes(&offer).into_iter().enumerate() {
        let intruders = [
            (
                "outra conta",
                request(method, &path, &body).with_auth(user_context("acc_OUTRA", 0, None)),
            ),
            (
                "código errado",
                request(method, &path, &body).with_header("x-case-claim", "AAAA-AAAA-AAAA"),
            ),
            (
                "código de outro atendimento",
                request(method, &path, &body).with_header("x-case-claim", &claim),
            ),
            ("ninguém", request(method, &path, &body)),
        ];
        for (who, mut req) in intruders {
            // Um IP por rota: o limite de erros é outro teste.
            req.source_ip = Some(format!("10.1.{n}.1"));
            let r = f.http(req).await;
            assert_eq!(r.status, 404, "{who}: {method} {path}");
            assert_eq!(
                json_of(&r)?["code"],
                json_of(&missing)?["code"],
                "{who}: {method} {path}"
            );
            assert!(!r.body.contains(&before.protocol), "{who}: {method} {path}");
        }
    }
    assert_eq!(f.case().await?, before, "nada mudou");
    assert_eq!(f.count(&format!("CASE#{CASE}")).await?, messages);
    // O dono passa pelas mesmas rotas de leitura.
    assert_eq!(
        f.get(&format!("/v1/support/cases/{CASE}")).await.status,
        200
    );
    Ok(())
}

/// Dois atendimentos da mesma conta com uma vaga só no limite de estornos sem
/// devolução: o segundo aceite conta de novo, mesmo tendo lido antes.
#[tokio::test]
async fn aceites_ao_mesmo_tempo_nao_passam_do_limite_de_estornos() -> Test {
    const OTHER_CASE: &str = "cas_01JF2X";
    let f = fixture()?;
    let mut second = order();
    second["order_id"] = json!("ord_01JCC9");
    second["sales"][0]["sale_id"] = json!("sal_01JCF9");
    if let Ok(mut orders) = f.world.orders.lock() {
        orders.insert("ord_01JCC9".into(), second);
    }
    // Já houve um estorno sem devolução: resta um dos dois.
    let used = json!({ "id": "cas_V1", "protocol": "x", "kind": "complaint", "status": "resolved",
        "opened_at": "x", "updated_at": "x", "due_at": "x",
        "money_at": saci_commerce_kit::clock::rfc3339_epoch(NOW as u64) });
    let item = Item::new(format!("CACC#{BUYER}"), "2026#1", &used).map_err(|e| e.to_string())?;
    let write = async |op| f.support.store.write(vec![op]).await;
    write(WriteOp::put(item)).await.map_err(|e| e.to_string())?;
    f.complain().await?;
    f.internal(
        "open_case",
        json!({
            "case_id": OTHER_CASE, "conversation_id": "cnv_01JF2X", "owner": { "account_id": BUYER },
            "kind": "complaint", "config_version": "c1", "context_version": "d1",
        }),
    )
    .await?;
    let mut report = divergence();
    report["order_id"] = json!("ord_01JCC9");
    f.internal(
        "evaluate",
        json!({
            "case_id": OTHER_CASE, "owner": { "account_id": BUYER }, "report": report, "steps": 1,
            "config_version": "c1", "context_version": "d1",
        }),
    )
    .await?;
    let (other, _) = f.support.load_case(OTHER_CASE).await.map_err(code)?;
    let offer = other
        .offers
        .iter()
        .find(|o| o.money_without_return())
        .ok_or("sem abatimento")?;

    // O segundo aceite leu a trava antes de o primeiro gravar.
    let stale = f.support.money_guard(&other).await.map_err(code)?;
    assert_eq!(f.accept("partial_refund", 1).await?.status, 200);
    let lost = write(stale.ok_or("sem trava")?).await;
    assert!(matches!(lost, Err(StoreError::Conflict)));

    // Ao repetir, conta de novo e a oferta não vale mais.
    let path = format!(
        "/v1/support/cases/{OTHER_CASE}/solutions/{}/accept",
        offer.id
    );
    let r = f.post(&path, 2, json!({ "version": offer.version })).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(json_of(&r)?["code"], "solution-changed");
    assert_eq!(f.world.calls("refund_sale").len(), 1);
    // Com o `orders` fora do ar, também não passa.
    let limit = f.support.money_limit_reached(&other).await.map_err(code)?;
    assert!(limit);
    Ok(())
}

/// Uma venda que já teve reposição ou abatimento não dá outra solução sozinha.
#[tokio::test]
async fn segunda_reclamacao_da_mesma_venda_vai_para_a_equipe() -> Test {
    for kind in ["replacement", "partial_refund"] {
        let f = fixture()?;
        f.complain().await?;
        assert_eq!(f.accept(kind, 1).await?.status, 200, "{kind}");
        let next = async |kind: &str, id: &str, report: Value| {
            f.internal(
                "open_case",
                json!({
                    "case_id": id, "conversation_id": "cnv_01JF2X",
                    "owner": { "account_id": BUYER }, "kind": kind,
                    "config_version": "c1", "context_version": "d1",
                }),
            )
            .await?;
            let mut report = report;
            report["order_id"] = json!(ORDER);
            f.internal(
                "evaluate",
                json!({
                    "case_id": id, "owner": { "account_id": BUYER }, "report": report, "steps": 1,
                    "config_version": "c1", "context_version": "d1",
                }),
            )
            .await
        };
        let again = next("complaint", "cas_01JF2X", divergence()).await?;
        assert_eq!(again["escalated"], true, "{kind}: {again}");
        assert_eq!(again["solutions"], json!([]), "{kind}");
        // Desistir no prazo continua valendo, menos com outra peça já enviada.
        let report = json!({ "kind": "withdrawal", "reason": "changed_mind" });
        let back = next("withdrawal", "cas_01JF2Y", report).await?;
        assert_eq!(back["escalated"], kind == "replacement", "{kind}: {back}");
    }
    Ok(())
}

/// A lista é só da conta da sessão, e o cursor de uma não serve à outra.
#[tokio::test]
async fn a_lista_e_so_da_conta_da_sessao() -> Test {
    let f = fixture()?;
    f.complain().await?;
    let path = "/v1/support/me/cases";
    let mine = json_of(&f.get(path).await)?;
    assert_eq!(mine["items"].as_array().map(Vec::len), Some(1));
    let other = f
        .http(Request::new("GET", path).with_auth(user_context("acc_OUTRA", 0, None)))
        .await;
    assert_eq!(json_of(&other)?["items"], json!([]));
    assert_eq!(f.http(Request::new("GET", path)).await.status, 401);
    Ok(())
}

/// As operações internas só existem por invocação direta: nem com o token de
/// quem comprou há caminho HTTP, e a função interna não lê um evento do gateway.
#[tokio::test]
async fn token_de_cliente_nao_chega_as_operacoes_internas() -> Test {
    let f = fixture()?;
    f.complain().await?;
    for op in ASSISTANT_OPS.iter().chain(&["case_parties"]) {
        for path in [
            format!("/internal/support/{op}"),
            format!("/v1/support/internal/{op}"),
            format!("/v1/support/{op}"),
            format!("/v1/support/cases/{CASE}/{op}"),
        ] {
            let r = f.post(&path, 9, json!({ "case_id": CASE })).await;
            assert!([404, 405].contains(&r.status), "{path}: {}", r.status);
        }
    }
    let gateway = json!({
        "resource": "/v1/support/{proxy+}", "httpMethod": "POST",
        "path": "/v1/support/cases", "headers": { "Authorization": "Bearer x" },
        "body": "{\"op\":\"open_case\",\"payload\":{}}",
    });
    assert!(serde_json::from_value::<InternalRequest>(gateway).is_err());
    Ok(())
}

/// Nenhum evento do atendimento leva conta, nome, relato, mensagem nem código.
#[tokio::test]
async fn eventos_sem_dado_pessoal() -> Test {
    let f = fixture()?;
    let opened = f.open("complaint").await?;
    f.evaluate(divergence()).await?;
    f.accept("return_refund", 1).await?;
    f.return_closed("received").await?;
    f.post(&format!("/v1/support/cases/{CASE}/reopen"), 2, json!({}))
        .await;
    let claim = opened["claim_code"].as_str().unwrap_or("sem código");
    let mut seen = 0;
    for kind in [
        "support.case.opened.v1",
        "support.case.updated.v1",
        "support.case.escalated.v1",
        "support.case.resolved.v1",
        "support.case.deadline_alert.v1",
    ] {
        for e in f.world.events(kind) {
            seen += 1;
            let text = e.to_string();
            for private in [BUYER, "Marina", "tigela", "Tigela", "azul", claim] {
                assert!(!text.contains(private), "{kind}: {text}");
            }
        }
    }
    assert!(seen >= 3, "só {seen} eventos");
    Ok(())
}
