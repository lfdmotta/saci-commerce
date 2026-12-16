//! Avisos do pedido de personalização (tarefa 31).

use std::sync::{Arc, Mutex};

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::events::event;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
use saci_commerce_kit::store::{DocumentStore, Item, MemoryStore, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use saci_notifications_api::Notifications;
use serde_json::{Value, json};

use super::customization::{days_text, limit_text, texts};
use super::{Dispatcher, InlineQueue, LogSender, Push, PushQueue};

pub(crate) const STF: &str = "stf_01JC7Q";
pub(crate) const BUYER: &str = "acc_01JC8Z3K4Q";
pub(crate) const OWNER: &str = "acc_01DONA";
pub(crate) const CLERK: &str = "acc_01PEDIDOS";
const OTHER: &str = "acc_01FINANCAS";

#[derive(Debug, Default)]
pub(crate) struct Queue(pub(crate) Mutex<Vec<Push>>);

impl PushQueue for Queue {
    fn enqueue(&self, pushes: Vec<Push>) -> BoxFut<'_, Result<(), String>> {
        Box::pin(async move {
            self.0.lock().map_err(|e| e.to_string())?.extend(pushes);
            Ok(())
        })
    }
}

#[derive(Debug)]
pub(crate) struct Sellers;

impl InternalHandler for Sellers {
    fn call<'a>(&'a self, _op: &'a str, _body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async {
            reply(&json!({ "accounts": [
                { "account_id": OWNER, "role": "owner", "permissions": [] },
                { "account_id": CLERK, "role": "member", "permissions": ["pedidos"] },
                { "account_id": OTHER, "role": "member", "permissions": ["financeiro"] },
            ] }))
        })
    }
}

pub(crate) async fn dispatcher(
    queue: Arc<dyn PushQueue>,
) -> Result<(Dispatcher, Notifications), String> {
    let store = Arc::new(MemoryStore::new());
    for account in [BUYER, OWNER, CLERK, OTHER] {
        store
            .write(vec![WriteOp::put(
                Item::new(
                    format!("ACC#{account}"),
                    "DEV#ins_1",
                    &json!({ "installation_id": "ins_1", "platform": "android",
                             "push_token": format!("ExponentPushToken[{account}]"), "updated_at": "2026-12-01T00:00:00Z" }),
                )
                .map_err(|e| e.to_string())?,
            )])
            .await
            .map_err(|e| e.to_string())?;
    }
    let notifications = Notifications {
        store,
        clock: Arc::new(FixedClock::at(1_796_904_000)),
        hash_key: b"teste".to_vec(),
    };
    let local = Arc::new(LocalInternal::new());
    local.register("sellers", Arc::new(Sellers));
    Ok((
        Dispatcher {
            notifications: notifications.clone(),
            internal: local,
            queue,
        },
        notifications,
    ))
}

async fn run(kind: &str, data: &Value) -> Result<Vec<Push>, String> {
    let queue = Arc::new(Queue::default());
    let (d, _) = dispatcher(queue.clone()).await?;
    let e = event(
        "orders",
        &format!("orders.customization.{kind}.v1"),
        "cus_01JEX0",
        data,
    )
    .map_err(|p| p.code)?;
    d.dispatch(&e).await.map_err(|p| p.code)?;
    Ok(queue.0.lock().map_err(|e| e.to_string())?.clone())
}

fn base() -> Value {
    json!({ "customization_id": "cus_01JEX0", "listing_id": "lst_01JEX0PANO", "storefront_id": STF, "account_id": BUYER })
}

fn with(extra: &Value) -> Value {
    let mut v = base();
    if let (Some(m), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        m.extend(e.clone());
    }
    v
}

pub(crate) fn who(pushes: &[Push]) -> Vec<&str> {
    let mut a: Vec<&str> = pushes.iter().map(|p| p.account_id.as_str()).collect();
    a.sort_unstable();
    a
}

#[test]
fn textos_validos() {
    let t = texts();
    let all = std::iter::once(&t.requested)
        .chain(t.answered.values())
        .chain(t.closed.values());
    for text in all {
        for s in [&text.title, &text.body] {
            assert!(!s.contains('!'), "exclamação: {s}");
            assert!(
                s.chars().all(|c| (c as u32) < 0x2000),
                "emoji ou símbolo: {s}"
            );
            assert!(s.chars().count() <= 120, "longo demais: {s}");
        }
    }
    for k in [
        "approved",
        "price",
        "price_and_days",
        "days_more",
        "days_less",
        "declined",
    ] {
        assert!(t.answered.contains_key(k), "{k}");
    }
}

#[test]
fn data_no_horario_de_brasilia() {
    assert_eq!(
        limit_text("2026-12-16T15:00:00Z").as_deref(),
        Some("16 de dezembro, às 12h")
    );
    assert_eq!(
        limit_text("2026-12-16T15:30:00Z").as_deref(),
        Some("16 de dezembro, às 12h30")
    );
    // Vira o dia (e o ano) em Brasília.
    assert_eq!(
        limit_text("2027-01-01T02:00:00Z").as_deref(),
        Some("31 de dezembro, às 23h")
    );
    assert_eq!(
        limit_text("2027-03-05T03:00:00Z").as_deref(),
        Some("5 de março, às 0h")
    );
    assert_eq!(limit_text("ontem"), None);
    assert_eq!(days_text(1), "1 dia útil");
    assert_eq!(days_text(12), "12 dias úteis");
}

#[tokio::test]
async fn pedido_novo_vai_para_a_equipe_com_pedidos() -> Result<(), String> {
    let p = run(
        "requested",
        &with(&json!({ "status": "awaiting_artisan", "respond_by": "2026-12-13T14:00:00Z" })),
    )
    .await?;
    assert_eq!(who(&p), [OWNER, CLERK]);
    assert_eq!(p[0].title, "Pedido de personalização");
    assert_eq!(
        p[0].body,
        "Um cliente pediu uma peça personalizada. Responda até 13 de dezembro, às 11h"
    );
    assert_eq!(p[0].link, "saci://painel/personalizacoes/cus_01JEX0");
    Ok(())
}

#[tokio::test]
async fn so_o_prazo_mudou_texto_exato() -> Result<(), String> {
    let more = with(
        &json!({ "decision": "change_proposed", "changed": "days", "storefront_name": "Ateliê Barro Vivo",
        "proposed_days": 12, "estimated_days": 7, "respond_by": "2026-12-16T15:00:00Z" }),
    );
    let p = run("answered", &more).await?;
    assert_eq!(who(&p), [BUYER]);
    assert_eq!(
        p[0].title,
        "Ateliê Barro Vivo tem uma novidade sobre o seu pedido"
    );
    assert_eq!(
        p[0].body,
        "A sua peça precisa de mais tempo: 12 dias úteis. Veja e responda até 16 de dezembro, às 12h"
    );
    assert_eq!(p[0].link, "saci://compras/personalizacoes/cus_01JEX0");

    let mut less = more.clone();
    less["proposed_days"] = json!(4);
    let p = run("answered", &less).await?;
    assert_eq!(
        p[0].body,
        "A sua peça pode ficar pronta em 4 dias úteis. Veja e responda até 16 de dezembro, às 12h"
    );
    Ok(())
}

#[tokio::test]
async fn preco_ou_preco_e_prazo() -> Result<(), String> {
    for (changed, title) in [
        ("price", "O artesão propôs outro preço"),
        ("price_and_days", "O artesão propôs outro preço e prazo"),
    ] {
        let p = run("answered", &with(&json!({ "decision": "change_proposed", "changed": changed, "respond_by": "2026-12-16T15:00:00Z" }))).await?;
        assert_eq!(
            (p[0].title.as_str(), p[0].body.as_str()),
            (title, "Veja e responda até 16 de dezembro, às 12h")
        );
    }
    let p = run("answered", &with(&json!({ "decision": "declined" }))).await?;
    assert_eq!(p[0].title, "O artesão não pode fazer esta peça");
    Ok(())
}

#[tokio::test]
async fn sem_conta_ninguem_recebe() -> Result<(), String> {
    let mut d = with(&json!({ "decision": "approved", "respond_by": "2026-12-16T15:00:00Z" }));
    d.as_object_mut().ok_or("obj")?.remove("account_id");
    assert_eq!(run("answered", &d).await?, []);
    Ok(())
}

#[tokio::test]
async fn encerramento_avisa_o_outro_lado() -> Result<(), String> {
    let p = run(
        "closed",
        &with(&json!({ "reason": "customer_timeout", "notify": "storefront" })),
    )
    .await?;
    assert_eq!(who(&p), [OWNER, CLERK]);
    assert_eq!(p[0].title, "Pedido de personalização vencido");
    let p = run(
        "closed",
        &with(&json!({ "reason": "artisan_timeout", "notify": "customer" })),
    )
    .await?;
    assert_eq!(who(&p), [BUYER]);
    assert_eq!(p[0].title, "O artesão não respondeu a tempo");
    let p = run(
        "closed",
        &with(&json!({ "reason": "withdrawn", "notify": "customer" })),
    )
    .await?;
    assert_eq!(p[0].title, "O artesão retirou a proposta");
    // Sem texto (encerramento de conta ou vitrine) ou sem ninguém a avisar: nada.
    assert_eq!(
        run(
            "closed",
            &with(&json!({ "reason": "account_closed", "notify": "storefront" }))
        )
        .await?,
        []
    );
    assert_eq!(
        run(
            "closed",
            &with(&json!({ "reason": "customer_cancelled", "notify": "none" }))
        )
        .await?,
        []
    );
    Ok(())
}

#[tokio::test]
async fn pelo_log_sender() -> Result<(), String> {
    let (inner, notifications) = dispatcher(Arc::new(Queue::default())).await?;
    let d = Dispatcher {
        queue: Arc::new(InlineQueue {
            sender: Arc::new(LogSender),
            notifications,
        }),
        ..inner
    };
    let e = event(
        "orders",
        "orders.customization.answered.v1",
        "cus_01JEX0",
        &with(&json!({ "decision": "approved", "respond_by": "2026-12-16T15:00:00Z" })),
    )
    .map_err(|p| p.code)?;
    d.dispatch(&e).await.map_err(|p| p.code)
}
