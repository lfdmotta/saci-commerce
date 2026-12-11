//! Avisos do pedido de personalização (história 08, S-27 a S-32).
//!
//! | Evento | Quem recebe | Link |
//! | --- | --- | --- |
//! | `orders.customization.requested.v1` | a equipe com `pedidos` da vitrine | `saci://painel/personalizacoes/{id}` |
//! | `orders.customization.answered.v1` | quem pediu, só com conta (P-14) | `saci://compras/personalizacoes/{id}` |
//! | `orders.customization.closed.v1` | o outro lado (`notify`), nos casos com texto: tempo esgotado, proposta recusada, desistência ou retirada | um dos dois |
//!
//! Os textos ficam em `texts/personalizacao.json`. A data sai no horário de
//! Brasília ("14 de dezembro, às 12h"), e o prazo em dias úteis.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

/// Título e corpo de um aviso.
#[derive(Debug, Clone, Deserialize)]
pub struct Text {
    /// Título.
    pub title: String,
    /// Corpo.
    pub body: String,
}

/// O arquivo de textos.
#[derive(Debug, Deserialize)]
pub struct Texts {
    /// Pedido novo, para a vitrine.
    pub requested: Text,
    /// Resposta, por decisão (\`approved\`, \`price\`, \`price_and_days\`,
    /// \`days_more\`, \`days_less\`, \`declined\`).
    pub answered: BTreeMap<String, Text>,
    /// Encerramento, por motivo. Motivo fora da lista não gera aviso.
    pub closed: BTreeMap<String, Text>,
    /// Os meses, por extenso.
    pub months: [String; 12],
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
        serde_json::from_str(include_str!("../texts/personalizacao.json"))
            .expect("texts/personalizacao.json")
    })
}

/// Horário de Brasília (sem horário de verão desde 2019).
const BRASILIA: UtcOffset = match UtcOffset::from_hms(-3, 0, 0) {
    Ok(o) => o,
    Err(_) => UtcOffset::UTC,
};

/// "14 de dezembro, às 12h" (ou "às 12h30"), em Brasília.
#[must_use]
pub fn limit_text(rfc3339: &str) -> Option<String> {
    let at = OffsetDateTime::parse(rfc3339, &Rfc3339)
        .ok()?
        .to_offset(BRASILIA);
    let month = &texts().months[usize::from(u8::from(at.month())) - 1];
    let hour = if at.minute() == 0 {
        format!("{}h", at.hour())
    } else {
        format!("{}h{:02}", at.hour(), at.minute())
    };
    Some(format!("{} de {month}, às {hour}", at.day()))
}

/// "1 dia útil" ou "N dias úteis".
#[must_use]
pub fn days_text(days: u64) -> String {
    if days == 1 {
        "1 dia útil".into()
    } else {
        format!("{days} dias úteis")
    }
}

/// Troca `{nome}` pelos valores.
#[must_use]
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    vars.iter().fold(template.to_owned(), |acc, (k, v)| {
        acc.replace(&format!("{{{k}}}"), v)
    })
}

/// O texto da resposta: a chave em [`Texts::answered`], conforme a decisão,
/// o que mudou e o sentido do novo prazo.
#[must_use]
pub fn answered_key(
    decision: &str,
    changed: Option<&str>,
    proposed: Option<u64>,
    estimated: Option<u64>,
) -> Option<&'static str> {
    match (decision, changed) {
        ("approved", _) => Some("approved"),
        ("declined", _) => Some("declined"),
        ("change_proposed", Some("price")) => Some("price"),
        ("change_proposed", Some("price_and_days")) => Some("price_and_days"),
        ("change_proposed", Some("days")) => match (proposed, estimated) {
            (Some(p), Some(e)) if p < e => Some("days_less"),
            (Some(_), Some(_)) => Some("days_more"),
            _ => None,
        },
        _ => None,
    }
}
