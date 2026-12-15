//! Os chamados na exportação de dados (história 41): `consumidor/atendimento`.
//!
//! Só os chamados em que a conversa com a Caipora transbordou para uma
//! vitrine (índice `ACC#<conta>`, da história 40), com o resumo da Caipora e
//! as mensagens como guardadas (os textos de quem compra já são mascarados).
//! As conversas com a Caipora não ficam guardadas e não entram (decisão R7).
//!
//! Os atendimentos (história 09) saem em `atendimentos`, com linha do tempo,
//! mensagens, comprovantes e fotos.

use saci_commerce_kit::export::{ExportContext, PrivacyExporter, redacted, sink_problem};
use saci_commerce_kit::store::{DocumentStore, StoreExt};
use saci_commerce_kit::{BoxFut, Problem};
use saci_export::{Section, SectionCount};
use serde_json::{Value, json};

use crate::Support;

impl Support {
    async fn export_tickets(&self, ctx: &ExportContext<'_>) -> Result<Vec<SectionCount>, Problem> {
        let mut w = ctx.writer(Section::BuyerSupport, "chamados", "saci-commerce/support");
        for item in self
            .store
            .query_all(format!("ACC#{}", ctx.subject.account_id), "TKT#".into())
            .await?
        {
            let pk = item.sk.clone();
            let mut ticket = Value::Null;
            let mut messages = Vec::new();
            for part in self.store.query_all(pk.clone(), String::new()).await? {
                if part.sk == "META" {
                    ticket = part.doc;
                } else if part.sk.starts_with("MSG#") {
                    messages.push(redacted(part.doc, &[]));
                }
            }
            if ticket.is_null() {
                continue;
            }
            let id = pk.trim_start_matches("TKT#").to_owned();
            w.push(
                id,
                json!({ "ticket": redacted(ticket, &[]), "messages": messages }),
            )
            .await
            .map_err(sink_problem)?;
        }
        Ok(vec![
            w.finish().await.map_err(sink_problem)?,
            self.export_cases(ctx).await?,
        ])
    }
}

impl PrivacyExporter for Support {
    fn domain(&self) -> &'static str {
        "support"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn sections(&self) -> &'static [Section] {
        &[Section::BuyerSupport]
    }

    fn export<'a>(
        &'a self,
        ctx: &'a ExportContext<'a>,
        _section: Section,
    ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>> {
        Box::pin(self.export_tickets(ctx))
    }
}

#[cfg(test)]
#[allow(unused_imports)]
mod tests {
    use std::sync::Arc;

    use saci_commerce_kit::clock::FixedClock;
    use saci_commerce_kit::export::run_in_memory;
    use saci_commerce_kit::internal::LocalInternal;
    use saci_commerce_kit::store::{DocumentStore, Item, MemoryStore, WriteOp};
    use saci_export::{FileResolver, MemorySink, ObjectRef, Section, SectionStatus};
    use serde_json::{Value, json};

    async fn put(store: &MemoryStore, pk: &str, sk: &str, doc: Value) -> Result<(), String> {
        store
            .write(vec![WriteOp::put(
                Item::new(pk, sk, &doc).map_err(|e| e.to_string())?,
            )])
            .await
            .map_err(|e| e.to_string())
    }

    use saci_commerce_kit::cursor::CursorSigner;

    use crate::Support;

    /// CA 14: só os chamados da conta, com o resumo e as mensagens.
    #[tokio::test]
    async fn tickets_go_with_summary_and_messages() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        put(&store, "ACC#acc_1", "TKT#tkt_1", json!({})).await?;
        put(&store, "TKT#tkt_1", "META", json!({ "id": "tkt_1", "protocol": "2026110300118", "handoff_summary": "Peça trincada.", "account_id": "acc_1" })).await?;
        put(
            &store,
            "TKT#tkt_1",
            "MSG#2026#m1",
            json!({ "author": "customer", "text": "Chegou trincada." }),
        )
        .await?;
        put(
            &store,
            "TKT#tkt_2",
            "META",
            json!({ "id": "tkt_2", "handoff_summary": "De outra pessoa." }),
        )
        .await?;
        let s = Support {
            store,
            internal: Arc::new(LocalInternal::new()),
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            cursors: CursorSigner::new(b"teste"),
            rules: Arc::new(crate::rules::RuleStore::embedded().map_err(|e| e.to_string())?),
        };
        let sink = Arc::new(MemorySink::new());
        let counts = run_in_memory(
            s,
            "acc_1",
            vec![Section::BuyerSupport],
            false,
            Vec::new(),
            sink.clone(),
        )
        .await
        .map_err(|p| p.code)?;
        assert_eq!(counts[0].records, 1);
        let data = &sink.envelopes()[0].items[0].data;
        assert_eq!(data["ticket"]["handoff_summary"], "Peça trincada.");
        assert_eq!(data["messages"][0]["text"], "Chegou trincada.");
        Ok(())
    }
}
