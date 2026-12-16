//! `saci-support`: as funções do domínio `support` (ADR 0003).
//!
//! | `SACI_FUNCTION` | Gatilho | O que roda |
//! | --- | --- | --- |
//! | `api` | API Gateway | `/v1/support` |
//! | `internal` | Invocação direta | chamados abertos (painel) |
//! | `handoffs` | Fila de `assistant.handoff.requested.v1` | abre o chamado |
//! | `cases` | API Gateway | `/v1/support/cases` e `/me/cases` (história 09) |
//! | `assistant` | Invocação direta pela Caipora | só as [`ASSISTANT_OPS`](saci_support_api::ASSISTANT_OPS) |
//! | `case-events` | Fila de `assistant.case.advanced.v1` e `orders.return.closed.v1` | mensagens da conversa e devolução encerrada |
//! | `sweeper` | Regra agendada (5 minutos) | prazos, alertas e execuções a retomar |
//! | `relay` | DynamoDB Streams | *outbox* → EventBridge |
//! | `privacy` | Fila dos `identity.privacy.*.v1` | a parte do domínio na exclusão de conta (história 40) |
//! | `migrate` | Terraform | chamados de exemplo (fora de produção) |

use std::sync::Arc;

use lambda_runtime::Error;
use saci_commerce_kit::aws::dynamodb::DynamoStore;
use saci_commerce_kit::aws::lambda::{
    cursors, init_telemetry, run_consumer, run_http, run_internal, run_relay, run_scheduled,
    run_task,
};
use saci_commerce_kit::aws::sdk_config;
use saci_commerce_kit::clock::{Clock, SystemClock};
use saci_commerce_kit::internal::Restricted;
use saci_support_api::cases::execution::ClosedReturns;
use saci_support_api::cases::messages::CaseConversations;
use saci_support_api::rules::RuleStore;
use saci_support_api::{ASSISTANT_OPS, Handoffs, Support};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let function = saci_commerce_kit::env("SACI_FUNCTION")?;
    init_telemetry(&format!("support-{function}"));
    let config = sdk_config().await;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let store = Arc::new(DynamoStore::from_env(&config, "TABLE")?);
    let support = Support {
        store: store.clone(),
        internal: saci_commerce_sandbox::boot::internal_client(&config)?,
        clock: Arc::clone(&clock),
        cursors: cursors(&config).await?,
        // Regra inválida: a função não sobe.
        rules: Arc::new(RuleStore::embedded()?),
    };
    match function.as_str() {
        "api" | "cases" => run_http(Arc::new(support)).await,
        "assistant" => {
            run_internal(Arc::new(Restricted {
                inner: Arc::new(support),
                ops: ASSISTANT_OPS,
            }))
            .await
        }
        "case-events" => {
            let consumers: Vec<Arc<dyn saci_commerce_kit::events::Consumer>> = vec![
                Arc::new(CaseConversations(support.clone())),
                Arc::new(ClosedReturns(support)),
            ];
            run_consumer(store, consumers, clock).await
        }
        "sweeper" => {
            let support = Arc::new(support);
            run_scheduled(move || {
                let support = Arc::clone(&support);
                async move {
                    let swept = support
                        .sweep_cases()
                        .await
                        .map_err(|p| format!("{} {}", p.status, p.code))?;
                    tracing::info!(
                        vistos = swept.seen,
                        falhas = swept.failed,
                        "varredura dos atendimentos"
                    );
                    Ok(())
                }
            })
            .await
        }
        "internal" => run_internal(Arc::new(support)).await,
        "handoffs" => run_consumer(store, vec![Arc::new(Handoffs(support))], clock).await,
        "relay" => run_relay(&config).await,
        "migrate" => {
            let fixtures = saci_commerce_kit::env_or("SACI_SEED_FIXTURES", "false") == "true";
            let support = Arc::new(support);
            run_task(move |_| {
                let support = Arc::clone(&support);
                async move {
                    let applied = saci_support_api::migrate(&support, fixtures)
                        .await
                        .map_err(|p| format!("{} {}", p.status, p.code))?;
                    Ok(json!({ "applied": applied }))
                }
            })
            .await
        }
        // Exclusão de conta (história 40) e exportação de dados (história 41):
        // identity.privacy.*.v1 → <domínio>.privacy.fulfilled.v1 / .exported.v1.
        "privacy" => {
            let store = std::sync::Arc::clone(&support.store);
            saci_commerce_kit::aws::lambda::run_consumer(
                store,
                vec![
                    std::sync::Arc::new(saci_commerce_kit::export::ExportConsumer {
                        exporter: support.clone(),
                        target: saci_commerce_kit::aws::export::export_target(&config),
                    }),
                    std::sync::Arc::new(saci_commerce_kit::privacy::PrivacyConsumer(support)),
                ],
                std::sync::Arc::new(saci_commerce_kit::clock::SystemClock),
            )
            .await
        }
        other => Err(format!("SACI_FUNCTION desconhecida: {other}").into()),
    }
}
