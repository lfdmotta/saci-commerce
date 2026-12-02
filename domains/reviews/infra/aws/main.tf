/**
 * # reviews
 *
 * Domínio `reviews` (proposta 5.12). A proposta (3.1) permite nascer junto do
 * catálogo; aqui já nasce separado (tabela, chave e papéis próprios), porque o
 * custo é o mesmo e a fronteira de dados fica explícita desde o início.
 */

module "domain" {
  source = "../../../../infra/aws/modules/domain"

  environment = var.environment
  region      = var.region
  domain      = "reviews"
  # Exportação de dados (história 41): o preparo no bucket da conta Identity.
  privacy_exports = var.privacy_exports
  data_class      = "C2"

  tables = {
    main = { data_class = "C2", stream = true }
  }

  functions = {
    privacy = { role = "privacy", description = "Exclusão de conta (história 40): a parte do domínio", timeout_seconds = 900, tables_write = ["main"], invoke_internal = true }
    relay   = { role = "relay", description = "Outbox (o privacy.fulfilled.v1) para o barramento", tables_read = ["main"] }
    api     = { role = "api", description = "reviews-api: avaliações e resumo", tables_write = ["main"], invoke_internal = true }
    migrate = { role = "migrate", description = "Avaliações de exemplo (fora de produção)", timeout_seconds = 300, tables_write = ["main"] }
  }

  routes = {
    "GET /v1/reviews/storefronts/{url_name}" = { access = "public", function = "api" }
    "POST /v1/reviews/me/reviews"            = { access = "user", function = "api" }
  }

  subscriptions = {
    privacy = {
      function    = "privacy"
      description = "Exclusão de conta (história 40)"
      event_types = ["identity.privacy.requested.v1", "identity.privacy.cancelled.v1", "identity.privacy.execute.v1", "identity.privacy.export.v1"]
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
