//! O destino da exportação de dados na nuvem (história 41).
//!
//! | Variável | O que é |
//! | --- | --- |
//! | `EXPORTS_BUCKET` | O bucket da exportação, na conta Identity (SSM `/saci/<env>/privacy/exports/bucket`) |
//! | `EXPORTS_KMS_KEY` | A chave do bucket (SSM `/saci/<env>/privacy/exports/kms-key`) |
//! | `CDN_BUCKET`, `CDN_BASE_URL` | O bucket e o endereço do CDN, para copiar as fotos e os vídeos publicados (`media/`) |
//! | `FILES_BUCKET` | O bucket de `files.` (fotos de referência), reconhecido por `s3://` |
//! | `CUSTOMIZATIONS_BUCKET`, `FILES_BASE_URL` | O bucket privado das imagens de personalização (história 08), reconhecido pelo endereço assinado `<FILES_BASE_URL>/customizations/…` |

use std::sync::Arc;

use saci_export::FileResolver;
use saci_export::s3::S3Sink;

use crate::clock::SystemClock;
use crate::export::ExportTarget;

/// O destino e os resolvedores de arquivos, pelas variáveis de ambiente.
#[must_use]
pub fn export_target(config: &aws_config::SdkConfig) -> ExportTarget {
    let mut resolvers = Vec::new();
    let cdn_bucket = crate::env_or("CDN_BUCKET", "");
    if !cdn_bucket.is_empty() {
        let base = crate::env_or("CDN_BASE_URL", "https://cdn.saci.art.br");
        resolvers.push(FileResolver::url(
            &format!("{}/media/", base.trim_end_matches('/')),
            &cdn_bucket,
            "media/",
        ));
        resolvers.push(FileResolver::bucket(&cdn_bucket));
    }
    let files_bucket = crate::env_or("FILES_BUCKET", "");
    if !files_bucket.is_empty() {
        resolvers.push(FileResolver::bucket(&files_bucket));
    }
    let customizations = crate::env_or("CUSTOMIZATIONS_BUCKET", "");
    if !customizations.is_empty() {
        let base = crate::env_or("FILES_BASE_URL", "https://files.saci.art.br");
        resolvers.push(FileResolver::url(
            &format!("{}/customizations/", base.trim_end_matches('/')),
            &customizations,
            "customizations/",
        ));
    }
    ExportTarget {
        sink: Arc::new(S3Sink::new(
            aws_sdk_s3::Client::new(config),
            crate::env_or("EXPORTS_BUCKET", ""),
            crate::env_or("EXPORTS_KMS_KEY", ""),
        )),
        resolvers,
        clock: Arc::new(SystemClock),
    }
}
