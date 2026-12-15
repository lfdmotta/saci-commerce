//! Fotos de evidência na esteira (história 09, tarefa 8).

use std::io::Cursor;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::{DynamicImage, ImageFormat};
use saci_commerce_kit::internal::{InternalHandler, Restricted};
use saci_commerce_kit::objects::ObjectStore;
use saci_media_api::customization::quarantine_key;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::tests::{Env, env, line_art};
use crate::Verdict;

const CASE: &str = "cas_01JF2K";

fn request(case_id: &str, content_type: &str, bytes: &[u8]) -> Value {
    json!({
        "case_id": case_id, "content_type": content_type, "content_length": bytes.len(),
        "checksum_sha256": STANDARD.encode(Sha256::digest(bytes)),
    })
}

async fn call(e: &Env, op: &str, body: Value) -> Result<Value, String> {
    e.pipeline.media.call(op, body).await.map_err(|p| p.code)
}

async fn send(e: &Env, content_type: &str, bytes: &[u8]) -> Result<(String, Verdict), String> {
    let out = call(e, "create_case_upload", request(CASE, content_type, bytes)).await?;
    let id = out["upload_id"].as_str().ok_or("sem id")?.to_owned();
    let key = quarantine_key(&id);
    e.quarantine
        .put(&key, bytes.to_vec(), content_type)
        .await
        .map_err(|e| e.to_string())?;
    let verdict = e.pipeline.process(&key, None).await.map_err(|p| p.code)?;
    Ok((id, verdict.ok_or("sem veredito")?))
}

#[tokio::test]
async fn a_foto_entra_em_cases_sem_versao_do_modelo() -> Result<(), String> {
    let e = env();
    let (id, verdict) = send(&e, "image/png", &line_art()).await?;
    assert!(matches!(verdict, Verdict::Kept(..)));
    assert_eq!(
        e.private.keys(),
        [
            format!("customizations/cases/{id}/preview.png"),
            format!("customizations/cases/{id}/production.png"),
        ]
    );
    assert!(e.cdn.keys().is_empty() && e.quarantine.keys().is_empty());
    let status = json!({ "case_id": CASE, "upload_id": id });
    assert_eq!(
        call(&e, "case_upload_status", status).await?["status"],
        "ready"
    );
    // A foto não sai pela operação que alimenta o validador de imagem, nem de outro dono.
    for owner in [CASE, "cnv_1"] {
        let body = json!({ "owner_ref": owner, "upload_id": id });
        assert_eq!(
            call(&e, "customization_image", body).await,
            Err("not-found".into())
        );
    }
    let other = json!({ "case_id": "cas_outro", "upload_id": id });
    assert_eq!(
        call(&e, "case_upload_status", other).await,
        Err("not-found".into())
    );
    Ok(())
}

#[tokio::test]
async fn o_exif_some() -> Result<(), String> {
    let e = env();
    let mut jpeg = Vec::new();
    DynamicImage::new_rgb8(800, 700)
        .write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg)
        .map_err(|e| e.to_string())?;
    let exif = b"Exif\0\0GPSLatitude=-23.5505";
    let mut tagged = jpeg[..2].to_vec();
    tagged.extend([0xFF, 0xE1]);
    tagged.extend(
        u16::try_from(exif.len() + 2)
            .unwrap_or_default()
            .to_be_bytes(),
    );
    tagged.extend(exif);
    tagged.extend(&jpeg[2..]);
    let (_, verdict) = send(&e, "image/jpeg", &tagged).await?;
    assert_eq!(verdict, Verdict::Kept(800, 700));
    for key in e.private.keys() {
        let object = e.private.get(&key).await.map_err(|e| e.to_string())?;
        let bytes = object.ok_or("sem objeto")?.bytes;
        assert!(!bytes.windows(4).any(|w| w == b"Exif" || w == b"GPSL"));
    }
    Ok(())
}

#[tokio::test]
async fn a_sexta_foto_e_recusada_e_a_recusada_nao_conta() -> Result<(), String> {
    let e = env();
    let text = b"isto nao e uma imagem".to_vec();
    let (bad, verdict) = send(&e, "image/png", &text).await?;
    assert_eq!(verdict, Verdict::Rejected("unsupported-type"));
    let status = json!({ "case_id": CASE, "upload_id": bad });
    assert_eq!(
        call(&e, "case_upload_status", status).await?["rejection_reason"],
        "unsupported-type"
    );
    assert_eq!(e.private.keys(), [] as [std::string::String; 0]);
    let png = line_art();
    // Oito pedidos ao mesmo tempo: cinco vagas.
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let media = e.pipeline.media.clone();
        let body = request(CASE, "image/png", &png);
        tasks.push(tokio::spawn(async move {
            media
                .call("create_case_upload", body)
                .await
                .map_err(|p| p.code)
        }));
    }
    let mut refused = 0;
    for task in tasks {
        match task.await.map_err(|e| e.to_string())? {
            Ok(_) => {}
            Err(code) => {
                assert_eq!(code, "validation-failed");
                refused += 1;
            }
        }
    }
    assert_eq!(refused, 3);
    // Outro atendimento tem as próprias vagas.
    call(
        &e,
        "create_case_upload",
        request("cas_outro", "image/png", &png),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn recusa_tipo_tamanho_e_dono_invalidos() {
    let e = env();
    let png = line_art();
    for (case, kind, code) in [
        (CASE, "image/webp", "unsupported-media-type"),
        ("cnv_1", "image/png", "validation-failed"),
        ("cas_", "image/png", "validation-failed"),
        ("cas_a/../b", "image/png", "validation-failed"),
    ] {
        assert_eq!(
            call(&e, "create_case_upload", request(case, kind, &png)).await,
            Err(code.into())
        );
    }
    let mut big = request(CASE, "image/png", &png);
    big["content_length"] = json!(15 * 1024 * 1024 + 1);
    assert_eq!(
        call(&e, "create_case_upload", big).await,
        Err("content-too-large".into())
    );
}

#[tokio::test]
async fn o_endereco_vale_5_minutos_e_fica_registrado() -> Result<(), String> {
    let e = env();
    let (id, _) = send(&e, "image/png", &line_art()).await?;
    let ask = json!({ "case_id": CASE, "upload_id": id, "viewer": "stf_1" });
    let out = call(&e, "case_evidence_url", ask.clone()).await?;
    // O relógio do teste está em 2027-01-15T08:00:00Z.
    assert_eq!(out["expires_at"], "2027-01-15T08:05:00Z");
    assert!(
        out["url"]
            .as_str()
            .unwrap_or_default()
            .contains("/customizations/cases/")
    );
    let views = e
        .pipeline
        .media
        .store
        .query(saci_commerce_kit::store::Query::prefix(
            format!("CASE#{CASE}"),
            "VIEW#",
        ))
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(views.items.len(), 1);
    assert_eq!(views.items[0].doc["viewer"], "stf_1");
    let mut nobody = ask.clone();
    nobody["viewer"] = json!(" ");
    assert!(call(&e, "case_evidence_url", nobody).await.is_err());
    // A Caipora cria e acompanha o envio, mas não vê a foto.
    let assistant = Restricted {
        inner: std::sync::Arc::new(e.pipeline.media.clone()),
        ops: saci_media_api::customization::ASSISTANT_OPS,
    };
    for op in ["case_evidence_url", "discard_case_evidence"] {
        let refused = assistant.call(op, ask.clone()).await.map_err(|p| p.code);
        assert_eq!(refused, Err("forbidden".into()));
    }
    for op in saci_media_api::evidence::ASSISTANT_OPS {
        assert!(saci_media_api::customization::ASSISTANT_OPS.contains(op));
    }
    // Apagar tira os arquivos e o acesso. Repetir não falha.
    let case = json!({ "case_id": CASE });
    assert_eq!(
        call(&e, "discard_case_evidence", case.clone()).await?["discarded"],
        1
    );
    assert_eq!(
        call(&e, "discard_case_evidence", case).await?["discarded"],
        0
    );
    assert_eq!(e.private.keys(), [] as [std::string::String; 0]);
    assert_eq!(
        call(&e, "case_evidence_url", ask).await,
        Err("not-found".into())
    );
    Ok(())
}
