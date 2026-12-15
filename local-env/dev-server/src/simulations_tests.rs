//! Testes de integração das simulações: o servidor inteiro montado em
//! processo (`wiring::build`), com as sementes e o barramento rodando.

use std::time::Duration;

use saci_commerce_kit::business_days::Calendar;
use saci_commerce_kit::clock::{Clock, parse_date};
use saci_commerce_kit::http::{Request, Response};
use saci_commerce_kit::internal::InternalClient;
use serde_json::{Value, json};

use super::{DevClock, NOTICES_KEPT, Notices, demo_account_ids, route};
use crate::wiring::{self, App};

/// Peça das sementes que aceita personalização (`0001-launch-catalog.json`).
const TIGELAS: &str = "lst_01M6A6FT00T7A3XNBF6AV1RE3Q";

async fn app() -> Result<App, String> {
    let (app, mut worker) = wiring::build("http://localhost:8787")?;
    let seeds = worker.seeds.take();
    tokio::spawn(worker.run());
    if let Some(seeds) = seeds {
        seeds.run().await?;
    }
    for account in demo_account_ids() {
        super::ensure_virtual_device(&app, &account)
            .await
            .map_err(|p| p.code)?;
    }
    Ok(app)
}

fn local(method: &str, path_and_query: &str) -> Request {
    let mut req = Request::new(method, path_and_query);
    req.source_ip = Some("127.0.0.1".into());
    req
}

async fn call(app: &App, method: &str, rest: &str) -> Result<(u16, Value), String> {
    let path = rest.split('?').next().unwrap_or_default();
    let req = local(method, &format!("/dev/{rest}"));
    let response = route(app, &req, path)
        .await
        .ok_or_else(|| format!("{method} {rest}: não é simulação"))?;
    Ok((response.status, body(&response)))
}

fn body(response: &Response) -> Value {
    serde_json::from_str(&response.body).unwrap_or(Value::Null)
}

fn buyer() -> Result<String, String> {
    demo_account_ids()
        .into_iter()
        .next()
        .ok_or_else(|| "sem contas de exemplo".to_owned())
}

/// Cria um pedido de personalização como o `saci-assistant` cria.
async fn customization(app: &App, id: &str) -> Result<(), String> {
    app.internal
        .call(
            "orders",
            "create_customization",
            json!({
                "customization_id": id,
                "listing_id": TIGELAS,
                "rules_version": 1,
                "estimated_days": 15,
                "quantity": 1,
                "specification": {
                    "options": [{ "key": "cor-do-esmalte", "name": "Cor do esmalte", "value": "Azul", "changed": true }],
                    "instructions": []
                },
                "account_id": buyer()?,
            }),
        )
        .await
        .map(|_| ())
        .map_err(|p| format!("{} {}", p.code, p.message.unwrap_or_default()))
}

/// Espera o barramento entregar o aviso (até 3 s).
async fn notices_of(app: &App, account: &str) -> Vec<Value> {
    for _ in 0..60 {
        let items = app.notices.of(account);
        if !items.is_empty() {
            return items;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Vec::new()
}

#[test]
fn relogio_sem_data_e_o_do_sistema() -> Result<(), String> {
    let clock = DevClock::starting(None)?;
    assert_eq!(clock.offset_secs(), 0);
    assert_eq!(DevClock::starting(Some("  "))?.offset_secs(), 0);
    Ok(())
}

#[test]
fn relogio_comeca_na_data_pedida() -> Result<(), String> {
    let clock = DevClock::starting(Some("2026-12-24"))?;
    assert_eq!(Some(clock.today()), parse_date("2026-12-24"));
    assert_eq!(clock.offset_secs() % 86_400, 0, "desloca dias inteiros");
    Ok(())
}

#[test]
fn relogio_recusa_data_fora_do_formato() {
    for wrong in ["24/12/2026", "2026-13-01", "amanhã"] {
        assert!(DevClock::starting(Some(wrong)).is_err(), "{wrong}");
    }
}

#[test]
fn postagem_de_12_dias_uteis_a_partir_de_24_12_pula_o_natal() -> Result<(), String> {
    let clock = DevClock::starting(Some("2026-12-24"))?;
    let calendar = Calendar::anbima().map_err(|e| e.to_string())?;
    // O mesmo cálculo de `mark_paid`: produção (12) + 2 para embalar.
    let ship_by = calendar
        .add_to_instant(clock.now(), 12 + 2)
        .map_err(|e| e.to_string())?;
    // 28, 29, 30, 31/12 e 4 a 8, 11 a 15/01: o 25/12 e o 1º/01 não contam.
    assert_eq!(Some(ship_by.date()), parse_date("2027-01-15"));
    let christmas = parse_date("2026-12-25").ok_or("data")?;
    assert!(
        !calendar
            .is_business_day(christmas)
            .map_err(|e| e.to_string())?
    );
    Ok(())
}

#[test]
fn avisos_guardam_so_os_ultimos_e_um_por_aparelho() {
    use saci_notifications_dispatcher::Push;
    let notices = Notices::default();
    let push = |n: usize, installation: &str| Push {
        account_id: "acc_a".into(),
        installation_id: installation.into(),
        token: "ExponentPushToken[x]".into(),
        title: format!("Aviso {n}"),
        body: "Corpo".into(),
        link: "saci://compras".into(),
    };
    for n in 0..NOTICES_KEPT + 5 {
        notices.keep(&push(n, "a"));
        notices.keep(&push(n, "b"));
    }
    let items = notices.of("acc_a");
    assert_eq!(items.len(), NOTICES_KEPT);
    assert_eq!(items[0]["title"], format!("Aviso {}", NOTICES_KEPT + 4));
    assert_eq!(notices.of("acc_b"), Vec::<Value>::new());
    notices.clear();
    assert_eq!(notices.of("acc_a"), Vec::<Value>::new());
}

#[tokio::test]
async fn simulacoes_so_da_propria_maquina() -> Result<(), String> {
    let app = app().await?;
    let mut req = Request::new("POST", "/dev/orders/customizations/sweep");
    req.source_ip = Some("192.168.0.12".into());
    let response = route(&app, &req, "orders/customizations/sweep")
        .await
        .ok_or("rota")?;
    assert_eq!(response.status, 403);
    let mut ipv6 = local("POST", "/dev/orders/customizations/sweep");
    ipv6.source_ip = Some("::1".into());
    assert_eq!(
        route(&app, &ipv6, "orders/customizations/sweep")
            .await
            .ok_or("rota")?
            .status,
        200
    );
    // Rota que não é simulação segue para as outras rotas de desenvolvimento.
    assert!(
        route(&app, &local("GET", "/dev/health"), "health")
            .await
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn varredura_sem_pedido_vencido_nao_fecha_nada() -> Result<(), String> {
    let app = app().await?;
    customization(&app, "cus_01JSIMVARRE").await?;
    let (status, body) = call(&app, "POST", "orders/customizations/sweep").await?;
    assert_eq!((status, body["closed"].as_u64()), (200, Some(0)));
    Ok(())
}

#[tokio::test]
async fn vencer_o_pedido_fecha_apaga_e_avisa_quem_pediu() -> Result<(), String> {
    let app = app().await?;
    customization(&app, "cus_01JSIMVENCE").await?;
    let (status, body) = call(&app, "POST", "orders/customizations/cus_01JSIMVENCE/expire").await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["closed"], 1);
    assert_eq!(body["customization"]["status"], "closed");
    assert_eq!(body["customization"]["closed_reason"], "artisan_timeout");
    // O aviso a quem pediu chega pelo barramento ao aparelho virtual.
    let notices = notices_of(&app, &buyer()?).await;
    assert!(
        notices.iter().any(|n| n["link"]
            .as_str()
            .is_some_and(|l| l.ends_with("cus_01JSIMVENCE"))),
        "{notices:?}"
    );
    let (status, body) = call(&app, "GET", &format!("notifications?account={}", buyer()?)).await?;
    assert_eq!(status, 200);
    assert_ne!(
        body["items"].as_array().ok_or("itens")?,
        &Vec::<Value>::new()
    );
    // Fechado não vence de novo.
    let (status, _) = call(&app, "POST", "orders/customizations/cus_01JSIMVENCE/expire").await?;
    assert_eq!(status, 409);
    Ok(())
}

#[tokio::test]
async fn vencer_pedido_que_nao_existe_e_404() -> Result<(), String> {
    let app = app().await?;
    let (status, _) = call(&app, "POST", "orders/customizations/cus_01JNADA/expire").await?;
    assert_eq!(status, 404);
    Ok(())
}

#[tokio::test]
async fn avisos_pedem_a_conta() -> Result<(), String> {
    let app = app().await?;
    let (status, _) = call(&app, "GET", "notifications").await?;
    assert_eq!(status, 422);
    let (status, body) = call(&app, "GET", "notifications?account=acc_ninguem").await?;
    assert_eq!(
        (status, body["items"].as_array().map(Vec::len)),
        (200, Some(0))
    );
    Ok(())
}

#[tokio::test]
async fn pix_vence_no_sandbox() -> Result<(), String> {
    let app = app().await?;
    let (status, _) = call(&app, "POST", "orders/ord_01JSEMPIX/pix/expire").await?;
    assert_eq!(status, 404);
    app.internal
        .call(
            "payments",
            "charge",
            json!({ "order_id": "ord_01JPIX", "method": "pix", "amount": { "amount": 4800, "currency": "BRL" } }),
        )
        .await
        .map_err(|p| p.code)?;
    let (status, body) = call(&app, "POST", "orders/ord_01JPIX/pix/expire").await?;
    assert_eq!((status, body["expired"].as_bool()), (200, Some(true)));
    let charge = app
        .internal
        .call(
            "payments",
            "charge_status",
            json!({ "order_id": "ord_01JPIX" }),
        )
        .await
        .map_err(|p| p.code)?;
    assert_eq!(charge["status"], "expired");
    // Já vencido: nada muda.
    let (_, body) = call(&app, "POST", "orders/ord_01JPIX/pix/expire").await?;
    assert_eq!(body["expired"], false);
    Ok(())
}

#[tokio::test]
async fn reset_apaga_tudo_e_aplica_as_sementes_de_novo() -> Result<(), String> {
    let app = app().await?;
    customization(&app, "cus_01JSIMRESET").await?;
    call(&app, "POST", "orders/customizations/cus_01JSIMRESET/expire").await?;
    assert_ne!(notices_of(&app, &buyer()?).await, Vec::<Value>::new());

    let (status, body) = call(&app, "POST", "reset").await?;
    assert_eq!((status, body["reset"].as_bool()), (200, Some(true)));
    // Sem SACI_DEV_ASSISTANT_URL, a Caipora não está ligada.
    assert_eq!(body["assistant"], "off");
    assert!(
        app.orders_api
            .customization("cus_01JSIMRESET")
            .await
            .map_err(|p| p.code)?
            .is_none()
    );
    assert_eq!(app.notices.of(&buyer()?), Vec::<Value>::new());
    // As sementes voltaram: a peça existe e aceita pedido de novo.
    customization(&app, "cus_01JSIMRESET").await?;
    Ok(())
}

/// Tarefa 66 (S-42): os serviços das Lambdas (os mesmos montados aqui)
/// não atendem `/dev/*` (404, ou 401 antes da rota); as simulações só
/// existem neste servidor, e `expire_pix` só com a feature `simulations`.
#[tokio::test]
async fn funcoes_da_nuvem_respondem_404_em_dev() -> Result<(), String> {
    use saci_commerce_kit::http::HttpService;
    let app = app().await?;
    let services: [(&str, &std::sync::Arc<dyn HttpService>); 12] = [
        ("catalog", &app.catalog),
        ("search", &app.search),
        ("sellers", &app.sellers),
        ("customers", &app.customers),
        ("reviews", &app.reviews),
        ("shipping", &app.shipping),
        ("carrier_hooks", &app.carrier_hooks),
        ("media", &app.media),
        ("checkout", &app.checkout),
        ("orders", &app.orders),
        ("support", &app.support),
        ("notifications", &app.notifications),
    ];
    let paths = [
        ("POST", "/dev/orders/customizations/cus_01J/expire"),
        ("POST", "/dev/orders/customizations/sweep"),
        ("GET", "/dev/notifications?account=acc_1"),
        ("POST", "/dev/orders/ord_1/pix/expire"),
        ("POST", "/dev/reset"),
    ];
    for (name, service) in services {
        for (method, path) in paths {
            let response = service.handle(local(method, path)).await;
            // 404; os serviços que exigem sessão antes da rota recusam com 401.
            // Nunca 2xx: a rota não existe ali.
            assert!(
                matches!(response.status, 404 | 401),
                "{name}: {method} {path} -> {}",
                response.status
            );
        }
    }
    Ok(())
}
