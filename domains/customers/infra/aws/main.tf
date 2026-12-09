/**
 * # customers
 *
 * Domínio `customers` (proposta 5.2). Guarda nome preferido, referência do
 * endereço no cofre e favoritos (C2); CPF, contato e endereço ficam no cofre
 * do `saci-identity` (D9).
 */

module "domain" {
  source = "../../../../infra/aws/modules/domain"

  environment = var.environment
  region      = var.region
  domain      = "customers"
  # Exportação de dados (história 41): o preparo no bucket da conta Identity.
  privacy_exports = var.privacy_exports
  data_class      = "C2"

  tables = {
    main = { data_class = "C2", stream = true }
  }

  functions = {
    privacy  = { role = "privacy", description = "Exclusão de conta (história 40): a parte do domínio", timeout_seconds = 900, tables_write = ["main"], invoke_internal = true }
    relay    = { role = "relay", description = "Outbox (o privacy.fulfilled.v1) para o barramento", tables_read = ["main"] }
    api      = { role = "api", description = "customers-api: perfil, endereço, favoritos, novidades", tables_write = ["main"], invoke_internal = true }
    profiles = { role = "profiles", description = "Perfil criado na conta verificada", tables_write = ["main"], invoke_internal = true }
    # Favoritos e preferência de personalização para a Caipora (história 07).
    internal = { role = "internal", description = "Favoritos e personalização para o assistant", tables_read = ["main"], invoke_principals = var.assistant_callers }
  }

  routes = {
    "GET /v1/customers/me"                           = { access = "user", function = "api" }
    "PATCH /v1/customers/me"                         = { access = "user", function = "api" }
    "PUT /v1/customers/me/address"                   = { access = "user", function = "api" }
    "GET /v1/customers/me/favorites"                 = { access = "user", function = "api" }
    "PUT /v1/customers/me/favorites/{listing_id}"    = { access = "user", function = "api" }
    "DELETE /v1/customers/me/favorites/{listing_id}" = { access = "user", function = "api" }
    "POST /v1/customers/newsletter-subscriptions"    = { access = "public", function = "api" }
  }

  subscriptions = {
    privacy = {
      function    = "privacy"
      description = "Exclusão de conta (história 40)"
      event_types = ["identity.privacy.requested.v1", "identity.privacy.cancelled.v1", "identity.privacy.execute.v1", "identity.privacy.export.v1"]
    }
    profiles = { function = "profiles", description = "Conta verificada", event_types = ["identity.account.verified.v1"] }
  }

  internal_targets = local.internal_targets
  sandbox_table    = local.sandbox_table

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
