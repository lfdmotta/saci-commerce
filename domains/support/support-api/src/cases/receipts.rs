//! Comprovantes e histórico (S-8 e S-9), em JSON ou PDF.
//!
//! O comprovante nasce na transação do registro ([`super::draft::Draft::receipt`])
//! e não muda: uma decisão nova gera outro.

use saci_commerce_kit::Problem;
use saci_commerce_kit::business_days::BRASILIA;
use saci_commerce_kit::clock::rfc3339;
use saci_commerce_kit::http::Response;
use saci_commerce_kit::pdf::pdf;
use saci_commerce_kit::problem::not_found;
use saci_commerce_kit::store::{Item, StoreError, StoreExt};
use saci_commerce_kit::types::Money;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::draft::{TimelineEvent, hour, moment};
use super::messages::CaseMessage;
use super::record::{CaseItem, CaseRecord, ReceiptKind, Status, case_pk};
use crate::Support;
use crate::rules::Rules;

/// Um comprovante (`RCP#<n>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// O número neste atendimento.
    pub number: u32,
    /// O que registra.
    pub kind: ReceiptKind,
    /// Protocolo.
    pub protocol: String,
    /// Emissão.
    pub issued_at: String,
    /// Emissão no horário de Brasília, por extenso.
    pub issued_at_text: String,
    /// Pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_number: Option<String>,
    /// Vitrine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storefront_name: Option<String>,
    /// Peças.
    pub items: Vec<CaseItem>,
    /// O que aconteceu.
    pub summary: String,
    /// Solução.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution: Option<String>,
    /// Valor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<Money>,
    /// Observações.
    pub notes: Vec<String>,
    /// Regras em uso.
    pub rules_version: String,
}

/// R$ 1.234,56.
pub(crate) fn brl(amount: i64) -> String {
    let (reais, cents) = (amount / 100, amount % 100);
    let digits = reais.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 6);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    format!("R$ {out},{cents:02}")
}

/// "15/12/2026, às 10h06 (horário de Brasília)".
fn local_text(at: OffsetDateTime) -> String {
    let local = at.to_offset(BRASILIA);
    format!(
        "{:02}/{:02}/{}, às {} (horário de Brasília)",
        local.day(),
        u8::from(local.month()),
        local.year(),
        hour(local)
    )
}

impl Receipt {
    /// Monta o comprovante do registro como está.
    pub(crate) fn issue(
        case: &CaseRecord,
        rules: &Rules,
        kind: ReceiptKind,
        number: u32,
        now: OffsetDateTime,
    ) -> Self {
        let reason = case
            .reason
            .map_or("", |r| rules.reason(r.as_str()))
            .to_owned();
        let accepted = case.solution.as_ref().filter(|_| {
            matches!(
                kind,
                ReceiptKind::Cancellation | ReceiptKind::Withdrawal | ReceiptKind::Solution
            )
        });
        let summary = match kind {
            ReceiptKind::Cancellation => "Cancelamento da compra antes do envio.".to_owned(),
            ReceiptKind::Withdrawal => "Desistência da compra, com devolução das peças.".to_owned(),
            ReceiptKind::Complaint => format!("Reclamação registrada: {reason}."),
            ReceiptKind::Billing => "Cobrança indevida registrada.".to_owned(),
            ReceiptKind::Solution => format!("Solução aceita para: {reason}."),
        };
        let mut notes = Vec::new();
        if kind == ReceiptKind::Cancellation {
            notes.push(rules.text("cancellation_receipt", &[]));
        }
        match accepted {
            Some(s) => {
                notes.push(s.offer.description.clone());
                notes.push(s.offer.deadline_text.clone());
            }
            None => notes.push(format!("A resposta chega até {}.", moment(&case.due_at))),
        }
        Self {
            number,
            kind,
            protocol: case.protocol.clone(),
            issued_at: rfc3339(now),
            issued_at_text: local_text(now),
            order_number: case.order_number.clone(),
            storefront_name: case.storefront_name.clone(),
            items: case.items.clone(),
            summary,
            solution: accepted.map(|s| s.offer.title.clone()),
            amount: accepted.and_then(|s| s.offer.amount.clone()),
            notes,
            rules_version: rules.version.clone(),
        }
    }

    fn lines(&self) -> Vec<String> {
        let mut out = vec![
            format!("Comprovante {}", self.number),
            self.summary.clone(),
            String::new(),
            format!("Protocolo: {}", self.protocol),
            format!("Data: {}", self.issued_at_text),
        ];
        if let Some(n) = &self.order_number {
            out.push(format!("Pedido: {n}"));
        }
        if let Some(n) = &self.storefront_name {
            out.push(format!("Vitrine: {n}"));
        }
        for i in &self.items {
            out.push(format!("Peça: {} ({})", i.title, i.quantity));
        }
        if let Some(s) = &self.solution {
            out.push(format!("Solução: {s}"));
        }
        if let Some(a) = &self.amount {
            out.push(format!("Valor: {}", brl(a.amount)));
        }
        out.push(String::new());
        out.extend(self.notes.iter().cloned());
        out.push(format!("Regras: {}", self.rules_version));
        out
    }
}

/// O nome de uma situação para quem comprou.
fn status_name(s: Status) -> &'static str {
    match s {
        Status::Open => "Em atendimento com a Caipora",
        Status::Proposed => "Solução oferecida",
        Status::Executing => "Solução em andamento",
        Status::Escalated => "Esperando a equipe",
        Status::InService => "Com a equipe",
        Status::WaitingCustomer => "Esperando a sua resposta",
        Status::Resolved => "Encerrado",
    }
}

/// O arquivo em PDF, para baixar.
pub(crate) fn pdf_response(name: &str, lines: &[String]) -> Response {
    let mut all = vec!["Saci: atendimento".to_owned(), String::new()];
    all.extend_from_slice(lines);
    Response {
        status: 200,
        headers: Vec::new(),
        body: pdf(&all),
    }
    .header("content-type", "application/pdf")
    .header(
        "content-disposition",
        &format!("attachment; filename=\"{name}.pdf\""),
    )
    .header("x-content-type-options", "nosniff")
}

impl Support {
    /// Um comprovante.
    pub(crate) async fn receipt(
        &self,
        case: &CaseRecord,
        number: u32,
        as_pdf: bool,
    ) -> Result<Response, Problem> {
        let (receipt, _) = self
            .store
            .load::<Receipt>(&case_pk(&case.id), &format!("RCP#{number:04}"))
            .await?
            .ok_or_else(not_found)?;
        Ok(if as_pdf {
            pdf_response(
                &format!("comprovante-{}-{number}", case.protocol),
                &receipt.lines(),
            )
        } else {
            Response::ok(&receipt)
        })
    }

    /// Todos os comprovantes, em ordem.
    pub(crate) async fn receipts(&self, id: &str) -> Result<Vec<Receipt>, Problem> {
        let items = self.store.query_all(case_pk(id), "RCP#".into()).await?;
        Ok(items
            .iter()
            .map(Item::parse)
            .collect::<Result<_, StoreError>>()?)
    }

    /// O histórico completo, na hora.
    pub(crate) async fn history(
        &self,
        case: &CaseRecord,
        as_pdf: bool,
    ) -> Result<Response, Problem> {
        let receipts = self.receipts(&case.id).await?;
        let now = self.clock.now();
        if !as_pdf {
            let body: Value = json!({
                "case": self.view(case, None).await?, "receipts": receipts, "exported_at": rfc3339(now),
            });
            return Ok(Response::ok(&body));
        }
        let timeline: Vec<TimelineEvent> = self.timeline(&case.id).await?;
        let messages: Vec<CaseMessage> = self.messages_of(&case.id, None).await?;
        let mut lines = vec![
            format!("Histórico do protocolo {}", case.protocol),
            format!("Emitido em {}", local_text(now)),
            format!("Situação: {}", status_name(case.status)),
            format!("Prazo da resposta: {}", moment(&case.due_at)),
        ];
        if let Some(n) = &case.order_number {
            lines.push(format!("Pedido: {n}"));
        }
        if let Some(d) = &case.description {
            lines.push(format!("Relato: {d}"));
        }
        lines.extend([String::new(), "LINHA DO TEMPO".to_owned()]);
        lines.extend(
            timeline
                .iter()
                .map(|e| format!("{}: {}", moment(&e.at), e.text)),
        );
        lines.extend([String::new(), "MENSAGENS".to_owned()]);
        for m in &messages {
            let who = match m.author.as_str() {
                "customer" => "Você",
                "caipora" => "Caipora",
                "team" => "Equipe Saci",
                _ => "Saci",
            };
            lines.push(format!("{} ({}): {}", who, moment(&m.created_at), m.text));
        }
        for r in &receipts {
            lines.push(String::new());
            lines.extend(r.lines());
        }
        Ok(pdf_response(
            &format!("historico-{}", case.protocol),
            &lines,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::brl;

    #[test]
    fn reais_com_milhar_e_centavos() {
        assert_eq!(brl(0), "R$ 0,00");
        assert_eq!(brl(5), "R$ 0,05");
        assert_eq!(brl(13_800), "R$ 138,00");
        assert_eq!(brl(123_456_789), "R$ 1.234.567,89");
    }
}
