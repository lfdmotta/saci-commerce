//! `saci-orders`: as funções do domínio `orders` (ADR 0003).
//!
//! | `SACI_FUNCTION` | Gatilho | O que roda |
//! | --- | --- | --- |
//! | `api` | API Gateway (compras: `user`; pedido sem conta: `mixed`) | `/v1/orders` |
//! | `internal` | Invocação direta | pedido do checkout, vendas para `shipping`, `reviews`, `sellers`, `catalog` |
//! | `assistant` | Invocação direta pela Caipora | só `create_customization`, `purchase_signals` e `support_orders` ([`ASSISTANT_OPS`](saci_orders_api::customization::ASSISTANT_OPS)) |
//! | `progress` | Fila de `shipping.*`, `finance.payout.sent.v1` e `identity.account.guest_orders_claimed.v1` | etiqueta, entrega, devolução, repasse, pedidos de visitante para a conta |
//! | `sweeper` | Regra agendada (15 minutos) | pedidos de personalização vencidos (história 08), prazo de postagem da devolução e lembrete de envio (história 09) |
//! | `relay` | DynamoDB Streams | *outbox* → EventBridge |
//! | `privacy` | Fila dos `identity.privacy.*.v1` | a parte do domínio na exclusão de conta (história 40) |
//! | `migrate` | Terraform | compras e vendas de exemplo (fora de produção) |
//!
//! Variáveis: `TABLE`, `SACI_CURSOR_KEY_PARAM`, `SACI_ENVIRONMENT`, `SACI_SEED_FIXTURES`,
//! `INTERNAL_<ALVO>_FUNCTION`, `EVENT_BUS` e os prazos do pedido de personalização
//! (`CUSTOMIZATION_CONVERSATION_HOURS`, `CUSTOMIZATION_ARTISAN_HOURS`,
//! `CUSTOMIZATION_CUSTOMER_HOURS`; a soma não passa de 9 dias).

use std::sync::Arc;

use lambda_runtime::Error;
use saci_commerce_kit::aws::dynamodb::DynamoStore;
use saci_commerce_kit::aws::lambda::{
    cursors, init_telemetry, run_consumer, run_http, run_internal, run_relay, run_scheduled,
    run_task,
};
use saci_commerce_kit::aws::sdk_config;
use saci_commerce_kit::clock::{Clock, SystemClock};
use saci_orders_api::{GuestOrderClaim, Orders, ReturnProgress, SaleProgress};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let function = saci_commerce_kit::env("SACI_FUNCTION")?;
    init_telemetry(&format!("orders-{function}"));
    // Prazos fora do limite: a função não sobe (a imagem venceria antes em pending/).
    saci_orders_api::customization::Deadlines::configure_from_env()?;
    let config = sdk_config().await;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let store = Arc::new(DynamoStore::from_env(&config, "TABLE")?);
    let orders = Orders {
        store: store.clone(),
        internal: saci_commerce_sandbox::boot::internal_client(&config)?,
        clock: Arc::clone(&clock),
        cursors: cursors(&config).await?,
    };
    match function.as_str() {
        "api" => run_http(Arc::new(orders)).await,
        "internal" => run_internal(Arc::new(orders)).await,
        "assistant" => {
            run_internal(Arc::new(saci_commerce_kit::internal::Restricted {
                inner: Arc::new(orders),
                ops: saci_orders_api::customization::ASSISTANT_OPS,
            }))
            .await
        }
        "progress" => {
            run_consumer(
                store,
                vec![
                    Arc::new(SaleProgress(orders.clone())),
                    Arc::new(ReturnProgress(orders.clone())),
                    Arc::new(GuestOrderClaim(orders)),
                ],
                clock,
            )
            .await
        }
        "sweeper" => {
            let orders = Arc::new(orders);
            run_scheduled(move || {
                let orders = Arc::clone(&orders);
                async move {
                    let n = orders
                        .sweep_customizations()
                        .await
                        .map_err(|p| format!("{} {}", p.status, p.code))?;
                    let returns = orders
                        .sweep_returns()
                        .await
                        .map_err(|p| format!("{} {}", p.status, p.code))?;
                    let reminders = orders
                        .sweep_ship_reminders()
                        .await
                        .map_err(|p| format!("{} {}", p.status, p.code))?;
                    tracing::info!(
                        encerrados = n,
                        devolucoes = returns,
                        lembretes = reminders,
                        "varredura dos pedidos"
                    );
                    Ok(())
                }
            })
            .await
        }
        "relay" => run_relay(&config).await,
        "migrate" => {
            let fixtures = saci_commerce_kit::env_or("SACI_SEED_FIXTURES", "false") == "true";
            let orders = Arc::new(orders);
            run_task(move |_| {
                let orders = Arc::clone(&orders);
                async move {
                    let applied = saci_orders_api::seed::migrate(&orders, fixtures)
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
            let store = std::sync::Arc::clone(&orders.store);
            saci_commerce_kit::aws::lambda::run_consumer(
                store,
                vec![
                    std::sync::Arc::new(saci_commerce_kit::export::ExportConsumer {
                        exporter: orders.clone(),
                        target: saci_commerce_kit::aws::export::export_target(&config),
                    }),
                    std::sync::Arc::new(saci_commerce_kit::privacy::PrivacyConsumer(orders)),
                ],
                std::sync::Arc::new(saci_commerce_kit::clock::SystemClock),
            )
            .await
        }
        other => Err(format!("SACI_FUNCTION desconhecida: {other}").into()),
    }
}
