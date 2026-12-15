//! Testes dos chamados na exclusão de conta (história 40).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::LocalInternal;
use saci_commerce_kit::privacy::{PrivacyConsumer, PrivacySubject};
use saci_commerce_kit::store::{MemoryStore, StoreExt};
use serde_json::{Value, json};

use crate::privacy::{AntifraudRequest, AntifraudTicket, BlockersRequest, ERASED_CUSTOMER};
use crate::{MessageRecord, Support, TicketRecord, ticket_pk};

const BUYER: &str = "acc_01BUYER";

fn ticket(id: &str, with_order: bool) -> TicketRecord {
    TicketRecord {
        id: id.into(),
        protocol: format!("P-{id}"),
        storefront_id: "stf_01JC7Q".into(),
        subject: "Peça chegou quebrada".into(),
        status: "open".into(),
        opened_at: "2026-11-01T12:00:00Z".into(),
        updated_at: "2026-11-01T12:00:00Z".into(),
        customer: json!({ "first_name": "Marina", "city": "Fortaleza", "state": "CE" }),
        order: with_order.then(|| json!({ "id": "ord_1", "number": "1001" })),
        handoff_summary: "Resumo".into(),
        unread: 1,
        conversation_id: None,
        account_id: Some(BUYER.into()),
    }
}

fn message() -> MessageRecord {
    MessageRecord {
        id: "msg_1".into(),
        author: "customer".into(),
        author_name: Some("Marina".into()),
        text: "Chegou quebrada".into(),
        created_at: "2026-11-01T12:00:00Z".into(),
    }
}

async fn support() -> Result<Support, String> {
    let s = Support {
        store: Arc::new(MemoryStore::new()),
        internal: Arc::new(LocalInternal::new()),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        cursors: CursorSigner::new(b"teste"),
        rules: Arc::new(crate::rules::RuleStore::embedded().map_err(|e| e.to_string())?),
    };
    s.open(ticket("tkt_sale", true), vec![message()])
        .await
        .map_err(|p| p.code)?;
    s.open(ticket("tkt_free", false), vec![message()])
        .await
        .map_err(|p| p.code)?;
    Ok(s)
}

#[tokio::test]
async fn open_tickets_block_and_execution_masks_or_erases() -> Result<(), String> {
    let s = support().await?;
    let q: BlockersRequest =
        serde_json::from_value(json!({ "account_id": BUYER })).map_err(|e| e.to_string())?;
    let b = s.closure_blockers(q).await.map_err(|p| p.code)?;
    assert_eq!(b["blockers"][0]["code"], "ticket-open");
    assert_eq!(b["blockers"][0]["count"], 2);

    let c = PrivacyConsumer(s.clone());
    let subject = PrivacySubject {
        request_id: "prv_1".into(),
        account_id: BUYER.into(),
        kind: Some("delete".into()),
        ..PrivacySubject::default()
    };
    c.on("identity.privacy.execute.v1", &subject)
        .await
        .map_err(|p| p.code)?;
    let (kept, _) = s
        .store
        .load::<TicketRecord>(&ticket_pk("tkt_sale"), "META")
        .await
        .map_err(|e| e.to_string())?
        .ok_or("sem chamado")?;
    assert_eq!(kept.customer["first_name"], ERASED_CUSTOMER);
    assert!(kept.customer.get("city").is_none() && kept.account_id.is_none());
    let msgs = s
        .store
        .query_all(ticket_pk("tkt_sale"), "MSG#".into())
        .await
        .map_err(|e| e.to_string())?;
    assert!(msgs.iter().all(|m| m.doc["author_name"].is_null()));
    assert!(
        s.store
            .get(&ticket_pk("tkt_free"), "META")
            .await
            .map_err(|e| e.to_string())?
            .is_none(),
        "sem venda: apagado"
    );
    // Sem chamados da conta, nada bloqueia.
    let q: BlockersRequest =
        serde_json::from_value(json!({ "account_id": BUYER })).map_err(|e| e.to_string())?;
    assert_eq!(
        s.closure_blockers(q).await.map_err(|p| p.code)?["blockers"],
        json!([])
    );
    Ok(())
}

#[tokio::test]
async fn the_antifraud_ticket_is_idempotent_and_closes_on_decision() -> Result<(), String> {
    let s = support().await?;
    let ask = || -> Result<AntifraudRequest, String> {
        serde_json::from_value(json!({ "request_id": "prv_1", "account_id": BUYER, "decide_by": "2027-01-22T00:00:00Z" }))
            .map_err(|e| e.to_string())
    };
    let first = s.open_antifraud_ticket(ask()?).await.map_err(|p| p.code)?;
    let again = s.open_antifraud_ticket(ask()?).await.map_err(|p| p.code)?;
    assert_eq!(first["ticket_id"], again["ticket_id"]);
    let queue = s.antifraud_queue().await.map_err(|p| p.code)?;
    let items: Vec<AntifraudTicket> =
        serde_json::from_value(queue["items"].clone()).map_err(|e| e.to_string())?;
    assert_eq!(items.len(), 1);
    // O chamado não tem dado pessoal além da conta (o telefone é aberto no cofre pelo Painel).
    let raw: Value = serde_json::to_value(&items[0]).map_err(|e| e.to_string())?;
    assert!(raw.get("phone").is_none() && raw.get("name").is_none());

    let c = PrivacyConsumer(s.clone());
    let subject = PrivacySubject {
        request_id: "prv_1".into(),
        account_id: BUYER.into(),
        ..PrivacySubject::default()
    };
    c.on("identity.privacy.cancelled.v1", &subject)
        .await
        .map_err(|p| p.code)?;
    assert_eq!(
        s.antifraud_queue().await.map_err(|p| p.code)?["items"],
        json!([])
    );
    Ok(())
}
