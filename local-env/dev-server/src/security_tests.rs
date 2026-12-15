//! Testes de segurança do envio direto (história 08, tarefa 72): o `PUT`
//! assinado do servidor de desenvolvimento faz as conferências que o S3 faz na
//! nuvem (assinatura, caminho, prazo e hash presos ao envio).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use saci_commerce_kit::http::Request;
use saci_commerce_kit::internal::InternalClient;
use serde_json::json;
use sha2::Digest as _;

use crate::wiring::{self, App};

const OWNER: &str = "cnv_01JE8Q2V7M";

async fn app() -> Result<App, String> {
    let (app, worker) = wiring::build("http://localhost:8787")?;
    tokio::spawn(worker.run());
    Ok(app)
}

/// Pede o envio e devolve o caminho depois de `/dev/` (com a consulta).
async fn ticket(app: &App, bytes: &[u8]) -> Result<String, String> {
    let out = app
        .internal
        .call(
            "media",
            "create_customization_upload",
            json!({
                "owner_ref": OWNER,
                "content_type": "image/png",
                "content_length": bytes.len(),
                "checksum_sha256": STANDARD.encode(sha2::Sha256::digest(bytes)),
            }),
        )
        .await
        .map_err(|p| p.code)?;
    let url = out["upload_url"].as_str().ok_or("sem upload_url")?;
    Ok(url
        .split_once("/dev/")
        .map(|(_, rest)| rest.to_owned())
        .ok_or("upload_url fora de /dev/")?)
}

async fn put(app: &App, rest: &str, body: &[u8]) -> u16 {
    let mut req = Request::new("PUT", &format!("/dev/{rest}"))
        .with_header("content-type", "image/png")
        .with_header(
            "x-amz-checksum-sha256",
            &STANDARD.encode(sha2::Sha256::digest(body)),
        );
    req.body = body.to_vec();
    let path = rest.split('?').next().unwrap_or_default().to_owned();
    super::dev_routes(app, &req, &path).await.status
}

#[tokio::test]
async fn envio_assinado_adulterado_e_recusado() -> Result<(), String> {
    let app = app().await?;
    let bytes = b"\x89PNG\r\n\x1a\n-imagem-de-teste".to_vec();
    let rest = ticket(&app, &bytes).await?;
    // Assinatura trocada.
    let forged = rest.replace("signature=", "signature=x");
    assert_eq!(put(&app, &forged, &bytes).await, 403);
    // Outro envio com a mesma assinatura.
    let other = rest.replacen("upl_", "upl_0", 1);
    assert_eq!(put(&app, &other, &bytes).await, 403);
    // Prazo estendido à mão.
    let later = rest.replacen("expires=", "expires=9", 1);
    assert_eq!(put(&app, &later, &bytes).await, 403);
    // O original passa.
    assert_eq!(put(&app, &rest, &bytes).await, 200);
    Ok(())
}

/// Outro arquivo no lugar do assinado. O `PUT` local confere o corpo com o
/// cabeçalho que o cliente manda; na nuvem, o S3 também prende o cabeçalho ao
/// valor assinado. Nos dois, a esteira confere o tamanho e o hash do envio e
/// recusa o arquivo trocado.
#[tokio::test]
async fn arquivo_trocado_e_recusado_pela_esteira() -> Result<(), String> {
    let app = app().await?;
    let bytes = b"\x89PNG\r\n\x1a\n-imagem-de-teste".to_vec();
    let rest = ticket(&app, &bytes).await?;
    let upload = rest
        .split('/')
        .find_map(|p| p.split('?').next().filter(|p| p.starts_with("upl_")))
        .ok_or("sem upl_")?
        .to_owned();
    let swapped = b"\x89PNG\r\n\x1a\n-outro-arquivo-maior".to_vec();
    assert_eq!(put(&app, &rest, &swapped).await, 200);
    let mut status = serde_json::Value::Null;
    for _ in 0..100 {
        status = app
            .internal
            .call(
                "media",
                "customization_upload_status",
                json!({ "owner_ref": OWNER, "upload_id": upload }),
            )
            .await
            .map_err(|p| p.code)?;
        if status["status"] != "pending" && status["status"] != "scanning" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(status["status"], "rejected", "{status}");
    assert_eq!(status["rejection_reason"], "unreadable", "{status}");
    Ok(())
}

#[tokio::test]
async fn envio_acima_de_15_mb_nem_e_assinado() -> Result<(), String> {
    let app = app().await?;
    let out = app
        .internal
        .call(
            "media",
            "create_customization_upload",
            json!({
                "owner_ref": OWNER,
                "content_type": "image/png",
                "content_length": 15 * 1024 * 1024 + 1,
                "checksum_sha256": STANDARD.encode(sha2::Sha256::digest(b"x")),
            }),
        )
        .await;
    assert_eq!(
        out.map_err(|p| p.code).err().as_deref(),
        Some("content-too-large")
    );
    Ok(())
}
