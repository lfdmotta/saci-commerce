//! Operações internas da imagem de personalização (história 08).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::internal::InternalHandler;
use saci_commerce_kit::objects::{DevUploadSigner, DevUrlSigner, MemoryObjects};
use saci_commerce_kit::store::MemoryStore;
use serde_json::{Value, json};

use crate::Media;

/// Um `media` em memória, com o armazenamento privado devolvido à parte.
pub(crate) fn media() -> (Media, Arc<MemoryObjects>) {
    let private = Arc::new(MemoryObjects::new());
    let signer = DevUrlSigner::new("http://localhost:8787/dev", b"teste");
    (
        Media {
            store: Arc::new(MemoryStore::new()),
            signer: Arc::new(DevUploadSigner(signer.clone().with_prefix("uploads"))),
            clock: Arc::new(FixedClock::at(1_800_000_000)),
            private: private.clone(),
            files: Arc::new(signer.with_prefix("files")),
        },
        private,
    )
}

pub(crate) const OWNER: &str = "cnv_01JE8Q2V7M";
const SHA: &str = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

pub(crate) fn create_body(content_type: &str, length: u64, sha: &str) -> Value {
    json!({ "owner_ref": OWNER, "content_type": content_type, "content_length": length, "checksum_sha256": sha })
}

async fn code(m: &Media, op: &str, body: Value) -> String {
    match m.call(op, body).await {
        Ok(v) => format!("ok {v}"),
        Err(p) => p.code,
    }
}

#[tokio::test]
async fn cria_o_envio_com_tamanho_e_hash_presos() -> Result<(), String> {
    let (m, _) = media();
    let out = m
        .call(
            "create_customization_upload",
            create_body("image/png", 482_113, SHA),
        )
        .await
        .map_err(|p| p.code)?;
    let id = out["upload_id"].as_str().ok_or("sem id")?;
    assert!(id.starts_with("upl_"));
    assert!(
        out["upload_url"]
            .as_str()
            .is_some_and(|u| u.contains("quarantine/customizations/"))
    );
    assert_eq!(out["upload_headers"]["x-amz-checksum-sha256"], SHA);
    assert_eq!(out["upload_headers"]["Content-Type"], "image/png");
    assert!(out["expires_at"].is_string());
    let status = m
        .call(
            "customization_upload_status",
            json!({ "owner_ref": OWNER, "upload_id": id }),
        )
        .await
        .map_err(|p| p.code)?;
    assert_eq!(status, json!({ "upload_id": id, "status": "pending" }));
    Ok(())
}

#[tokio::test]
async fn recusas_na_criacao() {
    let (m, _) = media();
    for (body, expected) in [
        (create_body("image/webp", 10, SHA), "unsupported-media-type"),
        (
            create_body("image/svg+xml", 10, SHA),
            "unsupported-media-type",
        ),
        (create_body("image/png", 0, SHA), "content-too-large"),
        (
            create_body("image/png", 15 * 1024 * 1024 + 1, SHA),
            "content-too-large",
        ),
        (
            create_body("image/png", 10, "nao-e-hash"),
            "validation-failed",
        ),
        (
            json!({ "owner_ref": "acc_1", "content_type": "image/png", "content_length": 10, "checksum_sha256": SHA }),
            "validation-failed",
        ),
    ] {
        assert_eq!(
            code(&m, "create_customization_upload", body.clone()).await,
            expected,
            "{body}"
        );
    }
    // Exatamente 15 MB passa.
    assert!(
        code(
            &m,
            "create_customization_upload",
            create_body("image/jpeg", 15 * 1024 * 1024, SHA)
        )
        .await
        .starts_with("ok")
    );
}

#[tokio::test]
async fn limite_por_conversa() {
    let (m, _) = media();
    for _ in 0..crate::customization::MAX_PER_HOUR {
        assert!(
            code(
                &m,
                "create_customization_upload",
                create_body("image/png", 10, SHA)
            )
            .await
            .starts_with("ok")
        );
    }
    assert_eq!(
        code(
            &m,
            "create_customization_upload",
            create_body("image/png", 10, SHA)
        )
        .await,
        "rate-limited"
    );
}

#[tokio::test]
async fn envio_de_outra_conversa_e_404() -> Result<(), String> {
    let (m, _) = media();
    let out = m
        .call(
            "create_customization_upload",
            create_body("image/png", 10, SHA),
        )
        .await
        .map_err(|p| p.code)?;
    let id = out["upload_id"].clone();
    assert_eq!(
        code(
            &m,
            "customization_upload_status",
            json!({ "owner_ref": "cnv_outra", "upload_id": id })
        )
        .await,
        "not-found"
    );
    assert_eq!(
        code(
            &m,
            "customization_upload_status",
            json!({ "owner_ref": OWNER, "upload_id": "upl_inexistente" })
        )
        .await,
        "not-found"
    );
    Ok(())
}

#[tokio::test]
async fn foto_de_anuncio_nao_responde_como_personalizacao() -> Result<(), String> {
    let (m, _) = media();
    // Um envio de foto de anúncio (sem dona de conversa).
    let record = crate::UploadRecord {
        upload_id: "upl_foto".into(),
        storefront_id: "stf_1".into(),
        purpose: "listing-photo".into(),
        content_type: "image/png".into(),
        content_length: 10,
        checksum_sha256: SHA.into(),
        key: "quarantine/stf_1/upl_foto".into(),
        status: "ready".into(),
        public_url: None,
        width: None,
        height: None,
        rejection_reason: None,
        created_at: "2026-12-10T00:00:00Z".into(),
        updated_at: None,
        customization: None,
    };
    m.finish(record).await.map_err(|p| p.code)?;
    assert_eq!(
        code(
            &m,
            "customization_upload_status",
            json!({ "owner_ref": OWNER, "upload_id": "upl_foto" })
        )
        .await,
        "not-found"
    );
    Ok(())
}
