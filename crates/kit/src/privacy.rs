//! Participação dos domínios na exclusão de conta (história 40).
//!
//! O `privacy-orchestrator` (saci-identity) publica três eventos, só com ids:
//!
//! | Evento | O domínio... |
//! | --- | --- |
//! | `identity.privacy.requested.v1` (tipo `delete`) | **suspende** o que é visível (vitrine fora do ar, anúncios pausados, marketing parado), sem apagar nada |
//! | `identity.privacy.cancelled.v1` | **desfaz** a suspensão (a conta foi reativada na janela de 72 h) |
//! | `identity.privacy.execute.v1` | **cumpre a trilha**: apaga, anonimiza ou guarda, e publica `<domínio>.privacy.fulfilled.v1` com as contagens |
//!
//! Cada domínio implementa [`PrivacyParticipant`]; [`PrivacyConsumer`] faz o
//! resto: deduplicação (a do [`crate::events::deliver`]), a ordem dos eventos
//! (um `cancelled` que chega depois do `execute` é ignorado; um `requested`
//! repetido depois do `execute` também) e a confirmação pelo *outbox*.
//!
//! A execução precisa ser **idempotente**: depois de uma restauração de backup,
//! o identity publica `execute` de novo (`replay_closures`), e o domínio apaga
//! outra vez o que voltou.
//!
//! Estado por pedido: `PRIVSTATE#<pedido>` / `<domínio>` = `suspended`,
//! `restored` ou `executed`.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::events::{ConsumeError, Consumer, Event, data, event};
use crate::store::{DocumentStore, Item, StoreExt, WriteOp};
use crate::{BoxFut, Problem};

/// Os eventos do identity que todo participante consome.
pub const PRIVACY_EVENTS: &[&str] = &[
    "identity.privacy.requested.v1",
    "identity.privacy.cancelled.v1",
    "identity.privacy.execute.v1",
];

/// O que o pedido diz da conta.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrivacySubject {
    /// Pedido (`prv_`).
    pub request_id: String,
    /// Conta.
    pub account_id: String,
    /// `export`, `delete` ou `correct` (só no `requested`).
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// Papéis da conta (`buyer`, `owner`, `member`).
    #[serde(default)]
    pub roles: Vec<String>,
    /// Vitrines de que a conta é responsável.
    #[serde(default)]
    pub storefront_ids: Vec<String>,
}

impl PrivacySubject {
    /// A conta é responsável por alguma vitrine.
    #[must_use]
    pub fn is_owner(&self) -> bool {
        self.roles.iter().any(|r| r == "owner") && !self.storefront_ids.is_empty()
    }
}

/// As contagens da trilha (vão no `fulfilled`, nunca o dado).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Itens apagados.
    pub erased: u64,
    /// Itens anonimizados.
    pub anonymized: u64,
    /// Itens guardados (pelo prazo legal).
    pub retained: u64,
}

impl Counts {
    /// Soma duas contagens.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            erased: self.erased + other.erased,
            anonymized: self.anonymized + other.anonymized,
            retained: self.retained + other.retained,
        }
    }
}

/// O que cada domínio faz na exclusão de conta.
pub trait PrivacyParticipant: Send + Sync + fmt::Debug {
    /// Nome do domínio (`sellers`): vira `sellers.privacy.fulfilled.v1`.
    fn domain(&self) -> &'static str;

    /// A tabela do domínio (estado por pedido e *outbox* do `fulfilled`).
    fn store(&self) -> &dyn DocumentStore;

    /// Na confirmação: suspende o que é visível, sem apagar. Padrão: nada.
    fn suspend<'a>(&'a self, _s: &'a PrivacySubject) -> BoxFut<'a, Result<(), Problem>> {
        Box::pin(async { Ok(()) })
    }

    /// Na reativação: desfaz a suspensão. Padrão: nada.
    fn restore<'a>(&'a self, _s: &'a PrivacySubject) -> BoxFut<'a, Result<(), Problem>> {
        Box::pin(async { Ok(()) })
    }

    /// Depois das 72 h: cumpre a trilha. Idempotente.
    fn execute<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<Counts, Problem>>;
}

/// O consumidor dos eventos de privacidade de um domínio.
#[derive(Debug)]
pub struct PrivacyConsumer<P: PrivacyParticipant>(pub P);

#[derive(Debug, Serialize, Deserialize)]
struct State {
    status: String,
}

fn state_key(request: &str) -> String {
    format!("PRIVSTATE#{request}")
}

impl<P: PrivacyParticipant> PrivacyConsumer<P> {
    async fn state(&self, s: &PrivacySubject) -> Result<Option<String>, Problem> {
        Ok(self
            .0
            .store()
            .load::<State>(&state_key(&s.request_id), self.0.domain())
            .await?
            .map(|(st, _)| st.status))
    }

    async fn set_state(
        &self,
        s: &PrivacySubject,
        status: &str,
        extra: Vec<WriteOp>,
    ) -> Result<(), Problem> {
        let mut ops = vec![WriteOp::put(Item::new(
            state_key(&s.request_id),
            self.0.domain(),
            &State {
                status: status.to_owned(),
            },
        )?)];
        ops.extend(extra);
        self.0.store().write(ops).await?;
        Ok(())
    }

    /// Trata um evento de privacidade (público para os testes de cada domínio).
    pub async fn on(&self, event_type: &str, s: &PrivacySubject) -> Result<(), Problem> {
        let state = self.state(s).await?;
        match event_type {
            "identity.privacy.requested.v1" => {
                // Só a exclusão suspende; e nada depois da execução.
                if s.kind.as_deref() != Some("delete") || state.as_deref() == Some("executed") {
                    return Ok(());
                }
                self.0.suspend(s).await?;
                self.set_state(s, "suspended", Vec::new()).await
            }
            "identity.privacy.cancelled.v1" => {
                if state.as_deref() == Some("executed") {
                    tracing::warn!(domain = self.0.domain(), request = %s.request_id, "reativação depois da execução ignorada");
                    return Ok(());
                }
                self.0.restore(s).await?;
                self.set_state(s, "restored", Vec::new()).await
            }
            "identity.privacy.execute.v1" => {
                let counts = self.0.execute(s).await?;
                let fulfilled = event(
                    self.0.domain(),
                    &format!("{}.privacy.fulfilled.v1", self.0.domain()),
                    &s.request_id,
                    &json!({
                        "request_id": s.request_id,
                        "erased": counts.erased,
                        "anonymized": counts.anonymized,
                        "retained": counts.retained,
                    }),
                )?;
                tracing::info!(domain = self.0.domain(), request = %s.request_id, erased = counts.erased, anonymized = counts.anonymized, retained = counts.retained, "parte da exclusão cumprida");
                self.set_state(s, "executed", vec![WriteOp::Publish(fulfilled)])
                    .await
            }
            _ => Ok(()),
        }
    }
}

impl<P: PrivacyParticipant> Consumer for PrivacyConsumer<P> {
    fn name(&self) -> &'static str {
        // Um nome por domínio: entra na chave de deduplicação.
        self.0.domain()
    }

    fn accepts(&self) -> &'static [&'static str] {
        PRIVACY_EVENTS
    }

    fn handle<'a>(&'a self, ev: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            let s: PrivacySubject = data(ev)?;
            self.on(&ev.event_type, &s)
                .await
                .map_err(ConsumeError::from)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use super::*;
    use crate::store::{EventSink, MemoryStore};

    #[derive(Debug)]
    struct Fake {
        store: Arc<MemoryStore>,
        log: Mutex<Vec<&'static str>>,
    }

    impl PrivacyParticipant for Fake {
        fn domain(&self) -> &'static str {
            "customers"
        }
        fn store(&self) -> &dyn DocumentStore {
            self.store.as_ref()
        }
        fn suspend<'a>(&'a self, _s: &'a PrivacySubject) -> BoxFut<'a, Result<(), Problem>> {
            Box::pin(async move {
                if let Ok(mut l) = self.log.lock() {
                    l.push("suspend");
                }
                Ok(())
            })
        }
        fn restore<'a>(&'a self, _s: &'a PrivacySubject) -> BoxFut<'a, Result<(), Problem>> {
            Box::pin(async move {
                if let Ok(mut l) = self.log.lock() {
                    l.push("restore");
                }
                Ok(())
            })
        }
        fn execute<'a>(&'a self, _s: &'a PrivacySubject) -> BoxFut<'a, Result<Counts, Problem>> {
            Box::pin(async move {
                if let Ok(mut l) = self.log.lock() {
                    l.push("execute");
                }
                Ok(Counts {
                    erased: 2,
                    ..Counts::default()
                })
            })
        }
    }

    #[derive(Debug, Default)]
    struct Sink(Mutex<Vec<Event>>);
    impl EventSink for Sink {
        fn publish(&self, events: Vec<Event>) {
            if let Ok(mut e) = self.0.lock() {
                e.extend(events);
            }
        }
    }

    fn subject() -> PrivacySubject {
        PrivacySubject {
            request_id: "prv_1".into(),
            account_id: "acc_1".into(),
            kind: Some("delete".into()),
            roles: vec!["buyer".into()],
            storefront_ids: vec![],
        }
    }

    #[tokio::test]
    async fn suspends_restores_executes_and_ignores_late_cancels() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        let sink = Arc::new(Sink::default());
        store.set_sink(sink.clone());
        let c = PrivacyConsumer(Fake {
            store,
            log: Mutex::new(Vec::new()),
        });
        let s = subject();
        for t in [
            "identity.privacy.requested.v1",
            "identity.privacy.cancelled.v1",
            "identity.privacy.requested.v1",
            "identity.privacy.execute.v1",
            "identity.privacy.cancelled.v1",
            "identity.privacy.requested.v1",
        ] {
            c.on(t, &s).await.map_err(|p| p.code)?;
        }
        let log = c.0.log.lock().map(|l| l.clone()).unwrap_or_default();
        assert_eq!(log, ["suspend", "restore", "suspend", "execute"]);
        let events = sink.0.lock().map(|e| e.clone()).unwrap_or_default();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "customers.privacy.fulfilled.v1");
        assert_eq!(events[0].data["erased"], 2);
        // Exportação não suspende.
        let export = PrivacySubject {
            request_id: "prv_2".into(),
            kind: Some("export".into()),
            ..subject()
        };
        c.on("identity.privacy.requested.v1", &export)
            .await
            .map_err(|p| p.code)?;
        assert_eq!(c.0.log.lock().map_or(0, |l| l.len()), 4);
        Ok(())
    }
}
