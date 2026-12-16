//! Os chamados na exclusão de conta (história 40).
//!
//! | Operação ou evento | O que faz |
//! | --- | --- |
//! | `closure_blockers` | Chamados e atendimentos abertos de quem compra (índices `ACC#` e `CACC#<conta>`) e, das vitrines informadas, os chamados abertos da vitrine (`ticket-open`) |
//! | `open_antifraud_ticket` | Chamado interno na fila antifraude, para a reativação de uma vitrine (D10). Só a referência do pedido de exclusão e o prazo; sem vitrine e sem dado pessoal. Idempotente pelo pedido |
//! | `antifraud_queue` | A fila aberta, para o Painel de Controle (pendência P3) |
//! | `cancelled` / `execute` | Fecha o chamado antifraude do pedido, se houver |
//! | `execute` | Chamados ligados a venda: o nome vira "Cliente excluído" e as mensagens perdem o autor; os sem venda são apagados. Os atendimentos (história 09) seguem a mesma regra ([`crate::cases`]) |
//!
//! Tabela (além do que está em `lib.rs`):
//!
//! | `pk` | `sk` | Documento |
//! | --- | --- | --- |
//! | `ACC#<conta>` | `TKT#<chamado>` | chamados de quem compra |
//! | `ANTIFRAUD` | `<chamado>` | [`AntifraudTicket`] |
//! | `AFREQ#<pedido>` | `META` | o chamado antifraude de um pedido |

use saci_commerce_kit::privacy::{Counts, PrivacyParticipant, PrivacySubject};
use saci_commerce_kit::store::{DocumentStore, Item, StoreExt, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{MessageRecord, Support, TicketRecord, ticket_pk};

/// Nome que fica no lugar de quem compra.
pub const ERASED_CUSTOMER: &str = "Cliente excluído";

/// Um chamado da fila antifraude.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntifraudTicket {
    /// Id (`tkt_`).
    pub ticket_id: String,
    /// Pedido de exclusão (`prv_`).
    pub request_id: String,
    /// Conta (para o Painel abrir o telefone no cofre na hora do atendimento).
    pub account_id: String,
    /// Prazo da equipe (5 dias úteis).
    pub decide_by: String,
    /// `open` ou `closed`.
    pub status: String,
    /// Abertura.
    pub opened_at: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct BlockersRequest {
    account_id: String,
    #[serde(default)]
    storefront_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AntifraudRequest {
    request_id: String,
    account_id: String,
    decide_by: String,
}

pub(crate) fn account_key(account: &str) -> String {
    format!("ACC#{account}")
}

impl Support {
    pub(crate) async fn closure_blockers(&self, q: BlockersRequest) -> Result<Value, Problem> {
        let mut blockers = Vec::new();
        let mut open = 0;
        let mut first: Option<String> = None;
        for item in self
            .store
            .query_all(account_key(&q.account_id), "TKT#".into())
            .await?
        {
            let id = item.sk.trim_start_matches("TKT#");
            if let Some((t, _)) = self
                .store
                .load::<TicketRecord>(&ticket_pk(id), "META")
                .await?
                && t.status != "resolved"
            {
                open += 1;
                first.get_or_insert(t.protocol);
            }
        }
        let (cases, protocol) = self.open_cases(&q.account_id).await?;
        open += cases;
        if first.is_none() {
            first = protocol;
        }
        for stf in &q.storefront_ids {
            for item in self
                .store
                .query_all(format!("STF#{stf}"), "TKT#".into())
                .await?
            {
                if item.doc["status"] != "resolved" {
                    open += 1;
                    first.get_or_insert(item.sk.trim_start_matches("TKT#").to_owned());
                }
            }
        }
        if open > 0 {
            blockers.push(
                json!({ "domain": "support", "code": "ticket-open", "count": open, "ref": first }),
            );
        }
        Ok(json!({ "blockers": blockers }))
    }

    pub(crate) async fn open_antifraud_ticket(
        &self,
        q: AntifraudRequest,
    ) -> Result<Value, Problem> {
        if let Some((existing, _)) = self
            .store
            .load::<Value>(&format!("AFREQ#{}", q.request_id), "META")
            .await?
        {
            return Ok(json!({ "ticket_id": existing["ticket_id"], "queue": "antifraud" }));
        }
        let ticket = AntifraudTicket {
            ticket_id: saci_ids::Id::new(saci_ids::prefix::TICKET).to_string(),
            request_id: q.request_id.clone(),
            account_id: q.account_id,
            decide_by: q.decide_by,
            status: "open".into(),
            opened_at: self.clock.rfc3339(),
        };
        self.store
            .write(vec![
                WriteOp::create(Item::new(
                    format!("AFREQ#{}", q.request_id),
                    "META",
                    &json!({ "ticket_id": ticket.ticket_id }),
                )?),
                WriteOp::put(Item::new("ANTIFRAUD", &ticket.ticket_id, &ticket)?),
            ])
            .await?;
        tracing::info!(target: "audit", ticket = %ticket.ticket_id, request = %ticket.request_id, "chamado antifraude aberto");
        Ok(json!({ "ticket_id": ticket.ticket_id, "queue": "antifraud" }))
    }

    pub(crate) async fn antifraud_queue(&self) -> Result<Value, Problem> {
        let items: Vec<AntifraudTicket> = self
            .store
            .query_all("ANTIFRAUD".into(), String::new())
            .await?
            .iter()
            .filter_map(|i| i.parse::<AntifraudTicket>().ok())
            .filter(|t| t.status == "open")
            .collect();
        Ok(json!({ "items": items }))
    }

    async fn close_antifraud(&self, request: &str) -> Result<(), Problem> {
        let Some((link, _)) = self
            .store
            .load::<Value>(&format!("AFREQ#{request}"), "META")
            .await?
        else {
            return Ok(());
        };
        let id = link["ticket_id"].as_str().unwrap_or_default();
        if let Some((mut t, version)) = self.store.load::<AntifraudTicket>("ANTIFRAUD", id).await?
            && t.status == "open"
        {
            t.status = "closed".into();
            self.store
                .write(vec![WriteOp::replace(
                    Item::new("ANTIFRAUD", id, &t)?,
                    version,
                )])
                .await?;
        }
        Ok(())
    }

    async fn erase_customer_tickets(&self, account: &str) -> Result<Counts, Problem> {
        let mut counts = Counts::default();
        for item in self
            .store
            .query_all(account_key(account), "TKT#".into())
            .await?
        {
            let id = item.sk.trim_start_matches("TKT#").to_owned();
            let mut ops = vec![WriteOp::delete(item.pk.clone(), item.sk.clone())];
            if let Some((mut t, version)) = self
                .store
                .load::<TicketRecord>(&ticket_pk(&id), "META")
                .await?
            {
                let messages = self.store.query_all(ticket_pk(&id), "MSG#".into()).await?;
                if t.order.is_some() {
                    // Ligado a venda: fica pelo prazo do consumidor, sem o nome.
                    t.customer = json!({ "first_name": ERASED_CUSTOMER });
                    t.account_id = None;
                    ops.push(WriteOp::replace(
                        Item::new(ticket_pk(&id), "META", &t)?,
                        version,
                    ));
                    for m in messages {
                        let mut msg: MessageRecord = m.parse()?;
                        if msg.author == "customer" {
                            msg.author_name = None;
                            ops.push(WriteOp::put(Item::new(m.pk, m.sk, &msg)?));
                        }
                    }
                    counts.anonymized += 1;
                } else {
                    for m in messages {
                        ops.push(WriteOp::delete(m.pk, m.sk));
                    }
                    ops.push(WriteOp::delete(ticket_pk(&id), "META"));
                    ops.push(WriteOp::delete(format!("PROTO#{}", t.protocol), "META"));
                    ops.push(WriteOp::delete(
                        format!("STF#{}", t.storefront_id),
                        format!("TKT#{id}"),
                    ));
                    counts.erased += 1;
                }
            }
            self.store.write(ops).await?;
        }
        Ok(counts)
    }
}

impl PrivacyParticipant for Support {
    fn domain(&self) -> &'static str {
        "support"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn restore<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<(), Problem>> {
        Box::pin(async move { self.close_antifraud(&s.request_id).await })
    }

    fn execute<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<Counts, Problem>> {
        Box::pin(async move {
            self.close_antifraud(&s.request_id).await?;
            // Os chamados da vitrine encerrada ficam com a vitrine (prazo do consumidor).
            let mut counts = self.erase_customer_tickets(&s.account_id).await?;
            let cases = self.erase_cases(&s.account_id).await?;
            counts.erased += cases.erased;
            counts.anonymized += cases.anonymized;
            Ok(counts)
        })
    }
}

#[cfg(test)]
#[path = "privacy_tests.rs"]
mod tests;
