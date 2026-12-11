//! `saci-media`: as funções do domínio `media` (ADR 0003).
//!
//! | `SACI_FUNCTION` | Gatilho | O que roda |
//! | --- | --- | --- |
//! | `api` | API Gateway | `/v1/media` |
//! | `internal` | Invocação direta | estado dos envios para `catalog` e `sellers`; guarda e endereço das imagens de personalização para `orders` |
//! | `assistant` | Invocação direta pela Caipora | só o envio, a leitura e o apagamento da imagem de personalização ([`ASSISTANT_OPS`](saci_media_api::customization::ASSISTANT_OPS)) |
//! | `pipeline` | Evento do S3 (quarentena) ou resultado do GuardDuty Malware Protection | esteira de imagens |
//! | `relay` | DynamoDB Streams | *outbox* → EventBridge |
//! | `privacy` | Fila dos `identity.privacy.*.v1` | a parte do domínio na exclusão de conta (história 40) |
//! | `events` | Fila de `orders.sale.delivered.v1` | imagens de personalização da compra para `delivered/` (história 08) |
//!
//! Variáveis: `TABLE`, `QUARANTINE_BUCKET`, `CDN_BUCKET`, `CDN_BASE_URL`,
//! `MALWARE_SCAN` (`guardduty` ou `none`), `EVENT_BUS` (relay),
//! `CUSTOMIZATIONS_BUCKET` (imagens de personalização, privado), `FILES_BASE_URL`,
//! `FILES_KEY_PAIR_ID` e `FILES_PRIVATE_KEY_PARAM` (URL assinada do `files.`;
//! sem elas, assinatura de desenvolvimento) e os tetos do worker da imagem de
//! personalização: `DECODER_MAX_PIXELS`, `DECODER_MEMORY_MB` e
//! `DECODER_TIMEOUT_SECS`.
//!
//! O mesmo binário vira o worker isolado da imagem de personalização quando
//! chamado com `--saci-media-decoder` (S-12): a esteira se chama de novo, sem
//! ambiente, e o worker se fecha antes de ler a imagem.

use std::sync::Arc;

use lambda_runtime::{Error, LambdaEvent, service_fn};
use saci_commerce_kit::aws::cloudfront::CloudFrontSigner;
use saci_commerce_kit::aws::dynamodb::DynamoStore;
use saci_commerce_kit::aws::lambda::{init_telemetry, run_http, run_internal, run_relay};
use saci_commerce_kit::aws::s3::S3Objects;
use saci_commerce_kit::aws::{sdk_config, ssm};
use saci_commerce_kit::clock::SystemClock;
use saci_commerce_kit::objects::{DevUrlSigner, UrlSigner};
use saci_media_api::Media;
use saci_media_decoder::Limits;
use saci_media_decoder::worker::{WorkerCommand, dispatch};
use saci_media_pipeline::Pipeline;
use saci_media_pipeline::customization::Decoder;
use serde_json::Value;

fn main() -> Result<(), Error> {
    // Chamado como worker: decodifica e sai, sem subir o runtime.
    dispatch();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

/// Um número de uma variável, ou o padrão.
fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

async fn run() -> Result<(), Error> {
    let function = saci_commerce_kit::env("SACI_FUNCTION")?;
    init_telemetry(&format!("media-{function}"));
    let config = sdk_config().await;
    let quarantine = Arc::new(S3Objects::new(
        &config,
        saci_commerce_kit::env("QUARANTINE_BUCKET")?,
    ));
    let files_base = saci_commerce_kit::env_or("FILES_BASE_URL", "https://files.saci.art.br");
    let files: Arc<dyn UrlSigner> = match (
        std::env::var("FILES_KEY_PAIR_ID"),
        std::env::var("FILES_PRIVATE_KEY_PARAM"),
    ) {
        (Ok(key_pair), Ok(param)) => Arc::new(CloudFrontSigner::new(
            &files_base,
            &key_pair,
            &ssm::parameter(&config, &param).await?,
        )?),
        _ => Arc::new(DevUrlSigner::new(
            &files_base,
            saci_commerce_kit::env_or("SACI_ENVIRONMENT", "local").as_bytes(),
        )),
    };
    let media = Media {
        store: Arc::new(DynamoStore::from_env(&config, "TABLE")?),
        signer: quarantine.clone(),
        clock: Arc::new(SystemClock),
        private: Arc::new(S3Objects::new(
            &config,
            saci_commerce_kit::env("CUSTOMIZATIONS_BUCKET")?,
        )),
        files,
    };
    match function.as_str() {
        "api" => run_http(Arc::new(media)).await,
        "internal" => run_internal(Arc::new(media)).await,
        "assistant" => {
            run_internal(Arc::new(saci_commerce_kit::internal::Restricted {
                inner: Arc::new(media),
                ops: saci_media_api::customization::ASSISTANT_OPS,
            }))
            .await
        }
        "relay" => run_relay(&config).await,
        "pipeline" => {
            let pipeline = Arc::new(Pipeline {
                media,
                quarantine,
                cdn: Arc::new(S3Objects::new(
                    &config,
                    saci_commerce_kit::env("CDN_BUCKET")?,
                )),
                cdn_base_url: saci_commerce_kit::env_or("CDN_BASE_URL", "https://cdn.saci.art.br"),
                decoder: Decoder {
                    command: WorkerCommand::current_exe()?,
                    limits: Limits {
                        max_pixels: env_number("DECODER_MAX_PIXELS", Limits::default().max_pixels),
                        memory_bytes: env_number("DECODER_MEMORY_MB", 1024) * 1024 * 1024,
                        timeout: std::time::Duration::from_secs(env_number(
                            "DECODER_TIMEOUT_SECS",
                            20,
                        )),
                        ..Limits::default()
                    },
                },
            });
            let guardduty = saci_commerce_kit::env_or("MALWARE_SCAN", "none") == "guardduty";
            lambda_runtime::run(service_fn(move |event: LambdaEvent<Value>| {
                let pipeline = Arc::clone(&pipeline);
                async move {
                    for (key, malware) in objects(&event.payload, guardduty) {
                        if let Err(p) = pipeline.process(&key, malware).await {
                            // Falha passageira: a invocação falha e o gatilho tenta de novo.
                            return Err(Error::from(format!("{} {}", p.status, p.code)));
                        }
                    }
                    Ok::<_, Error>(())
                }
            }))
            .await
        }
        "events" => {
            let store = Arc::clone(&media.store);
            saci_commerce_kit::aws::lambda::run_consumer(
                store,
                vec![Arc::new(
                    saci_media_api::customization::DeliveredCustomizations(media),
                )],
                Arc::new(SystemClock),
            )
            .await
        }
        // Exclusão de conta (história 40): identity.privacy.*.v1 → <domínio>.privacy.fulfilled.v1.
        "privacy" => {
            let store = std::sync::Arc::clone(&media.store);
            saci_commerce_kit::aws::lambda::run_consumer(
                store,
                vec![std::sync::Arc::new(
                    saci_commerce_kit::privacy::PrivacyConsumer(media),
                )],
                std::sync::Arc::new(saci_commerce_kit::clock::SystemClock),
            )
            .await
        }
        other => Err(format!("SACI_FUNCTION desconhecida: {other}").into()),
    }
}

/// Chaves dos objetos e o veredito de malware de um evento.
///
/// - Notificação do S3 (`Records[].s3.object.key`): sem verificação (local), ou
///   ignorada quando a verificação é do GuardDuty (o resultado chega depois).
/// - Resultado do GuardDuty Malware Protection (EventBridge): `detail.s3ObjectDetails.objectKey`
///   e `detail.scanResultDetails.scanResultStatus` (`NO_THREATS_FOUND` ou `THREATS_FOUND`).
fn objects(event: &Value, guardduty: bool) -> Vec<(String, Option<bool>)> {
    if let Some(detail) = event.get("detail") {
        let key = detail["s3ObjectDetails"]["objectKey"]
            .as_str()
            .unwrap_or_default();
        let status = detail["scanResultDetails"]["scanResultStatus"]
            .as_str()
            .unwrap_or_default();
        return match status {
            "NO_THREATS_FOUND" => vec![(key.to_owned(), Some(false))],
            // Ameaça, ou sem veredito (tipo não suportado, falha): recusa por segurança.
            _ => vec![(key.to_owned(), Some(true))],
        };
    }
    if guardduty {
        return Vec::new();
    }
    event["Records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["s3"]["object"]["key"].as_str())
        .map(|k| (saci_commerce_kit::http::percent_decode(k), None))
        .collect()
}
