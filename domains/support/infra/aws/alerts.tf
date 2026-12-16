/**
 * Alerta da equipe de atendimento (história 09, proposta 6.10 e 11).
 *
 * `support.case.escalated.v1` e `support.case.deadline_alert.v1` saem do
 * barramento direto para um tópico SNS próprio, cifrado. Os dois eventos não
 * têm nome, relato, pedido nem conta: só o protocolo, o tipo e o prazo.
 * Os inscritos (e-mail da equipe e da supervisão) entram por variável.
 */

data "aws_caller_identity" "current" {}

data "aws_ssm_parameter" "event_bus" {
  name = "/saci/${var.environment}/eventbus/name"
}

locals {
  alerts_name = "saci-${var.environment}-support-alerts"

  alerts = {
    escalated = {
      event_type  = "support.case.escalated.v1"
      description = "Atendimento passou para a equipe"
      filter      = {}
      paths       = { protocol = "$.detail.data.protocol", kind = "$.detail.data.kind", trigger = "$.detail.data.trigger", priority = "$.detail.data.priority", due = "$.detail.data.due_at" }
      template    = "\"Atendimento <protocol> (<kind>) passou para a equipe. Motivo: <trigger>. Prioridade: <priority>. Prazo: <due>.\""
    }
    deadline = {
      event_type  = "support.case.deadline_alert.v1"
      description = "Prazo do atendimento em 50%, 80% ou vencido"
      filter      = { data = { audience = ["team"] } }
      paths       = { protocol = "$.detail.data.protocol", kind = "$.detail.data.kind", percent = "$.detail.data.percent", due = "$.detail.data.due_at" }
      template    = "\"Atendimento <protocol> (<kind>) usou <percent>% do prazo. Vence em <due>.\""
    }
    overdue = {
      event_type  = "support.case.deadline_alert.v1"
      description = "Prazo do atendimento vencido: supervisão"
      filter      = { data = { audience = ["supervisor"] } }
      paths       = { protocol = "$.detail.data.protocol", kind = "$.detail.data.kind", due = "$.detail.data.due_at" }
      template    = "\"SUPERVISÃO: o prazo do atendimento <protocol> (<kind>) venceu em <due>.\""
    }
  }
}

module "alerts_key" {
  source = "../../../../../saci-boiuna/libs/terraform/aws/kms-key"
  # O LocalStack não separa chaves por uso: sem chave própria no local.
  count = var.environment == "local" ? 0 : 1

  alias       = local.alerts_name
  description = "Alertas do atendimento (sem dado pessoal)."
  data_class  = "C1"

  extra_policy_json = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Sid       = "EventBridgePublish"
      Effect    = "Allow"
      Principal = { Service = "events.amazonaws.com" }
      Action    = ["kms:Decrypt", "kms:GenerateDataKey*"]
      Resource  = "*"
      Condition = {
        StringEquals = { "aws:SourceAccount" = data.aws_caller_identity.current.account_id }
      }
    }]
  })
}

resource "aws_sns_topic" "alerts" {
  name              = local.alerts_name
  kms_master_key_id = one(module.alerts_key[*].arn)
}

resource "aws_cloudwatch_event_rule" "alerts" {
  for_each = local.alerts

  name           = "${local.alerts_name}-${each.key}"
  description    = each.value.description
  event_bus_name = data.aws_ssm_parameter.event_bus.value
  event_pattern = jsonencode(merge(
    { detail-type = [each.value.event_type] },
    each.value.filter == {} ? {} : { detail = each.value.filter },
  ))
}

resource "aws_cloudwatch_event_target" "alerts" {
  for_each = local.alerts

  rule           = aws_cloudwatch_event_rule.alerts[each.key].name
  event_bus_name = data.aws_ssm_parameter.event_bus.value
  arn            = aws_sns_topic.alerts.arn

  input_transformer {
    input_paths    = each.value.paths
    input_template = each.value.template
  }
}

data "aws_iam_policy_document" "alerts" {
  statement {
    sid       = "EventBridgeRulesPublish"
    actions   = ["sns:Publish"]
    resources = [aws_sns_topic.alerts.arn]
    principals {
      type        = "Service"
      identifiers = ["events.amazonaws.com"]
    }
    condition {
      test     = "ArnEquals"
      variable = "aws:SourceArn"
      values   = [for r in aws_cloudwatch_event_rule.alerts : r.arn]
    }
  }
}

resource "aws_sns_topic_policy" "alerts" {
  arn    = aws_sns_topic.alerts.arn
  policy = data.aws_iam_policy_document.alerts.json
}

resource "aws_sns_topic_subscription" "team" {
  for_each = toset(var.support_alert_emails)

  topic_arn = aws_sns_topic.alerts.arn
  protocol  = "email"
  endpoint  = each.value
}
