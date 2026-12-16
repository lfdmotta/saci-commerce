//! Simulações do servidor de desenvolvimento para a personalização de compras
//! (história 08, S-38): o que na nuvem leva horas ou depende de outro sistema,
//! aqui se pede por uma rota.
//!
//! | Rota | O quê |
//! | --- | --- |
//! | `POST /dev/orders/customizations/{id}/expire` | Vence agora o prazo do pedido (72 h do artesão ou 120 h de quem pediu) e roda a varredura: o pedido fecha, a imagem é apagada e o outro lado é avisado |
//! | `POST /dev/orders/customizations/sweep` | Roda a varredura de 15 minutos agora |
//! | `GET /dev/notifications?account=<id>` | Os últimos avisos (até 200) que sairiam para a conta, do mais novo ao mais antigo |
//! | `POST /dev/orders/{id}/pix/expire` | Vence agora o Pix do pedido no sandbox (com `SACI_DEV_PAYMENTS_URL`, use a rota igual do `saci-payments-dev`) |
//! | `POST /dev/reset` | Apaga tudo e aplica as sementes de novo; com `SACI_DEV_ASSISTANT_URL`, chama o `POST /dev/reset` do `saci-assistant-dev` (conversas, rascunhos e imagens) |
//!
//! As do atendimento (história 09) ficam em `support_simulations.rs`.
//!
//! Todas só respondem a quem chama de `127.0.0.1` (ou `::1`), mesmo com
//! `SACI_DEV_BIND=0.0.0.0`.
//!
//! `SACI_DEV_TODAY=AAAA-MM-DD` fixa a data de partida do relógio de `orders` e
//! `checkout` ([`DevClock`]): o servidor começa nesse dia, na hora atual, e o
//! tempo corre dali. Serve para ver prazos em dias úteis perto de feriados
//! (com `2026-12-24`, 12 dias úteis pulam o Natal e o Ano-Novo).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use saci_commerce_kit::BoxFut;
use saci_commerce_kit::Problem;
use saci_commerce_kit::clock::{Clock, SystemClock, parse_date};
use saci_commerce_kit::http::{Request, Response};
use saci_commerce_kit::problem::{not_found, problem};
use saci_commerce_kit::store::{DocumentStore, Item, StoreExt, WriteOp};
use saci_notifications_dispatcher::{Delivery, Push, PushSender};
use serde_json::{Value, json};

use crate::wiring::App;

/// Avisos guardados para `GET /dev/notifications`.
pub(crate) const NOTICES_KEPT: usize = 200;

/// Id da instalação virtual que cada conta ganha no servidor local.
const VIRTUAL_INSTALLATION: &str = "saci-dev";

/// Relógio de `orders` e `checkout`: o do sistema mais um deslocamento fixo.
///
/// Sem `SACI_DEV_TODAY`, o deslocamento é zero e o relógio é o do sistema.
#[derive(Debug, Default)]
pub(crate) struct DevClock {
    offset_secs: AtomicI64,
}

impl DevClock {
    /// Relógio que começa em `today` (`AAAA-MM-DD`), na hora atual do sistema.
    ///
    /// # Errors
    /// Data em outro formato.
    pub(crate) fn starting(today: Option<&str>) -> Result<Self, String> {
        let clock = Self::default();
        if let Some(value) = today.map(str::trim).filter(|v| !v.is_empty()) {
            let date = parse_date(value)
                .ok_or_else(|| format!("SACI_DEV_TODAY inválida ({value}): use AAAA-MM-DD"))?;
            let days =
                i64::from(date.to_julian_day()) - i64::from(SystemClock.today().to_julian_day());
            clock.offset_secs.store(days * 86_400, Ordering::SeqCst);
        }
        Ok(clock)
    }

    /// Lê `SACI_DEV_TODAY`.
    ///
    /// # Errors
    /// Data em outro formato.
    pub(crate) fn from_env() -> Result<Self, String> {
        Self::starting(std::env::var("SACI_DEV_TODAY").ok().as_deref())
    }

    /// Adianta o relógio (`POST /dev/clock/advance`). Nunca volta.
    pub(crate) fn advance(&self, secs: i64) {
        self.offset_secs.fetch_add(secs.max(0), Ordering::SeqCst);
    }

    /// O deslocamento em relação ao sistema, em segundos.
    pub(crate) fn offset_secs(&self) -> i64 {
        self.offset_secs.load(Ordering::SeqCst)
    }
}

impl Clock for DevClock {
    fn now(&self) -> time::OffsetDateTime {
        SystemClock.now() + time::Duration::seconds(self.offset_secs())
    }
}

/// Um aviso que sairia para o aparelho.
#[derive(Debug, Clone)]
pub(crate) struct Notice {
    account_id: String,
    title: String,
    body: String,
    link: String,
    at: String,
}

/// O enviador do servidor local: registra no log (sem conteúdo pessoal) e
/// guarda os últimos [`NOTICES_KEPT`] avisos para `GET /dev/notifications`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Notices {
    kept: Arc<Mutex<VecDeque<Notice>>>,
}

impl Notices {
    /// Os avisos da conta, do mais novo ao mais antigo (um por aviso, não por aparelho).
    pub(crate) fn of(&self, account: &str) -> Vec<Value> {
        let kept = self.kept.lock().map(|k| k.clone()).unwrap_or_default();
        kept.iter()
            .rev()
            .filter(|n| n.account_id == account)
            .map(|n| json!({ "title": n.title, "body": n.body, "link": n.link, "at": n.at }))
            .collect()
    }

    /// Esquece tudo (`POST /dev/reset`).
    pub(crate) fn clear(&self) {
        if let Ok(mut kept) = self.kept.lock() {
            kept.clear();
        }
    }

    fn keep(&self, push: &Push) {
        let Ok(mut kept) = self.kept.lock() else {
            return;
        };
        // O mesmo aviso vai a cada aparelho da conta: guarda uma vez.
        let repeated = kept.iter().rev().take(8).any(|n| {
            n.account_id == push.account_id
                && n.title == push.title
                && n.link == push.link
                && n.body == push.body
        });
        if repeated {
            return;
        }
        if kept.len() == NOTICES_KEPT {
            kept.pop_front();
        }
        kept.push_back(Notice {
            account_id: push.account_id.clone(),
            title: push.title.clone(),
            body: push.body.clone(),
            link: push.link.clone(),
            at: saci_commerce_kit::clock::rfc3339(SystemClock.now()),
        });
    }
}

impl PushSender for Notices {
    fn send<'a>(&'a self, pushes: &'a [Push]) -> BoxFut<'a, Vec<Delivery>> {
        Box::pin(async move {
            for p in pushes {
                tracing::info!(title = %p.title, link = %p.link, "aviso push (sandbox)");
                self.keep(p);
            }
            vec![Delivery::Sent; pushes.len()]
        })
    }
}

/// As contas das sementes (`local-env/sandbox/demo-accounts.json`).
pub(crate) fn demo_account_ids() -> Vec<String> {
    let demo: Value =
        serde_json::from_str(include_str!("../../sandbox/demo-accounts.json")).unwrap_or_default();
    demo["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["id"].as_str().map(str::to_owned))
        .collect()
}

/// Dá à conta um aparelho virtual, para os avisos dela passarem pelo
/// enviador mesmo sem o app no celular (no site não há aparelho).
///
/// # Errors
/// Falha do armazenamento.
pub(crate) async fn ensure_virtual_device(app: &App, account: &str) -> Result<(), Problem> {
    let pk = format!("ACC#{account}");
    let sk = format!("DEV#{VIRTUAL_INSTALLATION}");
    if app
        .notifications_store
        .load::<Value>(&pk, &sk)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let device = json!({
        "installation_id": VIRTUAL_INSTALLATION,
        "platform": "web",
        "push_token": format!("ExponentPushToken[{VIRTUAL_INSTALLATION}-{account}]"),
        "updated_at": app.clock.rfc3339(),
    });
    app.notifications_store
        .write(vec![WriteOp::put(Item::new(pk, sk, &device)?)])
        .await?;
    Ok(())
}

/// Quem chama está na própria máquina?
fn from_this_machine(req: &Request) -> bool {
    req.source_ip
        .as_deref()
        .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback())
}

/// As rotas de simulação; `None` quando a rota não é uma delas.
pub(crate) async fn route(app: &App, req: &Request, rest: &str) -> Option<Response> {
    let parts: Vec<&str> = rest.split('/').collect();
    let known = match req.method.as_str() {
        "POST" => matches!(
            parts.as_slice(),
            ["orders", "customizations", _, "expire"]
                | ["orders", "customizations", "sweep"]
                | ["orders", _, "pix", "expire"]
                | ["reset"]
        ),
        "GET" => parts.as_slice() == ["notifications"],
        _ => false,
    } || crate::support_simulations::knows(&req.method, &parts);
    if !known {
        return None;
    }
    if !from_this_machine(req) {
        return Some(Response::problem(
            problem("forbidden").with_message("Simulações só de 127.0.0.1."),
        ));
    }
    let result = match (req.method.as_str(), parts.as_slice()) {
        ("POST", ["orders", "customizations", "sweep"]) => sweep(app).await,
        ("POST", ["orders", "customizations", id, "expire"]) => expire_customization(app, id).await,
        ("GET", ["notifications"]) => notifications(app, req),
        ("POST", ["orders", order, "pix", "expire"]) => expire_pix(app, order).await,
        ("POST", ["reset"]) => reset(app).await,
        _ => crate::support_simulations::run(app, req, &parts).await,
    };
    Some(result.map_or_else(Response::problem, |v| Response::ok(&v)))
}

async fn sweep(app: &App) -> Result<Value, Problem> {
    let closed = app.orders_api.sweep_customizations().await?;
    Ok(json!({ "closed": closed }))
}

/// Põe o prazo do pedido em "agora" e roda a varredura.
async fn expire_customization(app: &App, id: &str) -> Result<Value, Problem> {
    let orders = &app.orders_api;
    let (mut record, version) = orders.customization(id).await?.ok_or_else(not_found)?;
    if !record.is_open() || record.status == "ordered" {
        return Err(problem("invalid-state")
            .with_message("O pedido não tem prazo correndo (já fechou ou já foi comprado)."));
    }
    record.expires_at = orders.clock.rfc3339();
    let ops = orders.customization_writes(&record, Some(version))?;
    orders.store.write(ops).await?;
    let closed = orders.sweep_customizations().await?;
    let (after, _) = orders.customization(id).await?.ok_or_else(not_found)?;
    Ok(json!({
        "closed": closed,
        "customization": { "id": after.id, "status": after.status, "closed_reason": after.closed_reason },
    }))
}

fn notifications(app: &App, req: &Request) -> Result<Value, Problem> {
    let account = req
        .query("account")
        .filter(|a| !a.is_empty())
        .ok_or_else(|| saci_commerce_kit::problem::invalid("account", "Informe a conta."))?;
    Ok(json!({ "items": app.notices.of(account) }))
}

async fn expire_pix(app: &App, order: &str) -> Result<Value, Problem> {
    if app.payments_bridge.is_some() {
        return Err(problem("conflict").with_message(
            "Com SACI_DEV_PAYMENTS_URL, o Pix é do saci-payments-dev: use POST /dev/orders/{id}/pix/expire de lá.",
        ));
    }
    let expired = app.sandbox.expire_pix(order).await?;
    Ok(json!({ "expired": expired }))
}

/// Apaga os armazenamentos em memória e aplica as sementes de novo.
async fn reset(app: &App) -> Result<Value, Problem> {
    for store in &app.memory_stores {
        store.clear();
    }
    for objects in &app.memory_objects {
        objects.clear();
    }
    app.notices.clear();
    app.seeds
        .run()
        .await
        .map_err(|e| saci_commerce_kit::problem::internal(&e))?;
    for account in demo_account_ids() {
        ensure_virtual_device(app, &account).await?;
    }
    crate::support_simulations::create_examples(app, None).await?;
    // A Caipora recomeça junto (S-41): sem conversas nem rascunhos com `cus_` antigos.
    let assistant = match &app.assistant {
        None => "off",
        Some(a) => match a.bridge.post_json("/dev/reset", b"{}").await {
            Ok(status) if status < 300 => "reset",
            Ok(status) => {
                tracing::warn!(status, "saci-assistant-dev não recomeçou");
                "failed"
            }
            Err(e) => {
                tracing::warn!(error = %e, "saci-assistant-dev não respondeu ao reset");
                "failed"
            }
        },
    };
    Ok(json!({ "reset": true, "assistant": assistant }))
}

#[cfg(test)]
#[path = "simulations_tests.rs"]
mod tests;
