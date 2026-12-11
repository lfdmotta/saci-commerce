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
use crate::model::keys;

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

impl Orders {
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
        let expires = now
            + Duration::seconds(
                i64::try_from(Deadlines::default().artisan_secs).unwrap_or(i64::MAX),
            );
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
