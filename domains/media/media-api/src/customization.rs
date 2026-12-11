//! Imagem de personalização (história 08, S-12 e S-17; contrato
//! `saci-contracts/internal/media.yaml`).
//!
//! Quem compra manda, pela Caipora, uma imagem para o artesão usar na peça. O
//! envio segue o caminho assinado das fotos de anúncio (tipo, tamanho e
//! SHA-256 presos à assinatura, quarentena, antivírus), mas a saída é outra: um
//! armazenamento **privado**, nunca o CDN público.
//!
//! | Prefixo | Quando | Prazo |
//! | --- | --- | --- |
//! | `pending/` | Conferida, sem compra | 10 dias |
//! | `orders/` | Compra criada | 5 anos, ou até a entrega |
//! | `delivered/` | Venda entregue | 1.827 dias desde a entrega |
//!
//! Cada imagem tem três versões PNG: `production` (até 3.840 px, para o
//! artesão), `preview` (800 px, para as telas) e `model` (1.024 px, até 1 MB,
//! para o validador). O original nunca é servido nem enviado ao modelo.
//!
//! O `media` não conhece conversas: o envio guarda a dona (`owner_ref`, `cnv_`)
//! e só responde a ela.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use saci_commerce_kit::Problem;
use saci_commerce_kit::clock::rfc3339_epoch;
use saci_commerce_kit::internal::{payload, reply};
use saci_commerce_kit::limits;
use saci_commerce_kit::objects::UploadGrant;
use saci_commerce_kit::problem::{invalid, not_found, problem};
use saci_commerce_kit::store::{Item, StoreExt, WriteOp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Media, UPLOAD_URL_SECS, UploadRecord, upload_pk, valid_sha256_b64};

/// Finalidade do envio.
pub const PURPOSE: &str = "customization-image";
/// Maior arquivo aceito.
pub const MAX_BYTES: u64 = 15 * 1024 * 1024;
/// Tipos aceitos (WebP fica de fora, DT-10).
pub const ACCEPTED: [&str; 2] = ["image/jpeg", "image/png"];
/// Envios por conversa por hora.
pub const MAX_PER_HOUR: u32 = 30;
/// Prazo de `pending/`.
pub const PENDING_SECS: u64 = 10 * 86_400;
/// Prazo de `orders/` e de `delivered/`.
pub const KEEP_SECS: u64 = 1_827 * 86_400;

/// Onde a imagem está.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Ainda na esteira.
    Quarantine,
    /// Conferida, sem compra.
    Pending,
    /// Compra criada.
    Orders,
    /// Venda entregue.
    Delivered,
    /// Apagada.
    Discarded,
}

impl Stage {
    /// O prefixo no armazenamento privado (`None` fora dele).
    #[must_use]
    pub fn prefix(self) -> Option<&'static str> {
        match self {
            Self::Pending => Some("pending"),
            Self::Orders => Some("orders"),
            Self::Delivered => Some("delivered"),
            Self::Quarantine | Self::Discarded => None,
        }
    }
}

/// Largura e altura.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dims {
    /// Largura.
    pub width: u32,
    /// Altura.
    pub height: u32,
}

/// Medidas calculadas na esteira (S-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measures {
    /// Fração transparente, em décimos de milésimo (0 a 10.000).
    pub transparent_bp: u32,
    /// Cor predominante na borda: `#rrggbb`, `transparent` ou `mixed`.
    pub border_color: String,
    /// Cores distintas nos pixels opacos (5 bits por canal).
    pub color_count: u32,
    /// Todos os pixels opacos com o mesmo tom.
    pub single_tone: bool,
}

/// O que a esteira apurou de uma imagem de personalização.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Custom {
    /// Conversa dona do envio.
    pub owner_ref: String,
    /// Onde a imagem está.
    pub stage: Stage,
    /// Versão de produção.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production: Option<Dims>,
    /// Versão do modelo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Dims>,
    /// SHA-256 (hexadecimal) da versão do modelo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_sha256: Option<String>,
    /// Medidas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measures: Option<Measures>,
    /// QR Code: `none` ou `pass` (o que não passa recusa o envio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_code: Option<String>,
    /// Tipo de contato achado num QR Code recusado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_contact_kind: Option<String>,
    /// Pedido de personalização, depois da guarda.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub customization_id: Option<String>,
    /// Compra, depois da guarda.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// Motivo do apagamento.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discard_reason: Option<String>,
}

impl Custom {
    /// Novo, na quarentena.
    #[must_use]
    pub fn new(owner_ref: &str) -> Self {
        Self {
            owner_ref: owner_ref.to_owned(),
            stage: Stage::Quarantine,
            production: None,
            model: None,
            model_sha256: None,
            measures: None,
            qr_code: None,
            qr_contact_kind: None,
            customization_id: None,
            order_id: None,
            discard_reason: None,
        }
    }
}

/// As três versões guardadas.
pub const VERSIONS: [&str; 3] = ["production", "preview", "model"];

/// Chave de uma versão no armazenamento privado.
#[must_use]
pub fn object_key(prefix: &str, upload_id: &str, version: &str) -> String {
    format!("{prefix}/{upload_id}/{version}.png")
}

/// Chave na quarentena.
#[must_use]
pub fn quarantine_key(upload_id: &str) -> String {
    format!("quarantine/customizations/{upload_id}")
}

/// `cnv_` seguido de letras e números.
fn valid_owner(owner: &str) -> bool {
    owner
        .strip_prefix("cnv_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    owner_ref: String,
    content_type: String,
    content_length: u64,
    checksum_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadRef {
    owner_ref: String,
    upload_id: String,
}

impl Media {
    /// As operações internas da imagem de personalização. `None` quando `op`
    /// não é delas.
    pub(crate) async fn customization_op(
        &self,
        op: &str,
        body: Value,
    ) -> Option<Result<Value, Problem>> {
        Some(match op {
            "create_customization_upload" => self.create_customization(body).await,
            "customization_upload_status" => self.customization_status(body).await,
            "customization_image" => self.customization_image(body).await,
            _ => return None,
        })
    }

    async fn create_customization(&self, body: Value) -> Result<Value, Problem> {
        let body: CreateRequest = payload(body)?;
        if !valid_owner(&body.owner_ref) {
            return Err(invalid("owner_ref", "Conversa inválida."));
        }
        if !ACCEPTED.contains(&body.content_type.as_str()) {
            return Err(problem("unsupported-media-type"));
        }
        if body.content_length == 0 || body.content_length > MAX_BYTES {
            return Err(problem("content-too-large"));
        }
        if !valid_sha256_b64(&body.checksum_sha256) {
            return Err(invalid(
                "checksum_sha256",
                "Envie o SHA-256 da imagem em base64.",
            ));
        }
        let now = self.clock.epoch();
        limits::hit(
            self.store.as_ref(),
            &format!("{}:customization-uploads", body.owner_ref),
            3_600,
            MAX_PER_HOUR,
            now,
            "rate-limited",
        )
        .await?;
        let id = saci_ids::Id::new(saci_ids::prefix::UPLOAD).to_string();
        let key = quarantine_key(&id);
        let grant = UploadGrant {
            key: key.clone(),
            content_type: body.content_type.clone(),
            content_length: body.content_length,
            checksum_sha256: body.checksum_sha256.clone(),
            expires_in: UPLOAD_URL_SECS,
        };
        let signed = self.signer.sign_upload(&grant).await?;
        let record = UploadRecord {
            upload_id: id.clone(),
            storefront_id: String::new(),
            purpose: PURPOSE.into(),
            content_type: body.content_type,
            content_length: body.content_length,
            checksum_sha256: body.checksum_sha256,
            key,
            status: "pending".into(),
            public_url: None,
            width: None,
            height: None,
            rejection_reason: None,
            created_at: self.clock.rfc3339(),
            customization: Some(Custom::new(&body.owner_ref)),
        };
        // Envio que nunca chegou some sozinho em 1 dia.
        let item = Item::new(upload_pk(&id), "META", &record)?.expiring(now + 86_400);
        self.store.write(vec![WriteOp::create(item)]).await?;
        reply(&json!({
            "upload_id": id,
            "upload_url": signed.url,
            "upload_headers": signed.headers,
            "expires_at": rfc3339_epoch(now + UPLOAD_URL_SECS),
        }))
    }

    async fn customization_status(&self, body: Value) -> Result<Value, Problem> {
        let r: UploadRef = payload(body)?;
        let (record, _) = self.owned_custom(&r.owner_ref, &r.upload_id).await?;
        let mut out = json!({ "upload_id": record.upload_id, "status": record.status });
        if let Some(reason) = &record.rejection_reason {
            out["rejection_reason"] = json!(reason);
        }
        if let Some(kind) = record
            .customization
            .as_ref()
            .and_then(|c| c.qr_contact_kind.as_ref())
        {
            out["qr_contact_kind"] = json!(kind);
        }
        Ok(out)
    }

    /// A versão do modelo, com as medidas e o QR Code, para o validador.
    async fn customization_image(&self, body: Value) -> Result<Value, Problem> {
        let r: UploadRef = payload(body)?;
        let (record, _) = self.owned_custom(&r.owner_ref, &r.upload_id).await?;
        let custom = record.customization.as_ref().ok_or_else(not_found)?;
        let (Some(prefix), "ready", Some(model), Some(production), Some(sha), Some(m), Some(qr)) = (
            custom.stage.prefix(),
            record.status.as_str(),
            custom.model,
            custom.production,
            custom.model_sha256.as_ref(),
            custom.measures.as_ref(),
            custom.qr_code.as_ref(),
        ) else {
            return Err(problem("invalid-state"));
        };
        let object = self
            .private
            .get(&object_key(prefix, &record.upload_id, "model"))
            .await?
            // Depois da entrega, a versão do modelo é apagada.
            .ok_or_else(|| problem("invalid-state"))?;
        reply(&json!({
            "upload_id": record.upload_id,
            "sha256": sha,
            "media_type": "image/png",
            "data_base64": STANDARD.encode(&object.bytes),
            "width": model.width,
            "height": model.height,
            "production": production,
            "measures": {
                "transparent_fraction": f64::from(m.transparent_bp) / 10_000.0,
                "border_color": m.border_color,
                "color_count": m.color_count,
                "single_tone": m.single_tone,
            },
            "qr_code": { "status": qr },
        }))
    }

    /// O envio de personalização da conversa (de outra dona: 404).
    pub(crate) async fn owned_custom(
        &self,
        owner_ref: &str,
        upload_id: &str,
    ) -> Result<(UploadRecord, u64), Problem> {
        self.custom(upload_id)
            .await?
            .filter(|(r, _)| {
                r.customization
                    .as_ref()
                    .is_some_and(|c| c.owner_ref == owner_ref)
            })
            .ok_or_else(not_found)
    }

    /// O envio de personalização, de qualquer dona.
    pub(crate) async fn custom(
        &self,
        upload_id: &str,
    ) -> Result<Option<(UploadRecord, u64)>, Problem> {
        Ok(self
            .store
            .load::<UploadRecord>(&upload_pk(upload_id), "META")
            .await?
            .filter(|(r, _)| r.purpose == PURPOSE && r.customization.is_some()))
    }

    /// Registra o resultado da esteira para uma imagem de personalização. Não
    /// publica evento: quem espera (o `assistant`) pergunta a situação.
    pub async fn finish_customization(&self, record: UploadRecord) -> Result<(), Problem> {
        let ttl = if record.status == "ready" {
            PENDING_SECS
        } else {
            86_400
        };
        let item = Item::new(upload_pk(&record.upload_id), "META", &record)?
            .expiring(self.clock.epoch() + ttl);
        Ok(self.store.write(vec![WriteOp::put(item)]).await?)
    }
}

#[cfg(test)]
#[path = "customization_tests.rs"]
pub(crate) mod tests;
