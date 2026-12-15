//! As mensagens do atendimento (S-10 e S-15).
//!
//! O `assistant` só avisa que a conversa andou (`assistant.case.advanced.v1`). O
//! texto vem por `case_messages`, mascarado lá e mascarado de novo aqui. A chave
//! leva a data e o id da mensagem, então repetir a leitura não duplica nada, e
//! uma falha no meio recomeça do último ponto gravado.

use saci_commerce_kit::events::{ConsumeError, Consumer, Event, data};
use saci_commerce_kit::internal;
use saci_commerce_kit::store::{Item, StoreError, StoreExt, WriteOp};
use saci_commerce_kit::text::{redact, redact_address};
use saci_commerce_kit::{BoxFut, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::privacy::KEEP_SECS;
use super::record::{Author, Status, Trigger, case_pk};
use crate::Support;

/// Uma mensagem guardada (`MSG#<data>#<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseMessage {
    /// Id (`msg_`).
    pub id: String,
    /// `customer`, `caipora`, `team` ou `system`.
    pub author: Author,
    /// Primeiro nome, só da equipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    /// Texto mascarado.
    pub text: String,
    /// Quando.
    pub created_at: String,
    /// Configuração da Caipora que respondeu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_version: Option<String>,
    /// Diretivas da Caipora que respondeu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_version: Option<String>,
    /// Modelo que respondeu (auditoria; não sai na API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl CaseMessage {
    pub(crate) fn item(&self, case_id: &str) -> Result<Item, StoreError> {
        Item::new(
            case_pk(case_id),
            format!("MSG#{}#{}", self.created_at, self.id),
            self,
        )
    }

    /// A mensagem do contrato.
    pub(crate) fn public(&self) -> Value {
        let mut v = json!(self);
        if let Some(o) = v.as_object_mut() {
            o.remove("model");
        }
        v
    }
}

impl Support {
    /// As mensagens, em ordem. Com `after`, só as que vêm depois dela.
    pub(crate) async fn messages_of(
        &self,
        case_id: &str,
        after: Option<&str>,
    ) -> Result<Vec<CaseMessage>, Problem> {
        let items = self
            .store
            .query_all(case_pk(case_id), "MSG#".into())
            .await?;
        let mut all = items
            .iter()
            .map(Item::parse)
            .collect::<Result<Vec<CaseMessage>, StoreError>>()?;
        if let Some(at) = after.and_then(|id| all.iter().position(|m| m.id == id)) {
            all.drain(..=at);
        }
        Ok(all)
    }

    /// Lê o que falta da conversa e grava. Devolve quantas mensagens leu.
    ///
    /// # Errors
    /// A recusa do `assistant` ou do banco. O que já foi gravado fica, e a
    /// próxima leitura continua dali.
    pub(crate) async fn pull_messages(
        &self,
        case_id: &str,
        conversation_id: &str,
    ) -> Result<usize, Problem> {
        #[derive(Deserialize)]
        struct Batch {
            items: Vec<CaseMessage>,
            steps: u32,
            #[serde(default)]
            more: bool,
        }
        let mut read = 0;
        let (case, _) = self.load_case(case_id).await?;
        // Aviso atrasado de uma conversa anterior: lê do começo e não mexe no
        // ponto de leitura da atual. O que já estava gravado não duplica.
        let current = case.conversation_id.as_deref() == Some(conversation_id);
        let mut after = case.last_message.filter(|_| current);
        loop {
            let mut query = json!({ "conversation_id": conversation_id, "case_id": case_id });
            if let Some(after) = &after {
                query["after"] = json!(after);
            }
            let batch: Batch =
                internal::call(self.internal.as_ref(), "assistant", "case_messages", &query)
                    .await?;
            let expires = self.clock.epoch() + KEEP_SECS;
            for chunk in batch.items.chunks(50) {
                let ops = chunk
                    .iter()
                    .map(|m| {
                        let mut m = m.clone();
                        m.text = redact_address(&redact(&m.text));
                        Ok(WriteOp::put(m.item(case_id)?.expiring(expires)))
                    })
                    .collect::<Result<Vec<_>, StoreError>>()?;
                self.store.write(ops).await?;
            }
            read += batch.items.len();
            if let Some(last) = batch.items.last() {
                after = Some(last.id.clone());
            }
            self.change(case_id, |d| {
                if current {
                    d.case.last_message.clone_from(&after);
                }
                d.case.steps = d.case.steps.max(batch.steps);
                // Cinco etapas sem desfecho (S-17), mesmo que a Caipora não peça.
                if d.case.status == Status::Open && d.case.steps >= d.rules.max_steps {
                    d.escalate(
                        Trigger::MaxSteps,
                        Author::System,
                        "Passou para a equipe: muitas etapas sem desfecho.",
                    )?;
                }
                Ok(())
            })
            .await?;
            if !batch.more || batch.items.is_empty() {
                return Ok(read);
            }
        }
    }
}

/// Consumidor de `assistant.case.advanced.v1`.
#[derive(Debug, Clone)]
pub struct CaseConversations(pub Support);

impl Consumer for CaseConversations {
    fn name(&self) -> &'static str {
        "support-case-messages"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &["assistant.case.advanced.v1"]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Advanced {
                conversation_id: String,
                case_id: String,
            }
            let e: Advanced = data(event)?;
            let read = self
                .0
                .pull_messages(&e.case_id, &e.conversation_id)
                .await
                .map_err(ConsumeError::from)?;
            tracing::info!(case = %e.case_id, read, "mensagens do atendimento gravadas");
            Ok(())
        })
    }
}
