environment              = "staging"
permissions_boundary_arn = "arn:aws:iam::<ACCOUNT_ID>:policy/saci-staging-service-boundary"
log_retention_days       = 90
# Até saci-identity e saci-payments existirem (plano de ação, etapas 2 e 3).
use_sandbox   = true
seed_fixtures = true

# Exportação de dados (história 41): o bucket e a chave da conta Identity
# (SSM /saci/staging/privacy/exports/{bucket,kms-key} de lá) e o CDN de onde as fotos são copiadas.
# privacy_exports = { bucket = "saci-staging-privacy-exports-<IDENTITY_ACCOUNT_ID>", kms_key_arn = "<ARN>", cdn_bucket = "<SSM /saci/staging/edge/bucket/cdn>" }
