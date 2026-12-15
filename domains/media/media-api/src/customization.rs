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
//! | `cases/` | Foto de evidência do atendimento (módulo [`crate::evidence`]) | 1.827 dias |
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
    /// Evidência de um atendimento (história 09).
    Cases,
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
            Self::Cases => Some("cases"),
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

/// Raiz das chaves no balde privado: a mesma do caminho em `files.`
/// (`/customizations/*`), que o CloudFront repassa inteiro ao balde.
pub const ROOT: &str = "customizations";

/// Chave de uma versão no armazenamento privado
/// (`customizations/<prefixo>/<envio>/<versão>.png`).
#[must_use]
pub fn object_key(prefix: &str, upload_id: &str, version: &str) -> String {
    format!("{ROOT}/{prefix}/{upload_id}/{version}.png")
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
struct DiscardRequest {
    upload_id: String,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_field_names, reason = "os nomes são os do contrato")]
struct KeepRequest {
    upload_id: String,
    customization_id: String,
    order_id: String,
}

/// O que a função `assistant` do `media` atende (contrato `internal/media.yaml`,
/// `callers` com `assistant`): o envio, a leitura e o apagamento. Guardar,
/// soltar e o endereço assinado ficam com o `orders`.
pub const ASSISTANT_OPS: &[&str] = &[
    "create_customization_upload",
    "customization_upload_status",
    "customization_image",
    "discard_customization_image",
    // História 09: as fotos de evidência (`evidence::ASSISTANT_OPS`).
    "create_case_upload",
    "case_upload_status",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseRequest {
    upload_id: String,
    customization_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UrlRequest {
    upload_id: String,
    variant: String,
}

/// Validade do endereço de leitura (como a etiqueta).
pub const URL_SECS: u64 = 5 * 60;

/// Índice das imagens guardadas de uma compra (para a entrega).
#[must_use]
pub fn order_pk(order_id: &str) -> String {
    format!("ORD#{order_id}")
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
            "discard_customization_image" => self.discard_customization(body).await,
            "keep_customization_image" => self.keep_customization(body).await,
            "release_customization_image" => self.release_customization(body).await,
            "customization_image_url" => self.customization_url(body).await,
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
            updated_at: None,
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

    /// Move as versões de um prefixo para outro (`model` só se `with_model`) e
    /// apaga as que sobram no de origem.
    async fn move_versions(
        &self,
        upload_id: &str,
        from: &str,
        to: Option<&str>,
        with_model: bool,
    ) -> Result<(), Problem> {
        for version in VERSIONS {
            let src = object_key(from, upload_id, version);
            if let (Some(to), true) = (to, with_model || version != "model")
                && let Some(object) = self.private.get(&src).await?
            {
                self.private
                    .put(
                        &object_key(to, upload_id, version),
                        object.bytes,
                        &object.content_type,
                    )
                    .await?;
            }
            self.private.delete(&src).await?;
        }
        Ok(())
    }

    /// Grava o envio de volta, com o prazo do registro igual ao do prefixo.
    fn record_op(&self, record: &UploadRecord, version: u64, ttl: u64) -> Result<WriteOp, Problem> {
        let item = Item::new(upload_pk(&record.upload_id), "META", record)?
            .expiring(self.clock.epoch() + ttl);
        Ok(WriteOp::replace(item, version))
    }

    async fn discard_customization(&self, body: Value) -> Result<Value, Problem> {
        let r: DiscardRequest = payload(body)?;
        if !matches!(
            r.reason.as_str(),
            "rejected" | "closed" | "forbidden_content" | "privacy"
        ) {
            return Err(invalid("reason", "Motivo desconhecido."));
        }
        let Some((mut record, version)) = self.custom(&r.upload_id).await? else {
            return reply(&json!({ "upload_id": r.upload_id, "discarded": false }));
        };
        let Some(custom) = record.customization.as_mut() else {
            return Err(not_found());
        };
        if custom.stage == Stage::Discarded {
            return reply(&json!({ "upload_id": r.upload_id, "discarded": false }));
        }
        if let Some(prefix) = custom.stage.prefix() {
            self.move_versions(&r.upload_id, prefix, None, true).await?;
        }
        // Ainda na quarentena: a esteira vê o apagamento e descarta o arquivo.
        let order = custom.order_id.clone();
        // O registro guarda só a dona, o motivo e a data.
        let owner = custom.owner_ref.clone();
        *custom = Custom::new(&owner);
        custom.stage = Stage::Discarded;
        custom.discard_reason = Some(r.reason);
        record.width = None;
        record.height = None;
        record.updated_at = Some(self.clock.rfc3339());
        if let Some(order) = order {
            self.store
                .write(vec![WriteOp::delete(order_pk(&order), r.upload_id.clone())])
                .await?;
        }
        self.store
            .write(vec![self.record_op(&record, version, PENDING_SECS)?])
            .await?;
        reply(&json!({ "upload_id": r.upload_id, "discarded": true }))
    }

    async fn keep_customization(&self, body: Value) -> Result<Value, Problem> {
        let r: KeepRequest = payload(body)?;
        let (mut record, version) = self.custom(&r.upload_id).await?.ok_or_else(not_found)?;
        let custom = record.customization.as_mut().ok_or_else(not_found)?;
        match custom.stage {
            // Repetir com a mesma compra não falha.
            Stage::Orders | Stage::Delivered
                if custom.order_id.as_deref() == Some(r.order_id.as_str()) =>
            {
                let prefix = custom.stage.prefix().unwrap_or("orders");
                return reply(&json!({ "upload_id": r.upload_id, "prefix": prefix }));
            }
            Stage::Pending if record.status == "ready" => {}
            _ => return Err(problem("invalid-state")),
        }
        self.move_versions(&r.upload_id, "pending", Some("orders"), true)
            .await?;
        custom.stage = Stage::Orders;
        custom.customization_id = Some(r.customization_id);
        custom.order_id = Some(r.order_id.clone());
        record.updated_at = Some(self.clock.rfc3339());
        self.store
            .write(vec![
                self.record_op(&record, version, KEEP_SECS)?,
                WriteOp::put(
                    Item::new(order_pk(&r.order_id), r.upload_id.clone(), &json!({}))?
                        .expiring(self.clock.epoch() + KEEP_SECS),
                ),
            ])
            .await?;
        reply(&json!({ "upload_id": r.upload_id, "prefix": "orders" }))
    }

    async fn release_customization(&self, body: Value) -> Result<Value, Problem> {
        let r: ReleaseRequest = payload(body)?;
        let (mut record, version) = self.custom(&r.upload_id).await?.ok_or_else(not_found)?;
        let custom = record.customization.as_mut().ok_or_else(not_found)?;
        match custom.stage {
            Stage::Pending => {
                return reply(&json!({ "upload_id": r.upload_id, "prefix": "pending" }));
            }
            Stage::Orders
                if custom.customization_id.as_deref() == Some(r.customization_id.as_str()) => {}
            _ => return Err(not_found()),
        }
        self.move_versions(&r.upload_id, "orders", Some("pending"), true)
            .await?;
        let order = custom.order_id.take();
        custom.stage = Stage::Pending;
        record.updated_at = Some(self.clock.rfc3339());
        let mut ops = vec![self.record_op(&record, version, PENDING_SECS)?];
        if let Some(order) = order {
            ops.push(WriteOp::delete(order_pk(&order), r.upload_id.clone()));
        }
        self.store.write(ops).await?;
        reply(&json!({ "upload_id": r.upload_id, "prefix": "pending" }))
    }

    async fn customization_url(&self, body: Value) -> Result<Value, Problem> {
        let r: UrlRequest = payload(body)?;
        let version = match r.variant.as_str() {
            "preview" => "preview",
            "original" => "production",
            _ => return Err(invalid("variant", "Use preview ou original.")),
        };
        let (record, _) = self.custom(&r.upload_id).await?.ok_or_else(not_found)?;
        let prefix = record
            .customization
            .as_ref()
            .and_then(|c| c.stage.prefix())
            .ok_or_else(not_found)?;
        let expires = self.clock.epoch() + URL_SECS;
        let path = object_key(prefix, &r.upload_id, version);
        reply(&json!({
            "url": self.files.sign(&path, expires)?,
            "expires_at": rfc3339_epoch(expires),
        }))
    }

    /// A venda foi entregue: as imagens da compra vão para `delivered/`, sem a
    /// versão do modelo, e o prazo de 1.827 dias começa agora.
    pub async fn deliver_customizations(&self, order_id: &str) -> Result<usize, Problem> {
        let index = self
            .store
            .query_all(order_pk(order_id), String::new())
            .await?;
        let mut moved = 0;
        for item in index {
            let Some((mut record, version)) = self.custom(&item.sk).await? else {
                continue;
            };
            let Some(custom) = record.customization.as_mut() else {
                continue;
            };
            if custom.stage != Stage::Orders {
                continue;
            }
            self.move_versions(&item.sk, "orders", Some("delivered"), false)
                .await?;
            custom.stage = Stage::Delivered;
            record.updated_at = Some(self.clock.rfc3339());
            self.store
                .write(vec![
                    self.record_op(&record, version, KEEP_SECS)?,
                    WriteOp::delete(order_pk(order_id), item.sk.clone()),
                ])
                .await?;
            moved += 1;
        }
        Ok(moved)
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
        let ttl = if record.status == "ready" && record.purpose == crate::evidence::PURPOSE {
            KEEP_SECS
        } else if record.status == "ready" {
            PENDING_SECS
        } else {
            86_400
        };
        let item = Item::new(upload_pk(&record.upload_id), "META", &record)?
            .expiring(self.clock.epoch() + ttl);
        Ok(self.store.write(vec![WriteOp::put(item)]).await?)
    }
}

/// Consumidor de `orders.sale.delivered.v1`: leva as imagens da compra para
/// `delivered/` (S-17).
#[derive(Debug, Clone)]
pub struct DeliveredCustomizations(pub Media);

impl saci_commerce_kit::events::Consumer for DeliveredCustomizations {
    fn name(&self) -> &'static str {
        "media-customization-delivered"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &["orders.sale.delivered.v1"]
    }

    fn handle<'a>(
        &'a self,
        event: &'a saci_commerce_kit::events::Event,
    ) -> saci_commerce_kit::BoxFut<'a, Result<(), saci_commerce_kit::events::ConsumeError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Delivered {
                order_id: String,
            }
            let e: Delivered = saci_commerce_kit::events::data(event)?;
            self.0.deliver_customizations(&e.order_id).await?;
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "customization_tests.rs"]
pub(crate) mod tests;
