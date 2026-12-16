//! Pedido de personalização (`cus_`, história 08, S-16 e S-18).
//!
//! Não é pedido de compra: nasce na conversa com a Caipora, sem pagamento,
//! endereço nem reserva de estoque, e espera a revisão do artesão. Só depois
//! do aceite a pessoa compra, pelo `checkout`, com o preço e o prazo
//! combinados.
//!
//! ```text
//! awaiting_artisan ─ aceita ─────────────▶ approved ─ compra ─▶ ordered ─ pago ─▶ closed (paid)
//!      │          └ propõe ─▶ change_proposed ─ aceite ─┘
//!      └─ recusa, desistência, 72 h ──┴─ recusa, retirada, 120 h ─▶ closed
//! ```
//!
//! Registros:
//!
//! | `pk` / `sk` | Conteúdo |
//! | --- | --- |
//! | `CUS#<id>` / `META` | [`CustomizationRecord`] |
//! | `STF#<vitrine>` / `CUS#<criação>#<id>` | [`IndexEntry`]: id, situação e prazo |
//! | `ACC#<conta>` / `CUS#<criação>#<id>` | [`IndexEntry`], quando há conta |
//!
//! O registro nunca guarda mensagens nem o id da conversa. O comprovante de
//! posse (`claim_token`) é um HMAC do id: o servidor refaz e guarda só o
//! resumo dele.

use saci_commerce_kit::cursor::{constant_time_eq, sha256_hex};
use saci_commerce_kit::events::{self, Event};
use saci_commerce_kit::internal;
use saci_commerce_kit::problem::{invalid, problem};
use saci_commerce_kit::store::{Item, StoreError, StoreExt, WriteOp};
use saci_commerce_kit::types::Money;
use saci_commerce_kit::{Problem, clock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::Duration;

use crate::api::Orders;
use crate::model::{OrderRecord, keys};

/// Situações do pedido.
pub mod status {
    /// Esperando o artesão (72 h).
    pub const AWAITING_ARTISAN: &str = "awaiting_artisan";
    /// O artesão propôs outro preço ou prazo e espera quem pediu.
    pub const CHANGE_PROPOSED: &str = "change_proposed";
    /// Preço e prazo combinados, pronto para a compra.
    pub const APPROVED: &str = "approved";
    /// Numa compra ainda não paga.
    pub const ORDERED: &str = "ordered";
    /// Encerrado (ver `closed_reason`).
    pub const CLOSED: &str = "closed";
}

/// Pedidos abertos por conta.
pub const OPEN_PER_ACCOUNT: usize = 5;

/// Escopo do HMAC do comprovante.
pub const CLAIM_SCOPE: &str = "orders-customization-claim";

/// Teto técnico de uma linha (preço por unidade × quantidade), em centavos:
/// R$ 100.000,00. Os contratos não fixam o máximo da cobrança (P-35).
pub const MAX_LINE_TOTAL: i64 = 10_000_000;

/// Motivos de lista do preço novo.
pub const PRICE_REASONS: &[&str] = &["material", "labor", "size", "image_detail"];
/// Motivos de lista do prazo novo.
pub const DAYS_REASONS: &[&str] = &[
    "busy_schedule",
    "waiting_material",
    "drying_or_finishing",
    "quantity",
];
/// Motivos de lista da recusa.
pub const DECLINE_REASONS: &[&str] = &["cannot_make", "no_schedule", "image_unusable", "other"];

/// Encerrado, o pedido fica 30 dias para consulta.
pub const CLOSED_KEEP_SECS: u64 = 30 * 86_400;

/// Os prazos do pedido.
///
/// A imagem fica em `pending/` por 10 dias no `media`: a soma da conversa, do
/// artesão e de quem pediu precisa caber com folga, então a carga recusa mais
/// de 9 dias.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadlines {
    /// Da imagem enviada até o pedido (a conversa).
    pub conversation_secs: u64,
    /// Para o artesão responder.
    pub artisan_secs: u64,
    /// Para quem pediu aceitar e pagar, contado da resposta do artesão.
    pub customer_secs: u64,
}

impl Deadlines {
    /// A soma máxima: 9 dias, dentro dos 10 de `pending/`.
    pub const MAX_TOTAL_SECS: u64 = 9 * 86_400;

    /// Prazos conferidos.
    ///
    /// # Errors
    /// Prazo zerado ou soma acima de [`Deadlines::MAX_TOTAL_SECS`].
    pub fn new(
        conversation_secs: u64,
        artisan_secs: u64,
        customer_secs: u64,
    ) -> Result<Self, String> {
        if conversation_secs == 0 || artisan_secs == 0 || customer_secs == 0 {
            return Err("prazo zerado".into());
        }
        let total = conversation_secs
            .saturating_add(artisan_secs)
            .saturating_add(customer_secs);
        if total > Self::MAX_TOTAL_SECS {
            return Err(format!(
                "os prazos somam {total} s, acima de {} s (9 dias): a imagem vence antes em pending/",
                Self::MAX_TOTAL_SECS
            ));
        }
        Ok(Self {
            conversation_secs,
            artisan_secs,
            customer_secs,
        })
    }
}

/// Os prazos em uso (configurados na carga, ou os padrões).
static DEADLINES: std::sync::OnceLock<Deadlines> = std::sync::OnceLock::new();

impl Deadlines {
    /// Lê `CUSTOMIZATION_CONVERSATION_HOURS`, `CUSTOMIZATION_ARTISAN_HOURS` e
    /// `CUSTOMIZATION_CUSTOMER_HOURS` (ausentes: os padrões) e os fixa para o
    /// processo.
    ///
    /// # Errors
    /// Valor que não é número, prazo zerado ou soma acima de 9 dias: a função
    /// não sobe.
    pub fn configure_from_env() -> Result<Self, String> {
        let hours = |name: &str, default: u64| -> Result<u64, String> {
            match std::env::var(name) {
                Ok(v) => v
                    .parse::<u64>()
                    .map(|h| h.saturating_mul(3600))
                    .map_err(|_| format!("{name} não é um número de horas")),
                Err(_) => Ok(default),
            }
        };
        let d = Self::default();
        let loaded = Self::new(
            hours("CUSTOMIZATION_CONVERSATION_HOURS", d.conversation_secs)?,
            hours("CUSTOMIZATION_ARTISAN_HOURS", d.artisan_secs)?,
            hours("CUSTOMIZATION_CUSTOMER_HOURS", d.customer_secs)?,
        )?;
        Ok(*DEADLINES.get_or_init(|| loaded))
    }

    /// Os prazos em uso.
    #[must_use]
    pub fn current() -> Self {
        DEADLINES.get().copied().unwrap_or_default()
    }

    /// Segundos como duração.
    fn duration(secs: u64) -> Duration {
        Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX))
    }
}

impl Default for Deadlines {
    /// 12 h de conversa, 72 h do artesão e 120 h de quem pediu (8,5 dias).
    fn default() -> Self {
        Self {
            conversation_secs: 12 * 3600,
            artisan_secs: 72 * 3600,
            customer_secs: 120 * 3600,
        }
    }
}

/// Partição dos pedidos em aberto com prazo (`sk` = id), para a varredura.
pub const OPEN_PK: &str = "OPEN_CUS";

/// Chave do pedido.
#[must_use]
pub fn customization_pk(id: &str) -> String {
    format!("CUS#{id}")
}

/// Chave de ordenação nos índices por vitrine e por conta.
#[must_use]
pub fn index_sk(created_at: &str, id: &str) -> String {
    format!("CUS#{created_at}#{id}")
}

/// Uma escolha da especificação, por extenso.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecOption {
    /// Chave do atributo nas regras (`cor-do-pano`).
    pub key: String,
    /// Nome (`Cor do pano`).
    pub name: String,
    /// Valor (`Verde`).
    pub value: String,
    /// `false`: ficou como na foto.
    pub changed: bool,
}

/// A especificação consolidada. Nunca leva frase da conversa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Specification {
    /// Escolhas.
    pub options: Vec<SpecOption>,
    /// Texto para a peça, quando há.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Instruções curtas.
    pub instructions: Vec<String>,
}

impl Specification {
    /// Confere os limites do contrato.
    ///
    /// # Errors
    /// `validation-failed` no campo certo.
    pub fn check(&self) -> Result<(), Problem> {
        if self.options.len() > 10 {
            return Err(invalid("specification.options", "No máximo 10 escolhas."));
        }
        for (i, o) in self.options.iter().enumerate() {
            for (field, value) in [("key", &o.key), ("name", &o.name), ("value", &o.value)] {
                let len = value.chars().count();
                if len == 0 || len > 40 {
                    return Err(invalid(
                        &format!("specification.options[{i}].{field}"),
                        "Use de 1 a 40 caracteres.",
                    ));
                }
            }
        }
        if let Some(text) = &self.text {
            let len = text.chars().count();
            if len == 0 || len > 200 {
                return Err(invalid("specification.text", "Use de 1 a 200 caracteres."));
            }
        }
        if self.instructions.len() > 3 {
            return Err(invalid(
                "specification.instructions",
                "No máximo 3 instruções.",
            ));
        }
        for (i, line) in self.instructions.iter().enumerate() {
            let len = line.chars().count();
            if len == 0 || len > 140 {
                return Err(invalid(
                    &format!("specification.instructions[{i}]"),
                    "Use de 1 a 140 caracteres.",
                ));
            }
        }
        Ok(())
    }
}

/// Formato e medidas da versão de produção da imagem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageInfo {
    /// Sempre `png` (a esteira regrava toda versão).
    pub format: Png,
    /// Largura.
    pub width: u32,
    /// Altura.
    pub height: u32,
}

/// O único formato da imagem de produção.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Png {
    /// PNG.
    #[default]
    Png,
}

/// A declaração de autorização para foto de pessoas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consent {
    /// Versão do texto aceito.
    pub text_version: String,
    /// Quando.
    pub accepted_at: String,
}

/// O pedido guardado (`CUS#<id>` / `META`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizationRecord {
    /// Id (`cus_`).
    pub id: String,
    /// Situação ([`status`]).
    pub status: String,
    /// Por que foi encerrado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_reason: Option<String>,
    /// Peça.
    pub listing_id: String,
    /// Título da peça, na criação.
    pub listing_title: String,
    /// Capa da peça, na criação.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// Vitrine.
    pub storefront_id: String,
    /// Nome da vitrine, na criação.
    pub storefront_name: String,
    /// Conta de quem pediu, quando há. Nunca sai para a vitrine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Versão das regras copiadas na conversa.
    pub rules_version: u32,
    /// Quantidade.
    pub quantity: u32,
    /// Especificação.
    pub specification: Specification,
    /// Preço do anúncio no pedido, por unidade.
    pub listing_price: Money,
    /// Preço proposto pelo artesão.
    #[serde(default)]
    pub proposed_price: Option<Money>,
    /// Preço combinado (só em `approved` e depois).
    #[serde(default)]
    pub agreed_price: Option<Money>,
    /// Motivo do preço novo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_reason: Option<String>,
    /// Prazo estimado das regras, em dias úteis.
    pub estimated_days: u32,
    /// Prazo proposto.
    #[serde(default)]
    pub proposed_days: Option<u32>,
    /// Prazo combinado.
    #[serde(default)]
    pub agreed_days: Option<u32>,
    /// Motivo do prazo novo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_reason: Option<String>,
    /// Motivo da recusa.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decline_reason: Option<String>,
    /// Envio da imagem no `media`. Nunca sai nas respostas públicas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    /// Formato e medidas da imagem de produção.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageInfo>,
    /// Declaração de autorização, quando houve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<Consent>,
    /// Resumo (SHA-256) do comprovante.
    pub claim_digest: String,
    /// Até quando a etapa atual vale.
    pub expires_at: String,
    /// Quando o artesão respondeu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<String>,
    /// Compra que usou o pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// Criação.
    pub created_at: String,
    /// Última mudança.
    pub updated_at: String,
}

impl CustomizationRecord {
    /// Diz se o pedido ainda conta como aberto.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.status != status::CLOSED
    }

    /// A entrada dos índices.
    #[must_use]
    pub fn index_entry(&self) -> IndexEntry {
        IndexEntry {
            customization_id: self.id.clone(),
            status: self.status.clone(),
            expires_at: self.expires_at.clone(),
        }
    }
}

/// Entrada dos índices por vitrine e por conta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    /// Pedido.
    pub customization_id: String,
    /// Situação.
    pub status: String,
    /// Prazo da etapa.
    pub expires_at: String,
}

/// A resposta do artesão, só com campos fechados (sem texto livre).
#[derive(Debug, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtisanResponse {
    /// Valem o preço e o prazo do anúncio guardados no pedido.
    Approve {},
    /// Outro preço, outro prazo ou os dois.
    ProposeChange {
        /// Preço por unidade.
        #[serde(default)]
        unit_price: Option<Money>,
        /// Motivo do preço.
        #[serde(default)]
        price_reason: Option<String>,
        /// Prazo em dias úteis.
        #[serde(default)]
        production_days: Option<u32>,
        /// Motivo do prazo.
        #[serde(default)]
        days_reason: Option<String>,
    },
    /// Recusa, com o motivo de lista.
    Decline {
        /// Motivo.
        decline_reason: String,
    },
}

/// O aceite da proposta: o preço e o prazo vistos na tela.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalAcceptance {
    /// Preço por unidade visto.
    pub unit_price: Money,
    /// Prazo visto, em dias úteis.
    pub production_days: u32,
}

/// `customizations_for_checkout`: as linhas personalizadas da compra.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutCustomizations {
    #[serde(default)]
    account_id: Option<String>,
    items: Vec<CheckoutCustomizationItem>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckoutCustomizationItem {
    customization_id: String,
    claim_token: String,
    listing_id: String,
    quantity: u32,
}

/// As linhas de uma escolha ("Cor do pano: Verde"), do texto e das
/// instruções, na ordem da comanda.
fn spec_lines(c: &Value) -> Vec<String> {
    let mut lines: Vec<String> = c["options"]
        .as_array()
        .map(|o| {
            o.iter()
                .map(|o| {
                    format!(
                        "{}: {}",
                        o["name"].as_str().unwrap_or_default(),
                        o["value"].as_str().unwrap_or_default()
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(text) = c["text"].as_str() {
        lines.push(format!("Texto para a peça: {text}"));
    }
    if let Some(list) = c["instructions"].as_array() {
        lines.extend(
            list.iter()
                .filter_map(Value::as_str)
                .map(|i| format!("Instrução: {i}")),
        );
    }
    lines
}

/// Os itens da venda, sem o envio da imagem (que nunca sai nas respostas).
/// Cada peça personalizada ganha `summary` e `details` (para os apps já
/// instalados) e, com `sale_number` (venda paga), a comanda: só pedido,
/// item, quantidade, escolhas, texto, instruções e a imagem.
#[must_use]
pub fn public_items(items: &[crate::model::SaleItem], sale_number: Option<&str>) -> Value {
    let mut v = json!(items);
    if let Some(list) = v.as_array_mut() {
        for (item, source) in list.iter_mut().zip(items) {
            let Some(custom) = &source.customization else {
                continue;
            };
            let lines = spec_lines(custom);
            if let Some(c) = item.get_mut("customization").and_then(Value::as_object_mut) {
                c.remove("upload_id");
                c.insert(
                    "summary".into(),
                    json!(
                        lines
                            .iter()
                            .take(3)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" · ")
                    ),
                );
                c.insert("details".into(), json!(lines));
            }
            if let Some(number) = sale_number {
                let mut comanda = json!({
                    "sale_number": number,
                    "customization_id": custom["customization_id"],
                    "item": source.title,
                    "quantity": source.quantity,
                    "options": custom["options"].as_array().map(|o| o.iter().map(|o| json!({ "name": o["name"], "value": o["value"] })).collect::<Vec<_>>()).unwrap_or_default(),
                });
                if let Some(text) = custom.get("text").filter(|t| t.is_string()) {
                    comanda["text"] = text.clone();
                }
                if custom["instructions"]
                    .as_array()
                    .is_some_and(|i| !i.is_empty())
                {
                    comanda["instructions"] = custom["instructions"].clone();
                }
                if let Some(image) = custom.get("image").filter(|i| i.is_object()) {
                    comanda["image"] = image.clone();
                }
                item["comanda"] = comanda;
            }
        }
    }
    v
}

/// O que a função `assistant` do `orders` atende (contrato `internal/orders.yaml`,
/// `callers: [assistant]`). Nada de `mark_paid`, `create_order` ou leitura de vendas.
pub const ASSISTANT_OPS: &[&str] = &["create_customization", "purchase_signals", "support_orders"];

/// `create_customization`: esquema fechado.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRequest {
    customization_id: String,
    listing_id: String,
    rules_version: u32,
    estimated_days: u32,
    quantity: u32,
    specification: Specification,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    upload_id: Option<String>,
    #[serde(default)]
    image: Option<ImageInfo>,
    #[serde(default)]
    consent: Option<Consent>,
}

/// O id tem o prefixo e só letras e números depois dele.
fn valid_id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 64 && rest.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

impl CreateRequest {
    fn check(&self) -> Result<(), Problem> {
        if !valid_id(&self.customization_id, "cus_") {
            return Err(invalid("customization_id", "Id inválido."));
        }
        if !valid_id(&self.listing_id, "lst_") {
            return Err(invalid("listing_id", "Id inválido."));
        }
        if self.rules_version == 0 {
            return Err(invalid("rules_version", "Use 1 ou mais."));
        }
        if !(1..=180).contains(&self.estimated_days) {
            return Err(invalid("estimated_days", "Use de 1 a 180 dias úteis."));
        }
        if !(1..=99).contains(&self.quantity) {
            return Err(invalid("quantity", "Use de 1 a 99."));
        }
        if let Some(account) = &self.account_id
            && !valid_id(account, "acc_")
        {
            return Err(invalid("account_id", "Id inválido."));
        }
        if let Some(upload) = &self.upload_id
            && !valid_id(upload, "upl_")
        {
            return Err(invalid("upload_id", "Id inválido."));
        }
        if let Some(image) = &self.image {
            if self.upload_id.is_none() {
                return Err(invalid("image", "As medidas só vêm com a imagem."));
            }
            if !(1..=3840).contains(&image.width) || !(1..=3840).contains(&image.height) {
                return Err(invalid("image", "Medidas fora da versão de produção."));
            }
        }
        if let Some(c) = &self.consent
            && (c.text_version.is_empty()
                || c.text_version.chars().count() > 40
                || time::OffsetDateTime::parse(
                    &c.accepted_at,
                    &time::format_description::well_known::Rfc3339,
                )
                .is_err())
        {
            return Err(invalid("consent", "Declaração inválida."));
        }
        self.specification.check()
    }
}

#[derive(Debug, Deserialize)]
struct CatalogItem {
    available: bool,
    title: String,
    storefront_id: String,
    storefront_name: String,
    unit_price: Money,
    #[serde(default)]
    cover_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CatalogItems {
    items: Vec<CatalogItem>,
}

#[derive(Debug, Deserialize)]
struct Details {
    items: Vec<Value>,
}

/// `orders.customization.<tipo>.v1`.
///
/// # Errors
/// Falha ao montar o evento.
pub fn customization_event(
    kind: &str,
    record: &CustomizationRecord,
    data: &Value,
) -> Result<Event, Problem> {
    events::event(
        "orders",
        &format!("orders.customization.{kind}.v1"),
        &record.id,
        data,
    )
}

/// `orders.customization.closed.v1`.
///
/// # Errors
/// Falha ao montar o evento.
pub fn closed_event(record: &CustomizationRecord, notify: &str) -> Result<Event, Problem> {
    let mut data = json!({
        "customization_id": record.id, "listing_id": record.listing_id,
        "storefront_id": record.storefront_id,
        "reason": record.closed_reason.as_deref().unwrap_or("customer_cancelled"),
        "notify": notify,
    });
    if let Some(account) = &record.account_id {
        data["account_id"] = json!(account);
    }
    customization_event("closed", record, &data)
}

/// `customization-changed` com o pedido atual (para a tela se refazer).
fn changed(record: &CustomizationRecord) -> Problem {
    problem("customization-changed").with_extension(
        "customization",
        crate::customization_api::buyer_view(record),
    )
}

/// Confere um preço por unidade: reais, acima de zero e o total da linha
/// dentro do teto.
fn check_price(price: &Money, quantity: u32) -> Result<(), Problem> {
    if price.currency != "BRL" || price.amount <= 0 {
        return Err(invalid(
            "unit_price",
            "Informe um preço acima de zero, em reais.",
        ));
    }
    if price.amount.saturating_mul(i64::from(quantity)) > MAX_LINE_TOTAL {
        return Err(invalid(
            "unit_price",
            "O total passa do máximo aceito num pagamento.",
        ));
    }
    Ok(())
}

impl Orders {
    /// Diz se a etapa atual do pedido já venceu (as rotas conferem por conta
    /// própria, sem esperar a varredura).
    #[must_use]
    pub fn customization_expired(&self, record: &CustomizationRecord) -> bool {
        time::OffsetDateTime::parse(
            &record.expires_at,
            &time::format_description::well_known::Rfc3339,
        )
        .is_ok_and(|at| self.clock.now() >= at)
    }

    /// Apaga a imagem do pedido no `media`. Falha só vai ao log: a imagem
    /// vence sozinha em `pending/` (10 dias).
    pub async fn discard_customization_image(&self, record: &CustomizationRecord, reason: &str) {
        let Some(upload_id) = &record.upload_id else {
            return;
        };
        let result: Result<Value, Problem> = internal::call(
            self.internal.as_ref(),
            "media",
            "discard_customization_image",
            &json!({ "upload_id": upload_id, "reason": reason }),
        )
        .await;
        if let Err(e) = result {
            tracing::warn!(customization = %record.id, code = %e.code, "imagem não apagada; vence em pending/");
        }
    }

    /// Encerra o pedido com o motivo, grava e publica `closed` (quando há a
    /// quem avisar) e apaga a imagem.
    ///
    /// # Errors
    /// `customization-already-answered` se o pedido mudou entre a leitura e a
    /// escrita; falha do armazenamento.
    pub async fn close_customization(
        &self,
        mut record: CustomizationRecord,
        version: u64,
        reason: &str,
        notify: Option<&str>,
        image_reason: &str,
    ) -> Result<CustomizationRecord, Problem> {
        record.status = status::CLOSED.into();
        record.closed_reason = Some(reason.into());
        record.updated_at = self.clock.rfc3339();
        let mut ops = self.customization_writes(&record, Some(version))?;
        if let Some(notify) = notify {
            ops.push(WriteOp::Publish(closed_event(&record, notify)?));
        }
        match self.store.write(ops).await {
            Ok(()) => {}
            Err(StoreError::Conflict) => return Err(problem("customization-already-answered")),
            Err(e) => return Err(e.into()),
        }
        self.discard_customization_image(&record, image_reason)
            .await;
        Ok(record)
    }

    /// A resposta do artesão a um pedido da vitrine.
    ///
    /// # Errors
    /// `customization-already-answered` (já respondido ou duas respostas ao
    /// mesmo tempo), `customization-unavailable` (72 h vencidas),
    /// `validation-failed`.
    pub async fn answer_customization(
        &self,
        mut record: CustomizationRecord,
        version: u64,
        answer: ArtisanResponse,
    ) -> Result<CustomizationRecord, Problem> {
        if record.status != status::AWAITING_ARTISAN {
            return Err(problem("customization-already-answered"));
        }
        if self.customization_expired(&record) {
            return Err(problem("customization-unavailable"));
        }
        let now = self.clock.now();
        let respond_by =
            clock::rfc3339(now + Deadlines::duration(Deadlines::current().customer_secs));
        let mut data = json!({
            "customization_id": record.id, "listing_id": record.listing_id,
            "storefront_id": record.storefront_id,
        });
        if let Some(account) = &record.account_id {
            data["account_id"] = json!(account);
        }
        match answer {
            ArtisanResponse::Decline { decline_reason } => {
                if !DECLINE_REASONS.contains(&decline_reason.as_str()) {
                    return Err(invalid("decline_reason", "Escolha um motivo da lista."));
                }
                record.decline_reason = Some(decline_reason);
                record.answered_at = Some(clock::rfc3339(now));
                data["decision"] = json!("declined");
                record.status = status::CLOSED.into();
                record.closed_reason = Some("declined".into());
                record.updated_at = clock::rfc3339(now);
                let mut ops = self.customization_writes(&record, Some(version))?;
                ops.push(WriteOp::Publish(customization_event(
                    "answered", &record, &data,
                )?));
                self.write_answer(ops).await?;
                self.discard_customization_image(&record, "rejected").await;
                return Ok(record);
            }
            ArtisanResponse::Approve {} => {
                record.agreed_price = Some(record.listing_price.clone());
                record.agreed_days = Some(record.estimated_days);
                record.status = status::APPROVED.into();
                data["decision"] = json!("approved");
            }
            ArtisanResponse::ProposeChange {
                unit_price,
                price_reason,
                production_days,
                days_reason,
            } => {
                let price = unit_price.filter(|p| *p != record.listing_price);
                let days = production_days.filter(|d| *d != record.estimated_days);
                if let Some(p) = &price {
                    check_price(p, record.quantity)?;
                    // Motivo opcional (S-29), mas só da lista: texto livre
                    // abriria um canal de contato (CA-19).
                    if price_reason
                        .as_deref()
                        .is_some_and(|r| !PRICE_REASONS.contains(&r))
                    {
                        return Err(invalid("price_reason", "Escolha um motivo da lista."));
                    }
                }
                if let Some(d) = days {
                    if !(1..=180).contains(&d) {
                        return Err(invalid("production_days", "Use de 1 a 180 dias úteis."));
                    }
                    // Motivo opcional (S-31), só da lista.
                    if days_reason
                        .as_deref()
                        .is_some_and(|r| !DAYS_REASONS.contains(&r))
                    {
                        return Err(invalid("days_reason", "Escolha um motivo da lista."));
                    }
                }
                let changed = match (&price, days) {
                    (Some(_), Some(_)) => "price_and_days",
                    (Some(_), None) => "price",
                    (None, Some(_)) => "days",
                    (None, None) => {
                        return Err(invalid(
                            "decision",
                            "Proponha um preço ou um prazo diferente do anúncio, ou aceite o pedido.",
                        ));
                    }
                };
                record.price_reason = price.as_ref().and(price_reason);
                record.days_reason = days.and(days_reason);
                record.proposed_price = price;
                record.proposed_days = days;
                record.status = status::CHANGE_PROPOSED.into();
                data["decision"] = json!("change_proposed");
                data["changed"] = json!(changed);
                if changed == "days" {
                    data["storefront_name"] =
                        json!(record.storefront_name.chars().take(80).collect::<String>());
                    data["proposed_days"] = json!(days);
                    data["estimated_days"] = json!(record.estimated_days);
                }
            }
        }
        // O limite para responder (ou pagar) entra no aviso a quem pediu.
        data["respond_by"] = json!(respond_by);
        // O tempo de quem pediu (120 h) começa na resposta.
        record.expires_at = respond_by;
        record.answered_at = Some(clock::rfc3339(now));
        record.updated_at = clock::rfc3339(now);
        let mut ops = self.customization_writes(&record, Some(version))?;
        ops.push(WriteOp::Publish(customization_event(
            "answered", &record, &data,
        )?));
        self.write_answer(ops).await?;
        Ok(record)
    }

    /// Grava uma resposta: a gravação é condicional à versão lida.
    async fn write_answer(&self, ops: Vec<WriteOp>) -> Result<(), Problem> {
        match self.store.write(ops).await {
            Ok(()) => Ok(()),
            Err(StoreError::Conflict) => Err(problem("customization-already-answered")),
            Err(e) => Err(e.into()),
        }
    }

    /// O artesão retira a proposta ainda sem resposta.
    ///
    /// # Errors
    /// `customization-already-answered` depois do aceite; `invalid-state`
    /// sem proposta.
    pub async fn withdraw_customization(
        &self,
        record: CustomizationRecord,
        version: u64,
    ) -> Result<CustomizationRecord, Problem> {
        match record.status.as_str() {
            status::CHANGE_PROPOSED => {}
            status::CLOSED if record.closed_reason.as_deref() == Some("withdrawn") => {
                return Ok(record);
            }
            status::APPROVED | status::ORDERED | status::CLOSED => {
                return Err(problem("customization-already-answered"));
            }
            _ => return Err(problem("invalid-state")),
        }
        self.close_customization(record, version, "withdrawn", Some("customer"), "rejected")
            .await
    }

    /// Quem pediu aceita a proposta com os valores que viu. O aceite não
    /// reinicia a contagem das 120 h.
    ///
    /// # Errors
    /// `customization-changed` (valores diferentes ou sem proposta),
    /// `customization-already-answered` (já aceito), `customization-unavailable`
    /// (encerrado ou vencido), `validation-failed`.
    pub async fn accept_customization(
        &self,
        mut record: CustomizationRecord,
        version: u64,
        seen: &ProposalAcceptance,
    ) -> Result<CustomizationRecord, Problem> {
        if !(1..=180).contains(&seen.production_days) || seen.unit_price.amount <= 0 {
            return Err(invalid(
                "unit_price",
                "Confira o preço e o prazo da proposta.",
            ));
        }
        let price = record
            .proposed_price
            .clone()
            .unwrap_or_else(|| record.listing_price.clone());
        let days = record.proposed_days.unwrap_or(record.estimated_days);
        match record.status.as_str() {
            status::CHANGE_PROPOSED => {}
            status::APPROVED | status::ORDERED => {
                return Err(problem("customization-already-answered"));
            }
            status::CLOSED => return Err(problem("customization-unavailable")),
            // Ainda sem proposta: a tela está velha.
            _ => return Err(changed(&record)),
        }
        if self.customization_expired(&record) {
            return Err(problem("customization-unavailable"));
        }
        if seen.unit_price != price || seen.production_days != days {
            return Err(changed(&record));
        }
        record.agreed_price = Some(price);
        record.agreed_days = Some(days);
        record.status = status::APPROVED.into();
        record.updated_at = self.clock.rfc3339();
        self.write_answer(self.customization_writes(&record, Some(version))?)
            .await?;
        Ok(record)
    }

    /// Quem pediu recusa a proposta ou desiste, antes da compra. Repetir num
    /// pedido encerrado devolve o mesmo pedido.
    ///
    /// # Errors
    /// `invalid-state` numa compra em andamento.
    pub async fn cancel_customization(
        &self,
        record: CustomizationRecord,
        version: u64,
    ) -> Result<CustomizationRecord, Problem> {
        let reason = match record.status.as_str() {
            status::CLOSED => return Ok(record),
            status::CHANGE_PROPOSED => "customer_declined_proposal",
            status::AWAITING_ARTISAN | status::APPROVED => "customer_cancelled",
            _ => return Err(problem("invalid-state")),
        };
        self.close_customization(record, version, reason, Some("storefront"), "closed")
            .await
    }

    /// A varredura (a cada 15 minutos): encerra os pedidos com o prazo vencido
    /// (72 h do artesão, 120 h de quem pediu), apaga a imagem e avisa o outro
    /// lado. Devolve quantos encerrou.
    ///
    /// # Errors
    /// Falha do armazenamento.
    pub async fn sweep_customizations(&self) -> Result<usize, Problem> {
        let mut closed = 0;
        for open in self.store.query_all(OPEN_PK.into(), String::new()).await? {
            let Some((record, version)) = self.customization(&open.sk).await? else {
                self.store
                    .write(vec![WriteOp::delete(open.pk, open.sk)])
                    .await?;
                continue;
            };
            if !self.customization_expired(&record) {
                continue;
            }
            let (reason, notify) = match record.status.as_str() {
                status::AWAITING_ARTISAN => ("artisan_timeout", "customer"),
                status::CHANGE_PROPOSED | status::APPROVED => ("customer_timeout", "storefront"),
                _ => {
                    self.store
                        .write(vec![WriteOp::delete(open.pk, open.sk)])
                        .await?;
                    continue;
                }
            };
            match self
                .close_customization(record, version, reason, Some(notify), "closed")
                .await
            {
                Ok(_) => closed += 1,
                // Mudou no meio: a próxima rodada confere de novo.
                Err(p) if p.code == "customization-already-answered" => {}
                Err(p) => return Err(p),
            }
        }
        Ok(closed)
    }

    /// Encerra os pedidos não comprados de uma conta ou vitrine que fecha.
    /// Pedidos já numa compra seguem a guarda dos pedidos.
    ///
    /// # Errors
    /// Falha do armazenamento.
    pub async fn close_customizations_of(
        &self,
        owner_pk: &str,
        reason: &str,
        notify: &str,
    ) -> Result<usize, Problem> {
        let mut closed = 0;
        for entry in self.store.query_all(owner_pk.into(), "CUS#".into()).await? {
            let id = entry.sk.rsplit('#').next().unwrap_or_default();
            let Some((record, version)) = self.customization(id).await? else {
                continue;
            };
            if !matches!(
                record.status.as_str(),
                status::AWAITING_ARTISAN | status::CHANGE_PROPOSED | status::APPROVED
            ) {
                continue;
            }
            self.close_customization(record, version, reason, Some(notify), "privacy")
                .await?;
            closed += 1;
        }
        Ok(closed)
    }

    /// Confere um pedido para a compra: dono (comprovante ou conta, quando
    /// `owner` é `Some`), peça, quantidade, situação `approved` e prazo. O
    /// `create_order` passa `None`: o `checkout` já conferiu a posse.
    ///
    /// # Errors
    /// `not-found` (comprovante errado), `customization-not-approved`,
    /// `customization-unavailable` (vencido, usado, encerrado ou de outra peça).
    pub async fn approved_customization(
        &self,
        id: &str,
        owner: Option<(Option<&str>, Option<&str>)>,
        listing_id: &str,
        quantity: u32,
    ) -> Result<(CustomizationRecord, u64), Problem> {
        let (record, version) = self
            .customization(id)
            .await?
            .ok_or_else(saci_commerce_kit::problem::not_found)?;
        if let Some((claim, account)) = owner {
            let owns = claim.is_some_and(|t| Self::claim_matches(&record, t))
                || account.is_some_and(|a| record.account_id.as_deref() == Some(a));
            if !owns {
                return Err(saci_commerce_kit::problem::not_found());
            }
        }
        match record.status.as_str() {
            status::APPROVED => {}
            status::AWAITING_ARTISAN | status::CHANGE_PROPOSED => {
                return Err(problem("customization-not-approved"));
            }
            _ => return Err(problem("customization-unavailable")),
        }
        if record.listing_id != listing_id
            || record.quantity != quantity
            || self.customization_expired(&record)
            || record.agreed_price.is_none()
            || record.agreed_days.is_none()
        {
            return Err(problem("customization-unavailable"));
        }
        Ok((record, version))
    }

    /// `customizations_for_checkout` (só o `checkout`): o preço e o prazo
    /// combinados de cada linha personalizada.
    ///
    /// # Errors
    /// Como em [`Orders::approved_customization`].
    pub async fn customizations_for_checkout(&self, body: Value) -> Result<Value, Problem> {
        let r: CheckoutCustomizations = internal::payload(body)?;
        let mut items = Vec::with_capacity(r.items.len());
        for item in &r.items {
            let (record, _) = self
                .approved_customization(
                    &item.customization_id,
                    Some((Some(item.claim_token.as_str()), r.account_id.as_deref())),
                    &item.listing_id,
                    item.quantity,
                )
                .await?;
            let mut out = json!({
                "customization_id": record.id, "listing_id": record.listing_id,
                "storefront_id": record.storefront_id, "quantity": record.quantity,
                "unit_price": record.agreed_price, "production_days": record.agreed_days,
                "specification": record.specification,
            });
            if let Some(upload) = &record.upload_id {
                out["upload_id"] = json!(upload);
            }
            items.push(out);
        }
        Ok(json!({ "items": items }))
    }

    /// Passa as imagens dos pedidos usados na compra para `orders/` no `media`
    /// (idempotente para o mesmo pedido).
    ///
    /// # Errors
    /// A recusa do `media` (a compra é cancelada sem cobrança).
    pub async fn keep_customization_images(&self, order: &OrderRecord) -> Result<(), Problem> {
        for id in order
            .lines
            .iter()
            .filter_map(|l| l.customization_id.as_deref())
        {
            let Some((record, _)) = self.customization(id).await? else {
                continue;
            };
            let Some(upload) = &record.upload_id else {
                continue;
            };
            let _: Value = internal::call(
                self.internal.as_ref(),
                "media",
                "keep_customization_image",
                &json!({ "upload_id": upload, "customization_id": id, "order_id": order.id }),
            )
            .await?;
        }
        Ok(())
    }

    /// A compra não se pagou (Pix vencido, cartão recusado, cancelada antes do
    /// pagamento): cada pedido usado nela volta a `approved`, se o prazo para
    /// pagar ainda corre, e a imagem volta a `pending/`; fora do prazo, o
    /// pedido se encerra (`customer_timeout`, aviso à vitrine) e a imagem sai.
    /// Idempotente: só toca o pedido `ordered` desta compra.
    ///
    /// # Errors
    /// Falha do armazenamento ou do `media` (a varredura da saga repete).
    pub async fn release_customizations(&self, order: &OrderRecord) -> Result<(), Problem> {
        for id in order
            .lines
            .iter()
            .filter_map(|l| l.customization_id.as_deref())
        {
            let Some((mut record, version)) = self.customization(id).await? else {
                continue;
            };
            if record.status != status::ORDERED
                || record.order_id.as_deref() != Some(order.id.as_str())
            {
                continue;
            }
            if self.customization_expired(&record) {
                self.close_customization(
                    record,
                    version,
                    "customer_timeout",
                    Some("storefront"),
                    "closed",
                )
                .await?;
                continue;
            }
            if let Some(upload) = &record.upload_id {
                let _: Value = internal::call(
                    self.internal.as_ref(),
                    "media",
                    "release_customization_image",
                    &json!({ "upload_id": upload, "customization_id": id }),
                )
                .await?;
            }
            record.status = status::APPROVED.into();
            record.order_id = None;
            record.updated_at = self.clock.rfc3339();
            self.store
                .write(self.customization_writes(&record, Some(version))?)
                .await?;
        }
        Ok(())
    }

    /// A compra foi paga: os pedidos usados nela se encerram como `paid`, sem
    /// aviso e sem apagar a imagem (que já está em `orders/`).
    ///
    /// # Errors
    /// Falha do armazenamento.
    pub async fn settle_paid_customizations(
        &self,
        order_id: &str,
        ids: &[String],
    ) -> Result<(), Problem> {
        for id in ids {
            let Some((mut record, version)) = self.customization(id).await? else {
                continue;
            };
            if record.status != status::ORDERED || record.order_id.as_deref() != Some(order_id) {
                continue;
            }
            record.status = status::CLOSED.into();
            record.closed_reason = Some("paid".into());
            record.updated_at = self.clock.rfc3339();
            self.store
                .write(self.customization_writes(&record, Some(version))?)
                .await?;
        }
        Ok(())
    }

    /// A cópia da especificação que vai para a venda (`items[].customization`).
    #[must_use]
    pub fn sale_copy(record: &CustomizationRecord) -> Value {
        let mut v = json!({
            "customization_id": record.id,
            "options": record.specification.options.iter().map(|o| json!({
                "name": o.name, "value": o.value, "changed": o.changed,
            })).collect::<Vec<_>>(),
            "instructions": record.specification.instructions,
            "agreed_days": record.agreed_days,
        });
        if let Some(text) = &record.specification.text {
            v["text"] = json!(text);
        }
        if let Some(upload) = &record.upload_id {
            v["upload_id"] = json!(upload);
        }
        if let Some(image) = &record.image {
            v["image"] = json!(image);
        }
        v
    }

    /// O comprovante de posse do pedido (`cl_<etiqueta>`).
    #[must_use]
    pub fn claim_token(&self, customization_id: &str) -> String {
        format!("cl_{}", self.cursors.tag(CLAIM_SCOPE, customization_id))
    }

    /// Confere o comprovante contra o resumo guardado.
    #[must_use]
    pub fn claim_matches(record: &CustomizationRecord, token: &str) -> bool {
        constant_time_eq(
            sha256_hex(token.as_bytes()).as_bytes(),
            record.claim_digest.as_bytes(),
        )
    }

    /// O pedido, com a versão.
    ///
    /// # Errors
    /// Falha do armazenamento.
    pub async fn customization(
        &self,
        id: &str,
    ) -> Result<Option<(CustomizationRecord, u64)>, Problem> {
        Ok(self
            .store
            .load::<CustomizationRecord>(&customization_pk(id), keys::META)
            .await?)
    }

    /// As escritas que gravam o pedido (condicionadas à versão lida) e
    /// atualizam os índices.
    ///
    /// # Errors
    /// Falha ao montar os itens.
    pub fn customization_writes(
        &self,
        record: &CustomizationRecord,
        version: Option<u64>,
    ) -> Result<Vec<WriteOp>, Problem> {
        let mut item = Item::new(customization_pk(&record.id), keys::META, record)?;
        let mut index_ttl = None;
        if record.status == status::CLOSED {
            let until = self.clock.epoch() + CLOSED_KEEP_SECS;
            item = item.expiring(until);
            index_ttl = Some(until);
        }
        let mut ops = vec![match version {
            Some(v) => WriteOp::replace(item, v),
            None => WriteOp::create(item),
        }];
        // Os pedidos com prazo correndo ficam na partição da varredura.
        if matches!(
            record.status.as_str(),
            status::AWAITING_ARTISAN | status::CHANGE_PROPOSED | status::APPROVED
        ) {
            ops.push(WriteOp::put(Item::new(
                OPEN_PK,
                record.id.clone(),
                &json!({ "expires_at": record.expires_at }),
            )?));
        } else {
            ops.push(WriteOp::delete(OPEN_PK, record.id.clone()));
        }
        let sk = index_sk(&record.created_at, &record.id);
        let entry = record.index_entry();
        let mut owners = vec![keys::storefront(&record.storefront_id)];
        if let Some(account) = &record.account_id {
            owners.push(keys::account(account));
        }
        for pk in owners {
            let mut index = Item::new(pk, sk.clone(), &entry)?;
            if let Some(until) = index_ttl {
                index = index.expiring(until);
            }
            ops.push(WriteOp::put(index));
        }
        Ok(ops)
    }

    /// Pedidos abertos da conta.
    pub(crate) async fn open_customizations(&self, account_id: &str) -> Result<usize, Problem> {
        let items = self
            .store
            .query_all(keys::account(account_id), "CUS#".into())
            .await?;
        Ok(items
            .iter()
            .filter_map(|i| serde_json::from_value::<IndexEntry>(i.doc.clone()).ok())
            .filter(|e| e.status != status::CLOSED)
            .count())
    }

    /// A resposta de `create_customization`.
    fn created(&self, record: &CustomizationRecord) -> Value {
        json!({
            "customization_id": record.id,
            "claim_token": self.claim_token(&record.id),
            "status": status::AWAITING_ARTISAN,
            "listing_price": record.listing_price,
            "expires_at": record.expires_at,
        })
    }

    /// `create_customization` (só o `assistant`).
    ///
    /// # Errors
    /// `validation-failed`, `item-unavailable` (peça fora do ar, sem estoque
    /// ou sem regras), `customization-limit-reached` (5 abertos na conta).
    pub async fn create_customization(&self, body: Value) -> Result<Value, Problem> {
        // Esquema fechado: campo a mais ou de tipo errado é 422, não erro interno.
        let r: CreateRequest = serde_json::from_value(body)
            .map_err(|e| invalid("payload", &format!("Pedido fora do esquema: {e}")))?;
        r.check()?;
        // Repetir com o mesmo id devolve o mesmo registro.
        if let Some((existing, _)) = self.customization(&r.customization_id).await? {
            if existing.listing_id != r.listing_id || existing.account_id != r.account_id {
                return Err(invalid("customization_id", "Id já usado em outro pedido."));
            }
            if existing.status != status::AWAITING_ARTISAN {
                return Err(problem("customization-unavailable"));
            }
            return Ok(self.created(&existing));
        }
        if let Some(account) = &r.account_id
            && self.open_customizations(account).await? >= OPEN_PER_ACCOUNT
        {
            return Err(problem("customization-limit-reached"));
        }
        // O preço e a vitrine vêm do catálogo; o pedido nunca traz preço.
        let found: CatalogItems = internal::call(
            self.internal.as_ref(),
            "catalog",
            "checkout_items",
            &json!({ "items": [{ "listing_id": r.listing_id, "quantity": r.quantity }] }),
        )
        .await?;
        let item = found
            .items
            .into_iter()
            .next()
            .filter(|i| i.available)
            .ok_or_else(|| problem("item-unavailable"))?;
        let details: Details = internal::call(
            self.internal.as_ref(),
            "catalog",
            "listing_details",
            &json!({ "ids": [r.listing_id] }),
        )
        .await?;
        let customizable = details.items.first().is_some_and(|d| {
            d["customizable"].as_bool() == Some(true) && d["customization"].is_object()
        });
        if !customizable {
            return Err(problem("item-unavailable"));
        }
        let now = self.clock.now();
        let expires = now + Deadlines::duration(Deadlines::current().artisan_secs);
        let token = self.claim_token(&r.customization_id);
        let record = CustomizationRecord {
            id: r.customization_id,
            status: status::AWAITING_ARTISAN.into(),
            closed_reason: None,
            listing_id: r.listing_id,
            listing_title: item.title,
            cover_url: item.cover_url,
            storefront_id: item.storefront_id,
            storefront_name: item.storefront_name,
            account_id: r.account_id,
            rules_version: r.rules_version,
            quantity: r.quantity,
            specification: r.specification,
            listing_price: item.unit_price,
            proposed_price: None,
            agreed_price: None,
            price_reason: None,
            estimated_days: r.estimated_days,
            proposed_days: None,
            agreed_days: None,
            days_reason: None,
            decline_reason: None,
            upload_id: r.upload_id,
            image: r.image,
            consent: r.consent,
            claim_digest: sha256_hex(token.as_bytes()),
            expires_at: clock::rfc3339(expires),
            answered_at: None,
            order_id: None,
            created_at: clock::rfc3339(now),
            updated_at: clock::rfc3339(now),
        };
        let mut ops = self.customization_writes(&record, None)?;
        ops.push(WriteOp::Publish(customization_event(
            "requested",
            &record,
            &json!({
                "customization_id": record.id, "listing_id": record.listing_id,
                "storefront_id": record.storefront_id, "status": record.status,
                "respond_by": record.expires_at,
            }),
        )?));
        match self.store.write(ops).await {
            Ok(()) => Ok(self.created(&record)),
            // Duas criações ao mesmo tempo: vale a primeira.
            Err(StoreError::Conflict) => {
                let (existing, _) = self
                    .customization(&record.id)
                    .await?
                    .ok_or_else(|| problem("customization-unavailable"))?;
                Ok(self.created(&existing))
            }
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
#[path = "customization_tests.rs"]
pub(crate) mod tests;
