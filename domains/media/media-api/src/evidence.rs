//! Fotos de evidência do atendimento (história 09, S-5; contrato
//! `saci-contracts/internal/media.yaml`).
//!
//! Seguem o caminho da imagem de personalização: envio assinado, quarentena,
//! antivírus, decodificador isolado e PNG novo, sem EXIF, no balde privado. O que
//! muda:
//!
//! - a dona é o atendimento (`cas_`), com até [`MAX_PER_CASE`] fotos;
//! - vão direto para o prefixo `cases/`, guardadas por 5 anos;
//! - **não passam por modelo de IA** (DT-7): não há versão para o validador nem
//!   operação que entregue o conteúdo, e o QR Code não é lido;
//! - cada endereço assinado pedido fica registrado, com quem pediu.
//!
//! | `pk` | `sk` | Documento |
//! | --- | --- | --- |
//! | `CASE#<atendimento>` | `EV#<1 a 5>` | o envio que ocupa a vaga |
//! | `CASE#<atendimento>` | `VIEW#<data>#<id>` | quem viu qual foto |

use saci_commerce_kit::Problem;
use saci_commerce_kit::clock::rfc3339_epoch;
use saci_commerce_kit::internal::{payload, reply};
use saci_commerce_kit::limits;
use saci_commerce_kit::objects::UploadGrant;
use saci_commerce_kit::problem::{invalid, not_found, problem};
use saci_commerce_kit::store::{Expect, Item, StoreError, StoreExt, WriteOp};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::customization::{
    ACCEPTED, Custom, KEEP_SECS, MAX_BYTES, Stage, URL_SECS, object_key, quarantine_key,
};
use crate::{Media, UPLOAD_URL_SECS, UploadRecord, upload_pk, valid_sha256_b64};

/// Finalidade do envio.
pub const PURPOSE: &str = "case-evidence";
/// Fotos por atendimento (recusada não conta).
pub const MAX_PER_CASE: u32 = 5;
/// Tentativas de envio por atendimento por hora.
const MAX_PER_HOUR: u32 = 30;
/// As versões guardadas. Sem a `model`.
pub const VERSIONS: [&str; 2] = ["production", "preview"];

/// O que a função `assistant` do `media` atende desta história: criar o envio e
/// perguntar a situação. Nenhuma devolve a foto.
pub const ASSISTANT_OPS: &[&str] = &["create_case_upload", "case_upload_status"];

fn case_pk(case_id: &str) -> String {
    format!("CASE#{case_id}")
}

/// `cas_` seguido de letras e números.
fn valid_case(id: &str) -> bool {
    id.strip_prefix("cas_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    case_id: String,
    content_type: String,
    content_length: u64,
    checksum_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ref {
    case_id: String,
    upload_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UrlRequest {
    case_id: String,
    upload_id: String,
    viewer: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseRef {
    case_id: String,
}

impl Media {
    /// As operações das fotos de evidência. `None` quando `op` não é delas.
    pub(crate) async fn evidence_op(
        &self,
        op: &str,
        body: Value,
    ) -> Option<Result<Value, Problem>> {
        Some(match op {
            "create_case_upload" => self.create_evidence(body).await,
            "case_upload_status" => self.evidence_status(body).await,
            "case_evidence_url" => self.evidence_url(body).await,
            "discard_case_evidence" => self.discard_evidence(body).await,
            _ => return None,
        })
    }

    /// A vaga livre (1 a 5) e a condição para ocupá-la. Vaga de foto recusada,
    /// ou que nunca chegou, volta a ficar livre.
    async fn free_slot(&self, case_id: &str) -> Result<Option<(String, Expect, u64)>, Problem> {
        for n in 1..=MAX_PER_CASE {
            let sk = format!("EV#{n}");
            let Some((slot, version)) = self.store.load::<Value>(&case_pk(case_id), &sk).await?
            else {
                return Ok(Some((sk, Expect::Absent, 1)));
            };
            let upload = slot["upload_id"].as_str().unwrap_or_default();
            let taken = self
                .store
                .load::<UploadRecord>(&upload_pk(upload), "META")
                .await?
                .is_some_and(|(r, _)| r.status != "rejected");
            if !taken {
                return Ok(Some((sk, Expect::Version(version), version + 1)));
            }
        }
        Ok(None)
    }

    async fn create_evidence(&self, body: Value) -> Result<Value, Problem> {
        let body: Create = payload(body)?;
        if !valid_case(&body.case_id) {
            return Err(invalid("case_id", "Atendimento inválido."));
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
            &format!("{}:case-uploads", body.case_id),
            3_600,
            MAX_PER_HOUR,
            now,
            "rate-limited",
        )
        .await?;
        let id = saci_ids::Id::new(saci_ids::prefix::UPLOAD).to_string();
        let key = quarantine_key(&id);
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
            customization: Some(Custom::new(&body.case_id)),
        };
        // A vaga e o envio entram juntos: seis pedidos ao mesmo tempo ocupam cinco.
        let mut tries = 0;
        loop {
            let Some((sk, expect, version)) = self.free_slot(&body.case_id).await? else {
                return Err(invalid(
                    "upload_id",
                    &format!("São até {MAX_PER_CASE} fotos por atendimento."),
                ));
            };
            let slot = Item::new(case_pk(&body.case_id), sk, &json!({ "upload_id": id }))?
                .with_version(version)
                .expiring(now + KEEP_SECS);
            let upload = Item::new(upload_pk(&id), "META", &record)?.expiring(now + 86_400);
            match self
                .store
                .write(vec![
                    WriteOp::Put { item: slot, expect },
                    WriteOp::create(upload),
                ])
                .await
            {
                Ok(()) => break,
                Err(StoreError::Conflict) if tries < 10 => tries += 1,
                Err(StoreError::Conflict) => return Err(problem("service-unavailable")),
                Err(e) => return Err(e.into()),
            }
        }
        let signed = self
            .signer
            .sign_upload(&UploadGrant {
                key: record.key,
                content_type: record.content_type,
                content_length: record.content_length,
                checksum_sha256: record.checksum_sha256,
                expires_in: UPLOAD_URL_SECS,
            })
            .await?;
        reply(&json!({
            "upload_id": id,
            "upload_url": signed.url,
            "upload_headers": signed.headers,
            "expires_at": rfc3339_epoch(now + UPLOAD_URL_SECS),
        }))
    }

    /// A foto de um atendimento (de outro: 404).
    async fn evidence(
        &self,
        case_id: &str,
        upload_id: &str,
    ) -> Result<(UploadRecord, u64), Problem> {
        self.store
            .load::<UploadRecord>(&upload_pk(upload_id), "META")
            .await?
            .filter(|(r, _)| {
                r.purpose == PURPOSE
                    && r.customization
                        .as_ref()
                        .is_some_and(|c| c.owner_ref == case_id)
            })
            .ok_or_else(not_found)
    }

    async fn evidence_status(&self, body: Value) -> Result<Value, Problem> {
        let r: Ref = payload(body)?;
        let (record, _) = self.evidence(&r.case_id, &r.upload_id).await?;
        let mut out = json!({ "upload_id": record.upload_id, "status": record.status });
        if let Some(reason) = &record.rejection_reason {
            out["rejection_reason"] = json!(reason);
        }
        Ok(out)
    }

    async fn evidence_url(&self, body: Value) -> Result<Value, Problem> {
        let r: UrlRequest = payload(body)?;
        if r.viewer.trim().is_empty() || r.viewer.len() > 60 {
            return Err(invalid("viewer", "Diga quem vai ver a foto."));
        }
        let (record, _) = self.evidence(&r.case_id, &r.upload_id).await?;
        let prefix = record
            .customization
            .as_ref()
            .and_then(|c| c.stage.prefix())
            .ok_or_else(not_found)?;
        let now = self.clock.epoch();
        // O registro vem antes do endereço: sem registro, ninguém vê.
        let view = Item::new(
            case_pk(&r.case_id),
            format!("VIEW#{}#{}", self.clock.rfc3339(), saci_ids::Id::new("viw")),
            &json!({ "upload_id": r.upload_id, "viewer": r.viewer }),
        )?
        .expiring(now + KEEP_SECS);
        self.store.write(vec![WriteOp::put(view)]).await?;
        let expires = now + URL_SECS;
        let key = object_key(prefix, &r.upload_id, "preview");
        reply(&json!({
            "url": self.files.sign(&key, expires)?,
            "expires_at": rfc3339_epoch(expires),
        }))
    }

    async fn discard_evidence(&self, body: Value) -> Result<Value, Problem> {
        let r: CaseRef = payload(body)?;
        let slots = self
            .store
            .query_all(case_pk(&r.case_id), "EV#".into())
            .await?;
        let mut discarded = 0;
        for slot in slots {
            let upload_id = slot.doc["upload_id"].as_str().unwrap_or_default();
            let Ok((mut record, version)) = self.evidence(&r.case_id, upload_id).await else {
                continue;
            };
            let Some(custom) = record.customization.as_mut() else {
                continue;
            };
            if custom.stage == Stage::Discarded {
                continue;
            }
            if let Some(prefix) = custom.stage.prefix() {
                for v in VERSIONS {
                    self.private
                        .delete(&object_key(prefix, upload_id, v))
                        .await?;
                }
            }
            custom.stage = Stage::Discarded;
            record.updated_at = Some(self.clock.rfc3339());
            let item = Item::new(upload_pk(upload_id), "META", &record)?
                .expiring(self.clock.epoch() + 86_400);
            self.store
                .write(vec![WriteOp::replace(item, version)])
                .await?;
            discarded += 1;
        }
        reply(&json!({ "case_id": r.case_id, "discarded": discarded }))
    }
}
