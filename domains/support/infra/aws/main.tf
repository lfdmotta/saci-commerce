/**
 * # support
 *
 * Domínio `support` (proposta 5.11). Textos de quem compra guardados
 * mascarados (S-23); retenção a definir com o jurídico (6.3: 5 anos, a validar).
 */

module "domain" {
  source = "../../../../infra/aws/modules/domain"

  environment = var.environment
  region      = var.region
  domain      = "support"
  # Exportação de dados (história 41): o preparo no bucket da conta Identity.
  privacy_exports = var.privacy_exports
  data_class      = "C2"

  tables = {
    main = { data_class = "C2", stream = true }
  }

  functions = {
    privacy  = { role = "privacy", description = "Exclusão de conta (história 40): a parte do domínio", timeout_seconds = 900, tables_write = ["main"], invoke_internal = true }
    api      = { role = "api", description = "support-api: chamados", tables_write = ["main"], invoke_internal = true }
    internal = { role = "internal", description = "Chamados para o painel, exclusão de conta e partes do atendimento para os avisos", tables_read = ["main"], invoke_principals = var.identity_privacy_callers }
    handoffs = { role = "handoffs", description = "Abre o chamado no repasse da Caipora", timeout_seconds = 30, tables_write = ["main"], invoke_internal = true }

    # Atendimento a quem compra (história 09).
    cases       = { role = "cases", description = "Atendimentos: rotas de quem comprou", timeout_seconds = 29, tables_write = ["main"], invoke_internal = true }
    assistant   = { role = "assistant", description = "Operações da Caipora: open_case, evaluate, request_human e case_context", timeout_seconds = 20, tables_write = ["main"], invoke_internal = true, invoke_principals = var.assistant_callers }
    case-events = { role = "case-events", description = "Mensagens da conversa e devoluções encerradas", timeout_seconds = 30, tables_write = ["main"], invoke_internal = true }
    sweeper     = { role = "sweeper", description = "Prazos, alertas e execuções a retomar, de 5 em 5 minutos", timeout_seconds = 240, tables_write = ["main"], invoke_internal = true, reserved_concurrency = 1 }

    relay   = { role = "relay", description = "Outbox dos chamados para o barramento", tables_read = ["main"] }
    migrate = { role = "migrate", description = "Chamados de exemplo (fora de produção)", timeout_seconds = 120, tables_write = ["main"] }
  }

  routes = {
    "GET /v1/support/me/tickets"                      = { access = "user", function = "api" }
    "GET /v1/support/me/tickets/{protocol}"           = { access = "user", function = "api" }
    "POST /v1/support/me/tickets/{protocol}/messages" = { access = "user", function = "api" }
    "POST /v1/support/me/tickets/{protocol}/resolve"  = { access = "user", function = "api" }

    # `mixed`: a conta no token ou o código de acompanhamento (`X-Case-Claim`),
    # conferido pela função. O protocolo sozinho nunca basta.
    "GET /v1/support/me/cases"                                        = { access = "user", function = "cases" }
    "POST /v1/support/cases/lookup"                                   = { access = "public", function = "cases" }
    "GET /v1/support/cases/{case_id}"                                 = { access = "mixed", function = "cases" }
    "POST /v1/support/cases/{case_id}/messages"                       = { access = "mixed", function = "cases" }
    "POST /v1/support/cases/{case_id}/human"                          = { access = "mixed", function = "cases" }
    "POST /v1/support/cases/{case_id}/solutions/{solution_id}/accept" = { access = "mixed", function = "cases" }
    "POST /v1/support/cases/{case_id}/reopen"                         = { access = "mixed", function = "cases" }
    "GET /v1/support/cases/{case_id}/receipts/{number}"               = { access = "mixed", function = "cases" }
    "GET /v1/support/cases/{case_id}/history"                         = { access = "mixed", function = "cases" }
  }

  schedules = {
    sweeper = { function = "sweeper", expression = "rate(5 minutes)" }
  }

  subscriptions = {
    case-events = {
      function    = "case-events"
      description = "Atendimento: conversa e devolução"
      event_types = ["assistant.case.advanced.v1", "orders.return.closed.v1"]
    }
    privacy = {
      function    = "privacy"
      description = "Exclusão de conta (história 40)"
      event_types = ["identity.privacy.requested.v1", "identity.privacy.cancelled.v1", "identity.privacy.execute.v1", "identity.privacy.export.v1"]
    }
    handoffs = { function = "handoffs", description = "Repasse da Caipora", event_types = ["assistant.handoff.requested.v1"] }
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
