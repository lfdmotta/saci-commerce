//! A esteira da imagem de personalização, no adaptador em memória (tarefas 10 a 15).

use std::io::Cursor;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::{ImageFormat, Rgba, RgbaImage};
use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::internal::InternalHandler;
use saci_commerce_kit::objects::{DevUploadSigner, DevUrlSigner, MemoryObjects, ObjectStore};
use saci_commerce_kit::store::MemoryStore;
use saci_media_api::Media;
use saci_media_api::customization::quarantine_key;
use saci_media_decoder::Limits;
use saci_media_decoder::worker::WorkerCommand;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::customization::Decoder;
use crate::{Pipeline, Verdict};

pub(crate) const OWNER: &str = "cnv_01JE8Q2V7M";

/// A esteira e os três armazenamentos: quarentena, CDN e privado.
pub(crate) struct Env {
    pub(crate) pipeline: Pipeline,
    pub(crate) quarantine: Arc<MemoryObjects>,
    pub(crate) cdn: Arc<MemoryObjects>,
    pub(crate) private: Arc<MemoryObjects>,
}

pub(crate) fn env() -> Env {
    let quarantine = Arc::new(MemoryObjects::new());
    let cdn = Arc::new(MemoryObjects::new());
    let private = Arc::new(MemoryObjects::new());
    let signer = DevUrlSigner::new("http://localhost:8787/dev", b"teste");
    let media = Media {
        store: Arc::new(MemoryStore::new()),
        signer: Arc::new(DevUploadSigner(signer.clone().with_prefix("uploads"))),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        private: private.clone(),
        files: Arc::new(signer.with_prefix("files")),
    };
    Env {
        pipeline: Pipeline {
            media,
            quarantine: quarantine.clone(),
            cdn: cdn.clone(),
            cdn_base_url: "https://cdn.saci.art.br".into(),
            decoder: Decoder {
                command: WorkerCommand::InProcess,
                limits: Limits::default(),
            },
        },
        quarantine,
        cdn,
        private,
    }
}

pub(crate) fn png_bytes(image: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap_or_default();
    out
}

/// Traço preto em fundo transparente.
pub(crate) fn line_art() -> Vec<u8> {
    png_bytes(&RgbaImage::from_fn(900, 700, |x, y| {
        if (x / 3 + y / 3) % 40 == 0 {
            Rgba([0, 0, 0, 255])
        } else {
            Rgba([0, 0, 0, 0])
        }
    }))
}

fn sha_b64(bytes: &[u8]) -> String {
    STANDARD.encode(Sha256::digest(bytes))
}

/// Pede o envio declarando `declared` e manda `sent`; devolve o id e o veredito.
pub(crate) async fn upload(
    e: &Env,
    content_type: &str,
    declared: &[u8],
    sent: &[u8],
) -> Result<(String, Option<Verdict>), String> {
    let out = e
        .pipeline
        .media
        .call(
            "create_customization_upload",
            json!({ "owner_ref": OWNER, "content_type": content_type,
                    "content_length": declared.len(), "checksum_sha256": sha_b64(declared) }),
        )
        .await
        .map_err(|p| p.code)?;
    let id = out["upload_id"].as_str().ok_or("sem id")?.to_owned();
    let key = quarantine_key(&id);
    e.quarantine
        .put(&key, sent.to_vec(), content_type)
        .await
        .map_err(|e| e.to_string())?;
    let verdict = e.pipeline.process(&key, None).await.map_err(|p| p.code)?;
    Ok((id, verdict))
}

pub(crate) async fn status(e: &Env, id: &str) -> Result<Value, String> {
    e.pipeline
        .media
        .call(
            "customization_upload_status",
            json!({ "owner_ref": OWNER, "upload_id": id }),
        )
        .await
        .map_err(|p| p.code)
}

#[tokio::test]
async fn png_valido_chega_a_pending_e_nada_no_cdn() -> Result<(), String> {
    let e = env();
    let png = line_art();
    let (id, verdict) = upload(&e, "image/png", &png, &png).await?;
    assert_eq!(verdict, Some(Verdict::Kept(900, 700)));
    assert_eq!(
        e.private.keys(),
        [
            format!("pending/{id}/model.png"),
            format!("pending/{id}/preview.png"),
            format!("pending/{id}/production.png"),
        ]
    );
    assert_eq!(e.cdn.keys(), Vec::<String>::new(), "nada no CDN público");
    assert_eq!(
        e.quarantine.keys(),
        Vec::<String>::new(),
        "a quarentena é limpa"
    );
    assert_eq!(
        status(&e, &id).await?,
        json!({ "upload_id": id, "status": "ready" })
    );
    Ok(())
}

#[tokio::test]
async fn outro_tamanho_ou_outro_hash_e_recusado() -> Result<(), String> {
    let e = env();
    let png = line_art();
    let mut longer = png.clone();
    longer.push(0);
    // Tamanho diferente do assinado.
    let (id, verdict) = upload(&e, "image/png", &png, &longer).await?;
    assert_eq!(verdict, Some(Verdict::Rejected("unreadable")));
    assert_eq!(status(&e, &id).await?["rejection_reason"], "unreadable");
    // Mesmo tamanho, outro conteúdo.
    let mut other = png.clone();
    if let Some(last) = other.last_mut() {
        *last ^= 0xFF;
    }
    let (_, verdict) = upload(&e, "image/png", &png, &other).await?;
    assert_eq!(verdict, Some(Verdict::Rejected("unreadable")));
    assert_eq!(e.private.keys(), Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn tipo_errado_antes_de_decodificar() -> Result<(), String> {
    let e = env();
    let png = line_art();
    // PNG declarado como JPEG.
    let (id, _) = upload(&e, "image/jpeg", &png, &png).await?;
    assert_eq!(
        status(&e, &id).await?["rejection_reason"],
        "unsupported-type"
    );
    // Texto renomeado.
    let text = b"isto e um texto, nao uma imagem".to_vec();
    let (id, _) = upload(&e, "image/png", &text, &text).await?;
    assert_eq!(
        status(&e, &id).await?["rejection_reason"],
        "unsupported-type"
    );
    // Pequena demais.
    let small = png_bytes(&RgbaImage::from_pixel(500, 900, Rgba([0, 0, 0, 255])));
    let (id, _) = upload(&e, "image/png", &small, &small).await?;
    assert_eq!(status(&e, &id).await?["rejection_reason"], "too-small");
    assert_eq!(e.private.keys(), Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn antivirus_recusa_como_infected() -> Result<(), String> {
    let e = env();
    let png = line_art();
    let out = e
        .pipeline
        .media
        .call(
            "create_customization_upload",
            json!({ "owner_ref": OWNER, "content_type": "image/png",
                    "content_length": png.len(), "checksum_sha256": sha_b64(&png) }),
        )
        .await
        .map_err(|p| p.code)?;
    let id = out["upload_id"].as_str().ok_or("sem id")?;
    let key = quarantine_key(id);
    e.quarantine
        .put(&key, png, "image/png")
        .await
        .map_err(|e| e.to_string())?;
    let verdict = e
        .pipeline
        .process(&key, Some(true))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(verdict, Some(Verdict::Rejected("infected")));
    assert_eq!(e.quarantine.keys(), Vec::<String>::new());
    Ok(())
}

/// A versão do modelo e as medidas.
async fn model(e: &Env, id: &str) -> Result<Value, String> {
    e.pipeline
        .media
        .call(
            "customization_image",
            json!({ "owner_ref": OWNER, "upload_id": id }),
        )
        .await
        .map_err(|p| p.code)
}

#[tokio::test]
async fn medidas_exatas_do_traco_em_fundo_transparente() -> Result<(), String> {
    let e = env();
    let png = line_art();
    let (id, _) = upload(&e, "image/png", &png, &png).await?;
    let out = model(&e, &id).await?;
    // 900 × 700 cabe em 1.024 px: as medidas são da própria imagem.
    let black = (0..900u32)
        .flat_map(|x| (0..700u32).map(move |y| (x, y)))
        .filter(|(x, y)| (x / 3 + y / 3) % 40 == 0)
        .count() as f64;
    let expected = ((1.0 - black / 630_000.0) * 10_000.0).round() / 10_000.0;
    assert_eq!(out["measures"]["transparent_fraction"], json!(expected));
    assert_eq!(out["measures"]["border_color"], "transparent");
    assert_eq!(out["measures"]["color_count"], 1);
    assert_eq!(out["measures"]["single_tone"], true);
    assert_eq!(out["qr_code"], json!({ "status": "none" }));
    assert_eq!(
        (out["width"].clone(), out["height"].clone()),
        (json!(900), json!(700))
    );
    assert_eq!(out["production"], json!({ "width": 900, "height": 700 }));
    assert_eq!(out["media_type"], "image/png");
    // O hash é o da versão entregue.
    let data = STANDARD
        .decode(out["data_base64"].as_str().ok_or("sem dados")?)
        .map_err(|e| e.to_string())?;
    assert_eq!(out["sha256"], crate::customization::sha256_hex(&data));
    assert!(data.len() <= 1024 * 1024);
    Ok(())
}

#[tokio::test]
async fn medidas_de_fundo_branco_e_de_foto() -> Result<(), String> {
    let e = env();
    let white = png_bytes(&RgbaImage::from_fn(800, 800, |x, _| {
        if x == 400 {
            Rgba([0, 0, 0, 255])
        } else {
            Rgba([255, 255, 255, 255])
        }
    }));
    let (id, _) = upload(&e, "image/png", &white, &white).await?;
    let m = model(&e, &id).await?["measures"].clone();
    assert_eq!(
        m,
        json!({ "transparent_fraction": 0.0, "border_color": "#ffffff", "color_count": 2, "single_tone": false })
    );
    let photo = png_bytes(&RgbaImage::from_fn(800, 800, |x, y| {
        Rgba([(x % 256) as u8, (y % 256) as u8, ((x * y) % 256) as u8, 255])
    }));
    let (id, _) = upload(&e, "image/png", &photo, &photo).await?;
    let m = model(&e, &id).await?["measures"].clone();
    assert_eq!(m["transparent_fraction"], 0.0);
    assert_eq!(m["border_color"], "mixed");
    assert!(m["color_count"].as_u64().unwrap_or(0) > 1_000);
    assert_eq!(m["single_tone"], false);
    Ok(())
}

#[tokio::test]
async fn imagem_recusada_ou_de_outra_conversa_nao_sai() -> Result<(), String> {
    let e = env();
    let small = png_bytes(&RgbaImage::from_pixel(100, 100, Rgba([0, 0, 0, 255])));
    let (id, _) = upload(&e, "image/png", &small, &small).await?;
    assert_eq!(model(&e, &id).await.err().as_deref(), Some("invalid-state"));
    let png = line_art();
    let (id, _) = upload(&e, "image/png", &png, &png).await?;
    let other = e
        .pipeline
        .media
        .call(
            "customization_image",
            json!({ "owner_ref": "cnv_outra", "upload_id": id }),
        )
        .await
        .map_err(|p| p.code);
    assert_eq!(other.err().as_deref(), Some("not-found"));
    Ok(())
}

/// Uma imagem de 800 px com um QR Code de verdade (6 px por módulo).
fn with_qr(data: &str) -> Vec<u8> {
    let Ok(code) = qrcode::QrCode::new(data.as_bytes()) else {
        return Vec::new();
    };
    let colors = code.to_colors();
    let n = code.width();
    png_bytes(&RgbaImage::from_fn(800, 800, |x, y| {
        let (mx, my) = (x as usize / 6, y as usize / 6);
        let dark = (4..4 + n).contains(&mx)
            && (4..4 + n).contains(&my)
            && colors[(my - 4) * n + (mx - 4)] == qrcode::Color::Dark;
        if dark {
            Rgba([0, 0, 0, 255])
        } else {
            Rgba([255, 255, 255, 255])
        }
    }))
}

#[tokio::test]
async fn qr_de_whatsapp_recusa_com_o_tipo_e_sem_o_conteudo() -> Result<(), String> {
    let e = env();
    let png = with_qr("https://wa.me/5500000000000");
    let (id, verdict) = upload(&e, "image/png", &png, &png).await?;
    assert_eq!(verdict, Some(Verdict::Rejected("qr-contact")));
    assert_eq!(
        status(&e, &id).await?,
        json!({ "upload_id": id, "status": "rejected", "rejection_reason": "qr-contact", "qr_contact_kind": "whatsapp" })
    );
    assert_eq!(e.private.keys(), Vec::<String>::new());
    // O conteúdo lido não fica no registro do envio.
    let stored = e
        .pipeline
        .media
        .store
        .get(&saci_media_api::upload_pk(&id), "META")
        .await
        .map_err(|e| e.to_string())?
        .ok_or("sem registro")?;
    let raw = stored.doc.to_string();
    assert!(
        !raw.contains("wa.me") && !raw.contains("5500000000000"),
        "{raw}"
    );
    Ok(())
}

#[tokio::test]
async fn qr_de_site_passa() -> Result<(), String> {
    let e = env();
    let png = with_qr("https://ateliebarrovivo.exemplo/colecao");
    let (id, _) = upload(&e, "image/png", &png, &png).await?;
    assert_eq!(
        model(&e, &id).await?["qr_code"],
        json!({ "status": "pass" })
    );
    Ok(())
}
