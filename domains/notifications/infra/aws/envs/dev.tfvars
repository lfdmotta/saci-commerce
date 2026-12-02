environment              = "dev"
permissions_boundary_arn = "arn:aws:iam::<ACCOUNT_ID>:policy/saci-dev-service-boundary"
use_sandbox              = true
seed_fixtures            = true

# Exportação de dados (história 41): o bucket e a chave da conta Identity
# (SSM /saci/dev/privacy/exports/{bucket,kms-key} de lá) e o CDN de onde as fotos são copiadas.
# privacy_exports = { bucket = "saci-dev-privacy-exports-<IDENTITY_ACCOUNT_ID>", kms_key_arn = "<ARN>", cdn_bucket = "<SSM /saci/dev/edge/bucket/cdn>" }
