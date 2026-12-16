/**
 * # orders
 *
 * Domínio `orders` (proposta 5.8). A proposta prevê Aurora PostgreSQL para
 * relatórios; o começo usa DynamoDB com a mesma porta dos outros serviços
 * (ADR 0006), e os relatórios saem de exportações para o S3 quando o volume
 * pedir.
 */

module "domain" {
  source = "../../../../infra/aws/modules/domain"

  environment = var.environment
  region      = var.region
  domain      = "orders"
  # Exportação de dados (história 41): o preparo no bucket da conta Identity.
  privacy_exports = var.privacy_exports
  data_class      = "C2"

  tables = {
    main = { data_class = "C2", stream = true }
  }

  functions = {
    privacy  = { role = "privacy", description = "Exclusão de conta (história 40): a parte do domínio", timeout_seconds = 900, tables_write = ["main"], invoke_internal = true }
    api      = { role = "api", description = "orders-api: compras e vendas", tables_write = ["main"], invoke_internal = true }
    internal = { role = "internal", description = "Pedido do checkout e leituras de vendas para outros domínios", tables_write = ["main"], invoke_internal = true, invoke_principals = var.identity_privacy_callers }
    # História 08: a Caipora tem função própria, que só atende create_customization,
    # purchase_signals e support_orders (Restricted); o papel dela não invoca a orders-internal.
    assistant = { role = "assistant", description = "Operações da Caipora: create_customization, purchase_signals e support_orders", tables_write = ["main"], invoke_internal = true, invoke_principals = var.assistant_callers }
    progress  = { role = "progress", description = "Etiqueta, entrega, devolução e repasse por eventos", timeout_seconds = 30, tables_write = ["main"], invoke_internal = true }
    relay     = { role = "relay", description = "Outbox dos pedidos para o barramento", tables_read = ["main"] }
    sweeper   = { role = "sweeper", description = "Personalização vencida (história 08), prazo de devolução e lembrete de envio (história 09)", timeout_seconds = 120, tables_write = ["main"], invoke_internal = true }
    migrate   = { role = "migrate", description = "Compras e vendas de exemplo (fora de produção)", timeout_seconds = 300, tables_write = ["main"], invoke_internal = true }
  }

  routes = {
    "GET /v1/orders/me/purchases"            = { access = "user", function = "api" }
    "GET /v1/orders/me/purchases/{order_id}" = { access = "user", function = "api" }
    "GET /v1/orders/guest/{order_id}"        = { access = "mixed", function = "api" }
    "GET /v1/orders/me/sales"                = { access = "user", function = "api" }
    "GET /v1/orders/me/sales/{sale_id}"      = { access = "user", function = "api" }
    # Atendimento (história 09): início da produção e foto da reclamação.
    "POST /v1/orders/me/sales/{sale_id}/production"          = { access = "user", function = "api" }
    "GET /v1/orders/me/sales/{sale_id}/evidence/{upload_id}" = { access = "user", function = "api" }
    "POST /v1/orders/me/sales/{sale_id}/ready"               = { access = "user", function = "api" }
    "POST /v1/orders/me/sales/{sale_id}/shipment"            = { access = "user", function = "api" }
    # Pedido de personalização (história 08): conta ou comprovante (token opcional).
    "GET /v1/orders/me/customizations"                                          = { access = "user", function = "api" }
    "GET /v1/orders/customizations/{customization_id}"                          = { access = "mixed", function = "api" }
    "POST /v1/orders/customizations/{customization_id}/claim"                   = { access = "user", function = "api" }
    "POST /v1/orders/customizations/{customization_id}/acceptance"              = { access = "mixed", function = "api" }
    "POST /v1/orders/customizations/{customization_id}/cancel"                  = { access = "mixed", function = "api" }
    "GET /v1/orders/me/customization-requests"                                  = { access = "user", function = "api" }
    "GET /v1/orders/me/customization-requests/{customization_id}"               = { access = "user", function = "api" }
    "GET /v1/orders/me/customization-requests/{customization_id}/image"         = { access = "user", function = "api" }
    "POST /v1/orders/me/customization-requests/{customization_id}/response"     = { access = "user", function = "api" }
    "POST /v1/orders/me/customization-requests/{customization_id}/withdraw"     = { access = "user", function = "api" }
    "GET /v1/orders/me/sales/{sale_id}/customizations/{customization_id}/image" = { access = "user", function = "api" }
  }

  schedules = {
    sweeper = { function = "sweeper", expression = "rate(15 minutes)" }
  }

  subscriptions = {
    privacy = {
      function    = "privacy"
      description = "Exclusão de conta (história 40)"
      event_types = ["identity.privacy.requested.v1", "identity.privacy.cancelled.v1", "identity.privacy.execute.v1", "identity.privacy.export.v1"]
    }
    progress = {
      function    = "progress"
      description = "Ciclo das vendas"
      event_types = ["shipping.label.purchased.v1", "shipping.tracking.updated.v1", "shipping.return.updated.v1", "finance.payout.sent.v1", "identity.account.guest_orders_claimed.v1"]
    }
  }

  internal_targets = local.internal_targets
  sandbox_table    = local.sandbox_table
  seed_fixtures    = var.seed_fixtures

  lambda_zip               = var.lambda_zip
  lambda_architecture      = var.lambda_architecture
  lambda_extra_environment = var.lambda_extra_environment
  permissions_boundary_arn = var.permissions_boundary_arn
  log_retention_days       = var.log_retention_days
  alarm_topic_arn          = var.alarm_topic_arn
}

output "functions" {
  description = "Funções implantadas."
  value       = module.domain.function_names
}

output "deployment_trigger" {
  description = "Mudou: reimplante o estágio do API Gateway."
  value       = module.domain.deployment_trigger
}
