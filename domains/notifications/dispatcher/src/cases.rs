//! Avisos do atendimento de quem compra (história 09, S-13, S-18 e S-19).
//!
//! | Evento | Quem recebe | Link |
//! | --- | --- | --- |
//! | `support.case.resolved.v1` | quem abriu, só com conta (P-9) | `saci://perfil/atendimentos/{id}` |
//! | `support.case.updated.v1`, `complaint_registered` | a equipe com `pedidos` da vitrine: motivo, valor, fotos e como contestar | `saci://painel/pedidos` |
//! | `support.case.updated.v1`, os demais | quem abriu, só com conta | `saci://perfil/atendimentos/{id}` |
//! | `orders.sale.due_soon.v1` | a equipe com `pedidos` da vitrine | `saci://painel/pedidos` |
//!
//! Os eventos não levam dado pessoal: o destinatário e o mínimo para o texto vêm
//! de `support.case_parties`. De quem comprou, a vitrine só vê o primeiro nome.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use saci_commerce_kit::Problem;
use saci_commerce_kit::events::{Event, data};
use saci_commerce_kit::internal;
use saci_commerce_kit::problem;
use saci_commerce_kit::types::Money;
use serde::Deserialize;
use serde_json::json;

use crate::customization::{Text, fill, limit_text};
use crate::{Dispatcher, Push};

/// O arquivo de textos.
#[derive(Debug, Deserialize)]
pub struct Texts {
    /// Atendimento encerrado, por desfecho.
    pub resolved: BTreeMap<String, Text>,
    /// Mudança no atendimento, para quem abriu.
    pub updated: BTreeMap<String, Text>,
    /// Reclamação registrada, para a vitrine.
    pub complaint: Text,
    /// Envio perto do prazo, para a vitrine.
    pub due_soon: Text,
    /// Os motivos, por extenso.
    pub reasons: BTreeMap<String, String>,
}

/// Os textos, lidos uma vez.
///
/// # Panics
/// Nunca: o arquivo é conferido pelo teste `textos_validos`.
#[must_use]
pub fn texts() -> &'static Texts {
    static TEXTS: OnceLock<Texts> = OnceLock::new();
    TEXTS.get_or_init(|| {
        #[allow(clippy::expect_used, reason = "arquivo embutido, conferido em teste")]
        serde_json::from_str(include_str!("../texts/atendimento.json"))
            .expect("texts/atendimento.json")
    })
}

/// A resposta de `support.case_parties`, no que os avisos usam.
#[derive(Debug, Deserialize)]
struct Parties {
    protocol: String,
    due_at: String,
    photo_count: u32,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    storefront_id: Option<String>,
    #[serde(default)]
    sale_number: Option<String>,
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    amount: Option<Money>,
}

/// "R$ 1.234,56".
#[must_use]
pub fn brl(cents: i64) -> String {
    let reais = (cents.unsigned_abs() / 100).to_string();
    let mut grouped = String::with_capacity(reais.len() + reais.len() / 3);
    for (i, digit) in reais.chars().enumerate() {
        if i > 0 && (reais.len() - i).is_multiple_of(3) {
            grouped.push('.');
        }
        grouped.push(digit);
    }
    format!("R$ {grouped},{:02}", cents.unsigned_abs() % 100)
}

/// "Valor: R$ 138,00. 2 fotos.", só com o que existe.
fn details(amount: Option<&Money>, photos: u32) -> String {
    let mut parts = Vec::new();
    if let Some(m) = amount {
        parts.push(format!("Valor: {}.", brl(m.amount)));
    }
    match photos {
        0 => {}
        1 => parts.push("1 foto.".to_owned()),
        n => parts.push(format!("{n} fotos.")),
    }
    parts.join(" ")
}

impl Dispatcher {
    async fn case_parties(&self, case_id: &str) -> Result<Parties, Problem> {
        internal::call(
            self.internal.as_ref(),
            "support",
            "case_parties",
            &json!({ "case_id": case_id }),
        )
        .await
    }

    async fn to_team(
        &self,
        storefront: &str,
        title: &str,
        body: &str,
    ) -> Result<Vec<Push>, Problem> {
        let mut pushes = Vec::new();
        for account in self.team(storefront, "pedidos").await? {
            pushes.extend(
                self.pushes_for(&account, "orders", title, body, "saci://painel/pedidos")
                    .await?,
            );
        }
        Ok(pushes)
    }

    /// `support.case.resolved.v1` e `support.case.updated.v1`.
    pub(crate) async fn case_pushes(&self, event: &Event) -> Result<Vec<Push>, Problem> {
        #[derive(Deserialize)]
        struct Data {
            case_id: String,
            #[serde(default)]
            change: Option<String>,
            #[serde(default)]
            outcome: Option<String>,
        }
        let e: Data = data(event).map_err(|e| problem::internal(&e))?;
        let t = texts();
        let complaint = e.change.as_deref() == Some("complaint_registered");
        let text = match (&e.change, &e.outcome) {
            (Some(_), _) if complaint => Some(&t.complaint),
            (Some(change), _) => t.updated.get(change),
            (_, Some(outcome)) => t.resolved.get(outcome),
            _ => None,
        };
        // Mudança que este serviço ainda não conhece não gera aviso nem erro.
        let Some(text) = text else {
            return Ok(Vec::new());
        };
        let p = self.case_parties(&e.case_id).await?;
        if complaint {
            let Some(storefront) = &p.storefront_id else {
                return Ok(Vec::new());
            };
            let reason = p.reason.as_deref().unwrap_or("other");
            let vars = [
                ("venda", p.sale_number.as_deref().unwrap_or_default()),
                ("nome", p.first_name.as_deref().unwrap_or("Cliente")),
                (
                    "motivo",
                    t.reasons.get(reason).map_or("outro motivo", String::as_str),
                ),
                ("detalhes", &details(p.amount.as_ref(), p.photo_count)),
            ];
            let body = fill(&text.body, &vars).replace("  ", " ");
            return self
                .to_team(storefront, fill(&text.title, &vars).trim_end(), &body)
                .await;
        }
        // Sem conta, ninguém recebe: a pessoa acompanha pelo protocolo (P-9).
        let Some(account) = &p.account_id else {
            return Ok(Vec::new());
        };
        let limit = limit_text(&p.due_at).unwrap_or_default();
        let vars = [
            ("protocolo", p.protocol.as_str()),
            ("limite", limit.as_str()),
        ];
        self.pushes_for(
            account,
            "orders",
            &fill(&text.title, &vars),
            &fill(&text.body, &vars),
            &format!("saci://perfil/atendimentos/{}", e.case_id),
        )
        .await
    }

    /// `orders.sale.due_soon.v1`.
    pub(crate) async fn due_soon_pushes(&self, event: &Event) -> Result<Vec<Push>, Problem> {
        #[derive(Deserialize)]
        struct Data {
            storefront_id: String,
            ship_by: String,
        }
        let e: Data = data(event).map_err(|e| problem::internal(&e))?;
        let text = &texts().due_soon;
        let limit = limit_text(&e.ship_by).unwrap_or_default();
        self.to_team(
            &e.storefront_id,
            &text.title,
            &fill(&text.body, &[("limite", limit.as_str())]),
        )
        .await
    }
}

#[cfg(test)]
#[path = "cases_tests.rs"]
mod tests;
