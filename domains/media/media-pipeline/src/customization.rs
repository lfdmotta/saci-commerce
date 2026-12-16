//! A esteira da imagem de personalização (história 08, S-12 e S-21).
//!
//! ```text
//! quarentena → antivírus → confere tamanho e SHA-256 assinados
//!   → tipo pelos bytes e dimensões pelo cabeçalho (sem decodificar)
//!   → worker isolado: decodifica, reduz, reescreve em PNG, mede e lê o QR Code
//!   → três versões no armazenamento privado, em `pending/` (nunca no CDN)
//! ```
//!
//! O resultado fica no envio; quem espera (o `assistant`) pergunta a situação
//! por `customization_upload_status`.

use std::fmt::Write as _;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use saci_commerce_kit::Problem;
use saci_media_api::UploadRecord;
use saci_media_api::customization::{Dims, Measures, Stage, VERSIONS, object_key};
use saci_media_decoder::worker::{Output, WorkerCommand, run};
use saci_media_decoder::{Limits, Rejection, sniff};
use sha2::{Digest, Sha256};

use crate::{Pipeline, Verdict, tokio_blocking};

/// Como a esteira chama o worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoder {
    /// O worker.
    pub command: WorkerCommand,
    /// Os tetos.
    pub limits: Limits,
}

/// O motivo da recusa e, num QR Code com contato, o tipo (nunca o conteúdo).
type Refusal = (&'static str, Option<&'static str>);

fn refusal(r: Rejection) -> Refusal {
    (
        r.reason(),
        r.contact_kind()
            .map(saci_media_decoder::ContactKind::as_str),
    )
}

/// SHA-256 em hexadecimal.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// As medidas como o envio as guarda.
fn stored_measures(m: &saci_media_decoder::measures::Measures) -> Measures {
    Measures {
        // 0 a 1, com 4 casas: cabe em décimos de milésimo sem perda.
        transparent_bp: (m.transparent_fraction * 10_000.0)
            .round()
            .clamp(0.0, 10_000.0) as u32,
        border_color: m.border_color.clone(),
        color_count: m.color_count,
        single_tone: m.single_tone,
    }
}

impl Pipeline {
    /// Processa uma imagem de personalização que estava na quarentena.
    pub(crate) async fn process_customization(
        &self,
        record: UploadRecord,
        key: &str,
        malware: Option<bool>,
    ) -> Result<Verdict, Problem> {
        let outcome = if malware == Some(true) {
            Err(("infected", None))
        } else {
            match self.quarantine.get(key).await? {
                None => Err(("unreadable", None)),
                Some(object) => self.decode_customization(&record, object.bytes),
            }
        };
        let evidence = record.purpose == saci_media_api::evidence::PURPOSE;
        let stage = if evidence {
            Stage::Cases
        } else {
            Stage::Pending
        };
        let mut done = record;
        let verdict = match outcome {
            Ok(output) => {
                let upload_id = done.upload_id.clone();
                let v = &output.versions;
                for (version, png) in VERSIONS.iter().zip([&v.production, &v.preview, &v.model]) {
                    // A foto de evidência não tem versão para o modelo (DT-7).
                    if evidence && *version == "model" {
                        continue;
                    }
                    self.media
                        .private
                        .put(
                            &object_key(stage.prefix().unwrap_or("pending"), &upload_id, version),
                            png.bytes.clone(),
                            "image/png",
                        )
                        .await?;
                }
                done.status = "ready".into();
                done.width = Some(v.production.width);
                done.height = Some(v.production.height);
                if let Some(c) = done.customization.as_mut() {
                    c.stage = stage;
                    c.production = Some(Dims {
                        width: v.production.width,
                        height: v.production.height,
                    });
                    if !evidence {
                        c.model = Some(Dims {
                            width: v.model.width,
                            height: v.model.height,
                        });
                        c.model_sha256 = Some(sha256_hex(&v.model.bytes));
                        c.measures = Some(stored_measures(&output.measures));
                        c.qr_code = Some(output.qr_code.as_str().to_owned());
                    }
                }
                Verdict::Kept(v.production.width, v.production.height)
            }
            Err((reason, kind)) => {
                done.status = "rejected".into();
                done.rejection_reason = Some(reason.to_owned());
                if let Some(c) = done.customization.as_mut() {
                    c.qr_contact_kind = kind.map(str::to_owned);
                }
                Verdict::Rejected(reason)
            }
        };
        self.media.finish_customization(done).await?;
        self.quarantine.delete(key).await?;
        Ok(verdict)
    }

    /// Confere o arquivo e roda o worker. O erro é o motivo do contrato e,
    /// num QR Code com contato, o tipo.
    fn decode_customization(
        &self,
        record: &UploadRecord,
        bytes: Vec<u8>,
    ) -> Result<Output, Refusal> {
        // O tamanho e o hash assinados no envio precisam conferir.
        if u64::try_from(bytes.len()).ok() != Some(record.content_length)
            || STANDARD.encode(Sha256::digest(&bytes)) != record.checksum_sha256
        {
            return Err(("unreadable", None));
        }
        // Antes de gastar um processo: tipo, tipo declarado, cabeçalho e tetos.
        sniff::precheck(&bytes, &record.content_type, &self.decoder.limits).map_err(refusal)?;
        let mut decoder = self.decoder.clone();
        decoder.limits.check_qr = record.purpose != saci_media_api::evidence::PURPOSE;
        let content_type = record.content_type.clone();
        let result =
            tokio_blocking(move || run(&decoder.command, &bytes, &content_type, &decoder.limits))
                .map_err(|_| ("unreadable", None))?;
        result.map_err(refusal)
    }
}

#[cfg(test)]
#[path = "evidence_tests.rs"]
mod evidence_tests;

#[cfg(test)]
#[path = "customization_tests.rs"]
pub(crate) mod tests;
