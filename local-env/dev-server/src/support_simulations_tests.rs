//! O atendimento com o servidor inteiro em processo: os pedidos de exemplo, o
//! relógio adiantado e as etapas da devolução.

use std::time::Duration;

use saci_commerce_kit::http::Request;
use saci_commerce_kit::internal::InternalClient;
use serde_json::{Value, json};

use crate::simulations::route;
use crate::wiring::{self, App};

type Res = Result<(), String>;

async fn app() -> Result<App, String> {
    let (app, mut worker) = wiring::build("http://localhost:8787")?;
    let seeds = worker.seeds.take().ok_or("sementes")?;
    tokio::spawn(worker.run());
    seeds.run().await?;
    super::create_examples(&app, None)
        .await
        .map_err(|p| p.code)?;
    Ok(app)
}

async fn dev(app: &App, method: &str, rest: &str, body: Value) -> Result<(u16, Value), String> {
    let mut req = Request::new(method, &format!("/dev/{rest}"));
    req.source_ip = Some("127.0.0.1".into());
    if !body.is_null() {
        req.body = body.to_string().into_bytes();
    }
    let path = rest.split('?').next().unwrap_or_default();
    let r = route(app, &req, path).await.ok_or("rota desconhecida")?;
    Ok((
        r.status,
        serde_json::from_str(&r.body).unwrap_or(Value::Null),
    ))
}

async fn support(app: &App, op: &str, body: Value) -> Result<Value, String> {
    app.internal
        .call("support", op, body)
        .await
        .map_err(|p| format!("{op}: {} {}", p.code, p.message.unwrap_or_default()))
}

fn buyer() -> Value {
    json!({ "account_id": crate::simulations::demo_account_ids()[0] })
}

fn order(app: &App, situation: &str) -> Result<String, String> {
    app.examples
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .find(|e| e.situation == situation)
        .map(|e| e.order_id.clone())
        .ok_or_else(|| format!("sem exemplo: {situation}"))
}

/// Abre um atendimento e avalia o relato sobre o pedido.
async fn evaluated(
    app: &App,
    situation: &str,
    kind: &str,
    reason: &str,
) -> Result<(String, Value), String> {
    let id = saci_ids::Id::new("cas").to_string();
    let order = order(app, situation)?;
    let versions = json!({ "config_version": "t", "context_version": "t" });
    let mut open = json!({
        "case_id": id, "conversation_id": saci_ids::Id::new("cnv").to_string(),
        "owner": buyer(), "kind": kind, "order_id": order,
    });
    let mut evaluate = json!({
        "case_id": id, "owner": buyer(), "steps": 1,
        "report": { "kind": kind, "reason": reason, "order_id": order, "description": "Relato de teste." },
    });
    for body in [&mut open, &mut evaluate] {
        body["config_version"] = versions["config_version"].clone();
        body["context_version"] = versions["context_version"].clone();
    }
    support(app, "open_case", open).await?;
    Ok((id, support(app, "evaluate", evaluate).await?))
}

fn offered(v: &Value) -> Vec<String> {
    v["solutions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["type"].as_str().map(str::to_owned))
        .collect()
}

/// Espera uma condição assíncrona do barramento (até 5 s).
async fn eventually<F, Fut>(what: &str, check: F) -> Res
where
    F: Fn() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..100 {
        if check().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!("não aconteceu: {what}"))
}

#[tokio::test]
async fn cada_situacao_de_exemplo_sobe_e_aparece_para_quem_comprou() -> Res {
    let app = app().await?;
    let (status, body) = dev(&app, "GET", "support/examples", Value::Null).await?;
    let items = body["items"].as_array().ok_or("itens")?;
    assert_eq!(
        (status, items.len()),
        (200, saci_orders_api::examples::situations().len())
    );
    for item in items {
        let mut query = buyer();
        query["order_id"] = item["order_id"].clone();
        query["limit"] = json!(1);
        let found = app
            .internal
            .call("orders", "support_orders", query)
            .await
            .map_err(|p| format!("{}: {}", item["situation"], p.code))?;
        assert_eq!(found["items"][0]["number"], item["number"]);
    }
    // Outra remessa não repete números.
    let (_, again) = dev(&app, "POST", "support/examples", Value::Null).await?;
    assert_ne!(again["items"][0]["number"], items[0]["number"]);
    Ok(())
}

#[tokio::test]
async fn o_prazo_de_arrependimento_muda_do_setimo_para_o_oitavo_dia() -> Res {
    let app = app().await?;
    for (situation, allowed) in [
        ("entregue-hoje", true),
        ("entregue-ha-7-dias", true),
        ("entregue-ha-8-dias", false),
    ] {
        let (_, v) = evaluated(&app, situation, "withdrawal", "changed_mind").await?;
        assert_eq!(!offered(&v).is_empty(), allowed, "{situation}: {v}");
    }
    Ok(())
}

#[tokio::test]
async fn adiantar_o_relogio_passa_por_50_80_e_vencimento() -> Res {
    let app = app().await?;
    let (id, _) = evaluated(&app, "entregue-hoje", "complaint", "other").await?;
    let marks = |app: &App| {
        let support = app.support_api.clone();
        let id = id.clone();
        async move {
            let (case, _) = support.load_case(&id).await.map_err(|p| p.code)?;
            serde_json::to_value(&case).map_err(|e| e.to_string())
        }
    };
    let before = marks(&app).await?;
    // O prazo legal comum é de 7 dias: 50% no 4º dia, 80% no 6º, vencido no 8º.
    let mut seen = Vec::new();
    for days in [4, 2, 2] {
        let (status, body) = dev(&app, "POST", "clock/advance", json!({ "days": days })).await?;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["cases"]["failed"], 0, "{body}");
        seen.push(marks(&app).await?["alerted"].clone());
    }
    assert_ne!(before["alerted"], seen[0], "50%: {seen:?}");
    assert_ne!(seen[0], seen[1], "80%: {seen:?}");
    assert_ne!(seen[1], seen[2], "vencido: {seen:?}");
    Ok(())
}

#[tokio::test]
async fn o_horario_da_equipe_muda_e_volta() -> Res {
    let app = app().await?;
    let (_, closed) = dev(
        &app,
        "POST",
        "support/service-hours",
        json!({ "closed_today": true }),
    )
    .await?;
    assert_eq!(closed["open_now"], false, "{closed}");
    let (_, open) = dev(
        &app,
        "POST",
        "support/service-hours",
        json!({ "from": "00:00", "to": "23:59" }),
    )
    .await?;
    assert_eq!(open["service_hours"]["from"], "00:00");
    let (_, back) = dev(&app, "POST", "support/service-hours", Value::Null).await?;
    assert_eq!(back["service_hours"]["from"], "08:00");
    let (status, _) = dev(
        &app,
        "POST",
        "support/service-hours",
        json!({ "from": "9h" }),
    )
    .await?;
    assert_eq!(status, 422);
    Ok(())
}

#[tokio::test]
async fn enviar_entregar_e_recusar_o_que_nao_cabe() -> Res {
    let app = app().await?;
    let paid = order(&app, "pago")?;
    let (status, _) = dev(&app, "POST", &format!("orders/{paid}/deliver"), Value::Null).await?;
    assert_eq!(status, 409);
    for step in ["ship", "deliver"] {
        let (status, body) =
            dev(&app, "POST", &format!("orders/{paid}/{step}"), Value::Null).await?;
        assert_eq!(
            (status, body["sales"].as_u64()),
            (200, Some(1)),
            "{step}: {body}"
        );
    }
    let (status, _) = dev(
        &app,
        "POST",
        &format!("orders/{paid}/return/posted"),
        Value::Null,
    )
    .await?;
    assert_eq!(status, 409);
    let (status, _) = dev(&app, "POST", "orders/ord_01JNADA/ship", Value::Null).await?;
    assert_eq!(status, 404);
    for body in [json!({}), json!({ "days": 400 }), json!({ "weeks": 1 })] {
        let (status, _) = dev(&app, "POST", "clock/advance", body.clone()).await?;
        assert_eq!(status, 422, "{body}");
    }
    Ok(())
}

/// Aceita a primeira solução que traz a peça de volta, pela rota pública.
async fn accept_return(app: &App, id: &str, v: &Value) -> Result<(), String> {
    use saci_commerce_kit::http::HttpService as _;
    let solution = v["solutions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["type"] == "return_refund")
        .ok_or_else(|| format!("sem devolução: {v}"))?;
    let path = format!(
        "/v1/support/cases/{id}/solutions/{}/accept",
        solution["id"].as_str().unwrap_or_default()
    );
    let mut req = Request::new("POST", &path)
        .with_header("idempotency-key", "0b6f2a51-6d0e-4f0a-9a53-3f6f6a1c9e01");
    req.auth = Some(saci_commerce_kit::auth::user_context(
        buyer()["account_id"].as_str().unwrap_or_default(),
        0,
        None,
    ));
    req.body = json!({ "version": solution["version"] })
        .to_string()
        .into_bytes();
    let r = app.support_api.handle(req).await;
    (r.status < 300)
        .then_some(())
        .ok_or_else(|| format!("aceite: {} {}", r.status, r.body))
}

#[tokio::test]
async fn a_etiqueta_vence_duas_vezes_e_a_devolucao_se_encerra() -> Res {
    let app = app().await?;
    let (id, v) = evaluated(&app, "entregue-hoje", "withdrawal", "changed_mind").await?;
    accept_return(&app, &id, &v).await?;
    let order = order(&app, "entregue-hoje")?;
    let path = format!("orders/{order}/return/expire");
    let (status, first) = dev(&app, "POST", &path, Value::Null).await?;
    assert_eq!(
        (status, first["return"]["status"].as_str()),
        (200, Some("awaiting_post")),
        "{first}"
    );
    let (_, second) = dev(&app, "POST", &path, Value::Null).await?;
    assert_eq!(second["return"]["outcome"], "dismissed", "{second}");
    let (status, _) = dev(&app, "POST", &path, Value::Null).await?;
    assert_eq!(status, 409);
    Ok(())
}

#[tokio::test]
async fn a_devolucao_postada_estorna_e_recebida_encerra() -> Res {
    let app = app().await?;
    let (id, v) = evaluated(&app, "entregue-ha-7-dias", "withdrawal", "changed_mind").await?;
    accept_return(&app, &id, &v).await?;
    let order = order(&app, "entregue-ha-7-dias")?;
    let state = || async {
        let sale = super::with_return(&app, &order).await;
        sale.ok()
            .and_then(|s| s.returns.last().and_then(|r| r.refund_status.clone()))
    };
    let (status, _) = dev(
        &app,
        "POST",
        &format!("orders/{order}/return/posted"),
        Value::Null,
    )
    .await?;
    assert_eq!(status, 200);
    eventually("estorno na postagem", || async {
        state().await.as_deref() == Some("completed")
    })
    .await?;
    dev(
        &app,
        "POST",
        &format!("orders/{order}/return/received"),
        Value::Null,
    )
    .await?;
    eventually("devolução encerrada", || async {
        super::with_return(&app, &order).await.is_err()
    })
    .await?;
    eventually("atendimento encerrado", || async {
        app.support_api
            .load_case(&id)
            .await
            .is_ok_and(|(c, _)| serde_json::to_value(c.status).is_ok_and(|s| s == "resolved"))
    })
    .await
}

/// As Lambdas não têm estas rotas (S-25): só este servidor atende `/dev/*`.
#[tokio::test]
async fn as_funcoes_da_nuvem_nao_conhecem_as_simulacoes() -> Res {
    let app = app().await?;
    for path in [
        "/dev/clock/advance",
        "/dev/support/examples",
        "/dev/support/sweep",
        "/dev/support/service-hours",
        "/dev/orders/ord_1/ship",
        "/dev/orders/ord_1/return/expire",
    ] {
        for (name, service) in [
            ("orders", &app.orders),
            ("support", &app.support),
            ("shipping", &app.shipping),
        ] {
            let r = service.handle(Request::new("POST", path)).await;
            assert!(matches!(r.status, 404 | 401), "{name} {path}: {}", r.status);
        }
        let mut far = Request::new("POST", path);
        far.source_ip = Some("192.168.0.12".into());
        let rest = path.trim_start_matches("/dev/");
        assert_eq!(
            route(&app, &far, rest).await.ok_or("rota")?.status,
            403,
            "{path}"
        );
    }
    Ok(())
}
