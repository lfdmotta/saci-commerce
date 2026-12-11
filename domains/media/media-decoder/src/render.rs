//! Decodificação, redução e reescrita em PNG (tarefa 13, S-12).
//!
//! A saída é um PNG **novo**, montado só com os pixels decodificados: EXIF
//! (com o GPS de quem fotografou), perfis de cor, comentários e bytes depois do
//! fim do arquivo ficam para trás. Imagem menor não é ampliada.
//!
//! | Versão | Maior aresta | Para |
//! | --- | --- | --- |
//! | `production` | até 3.840 px | o artesão, na comanda |
//! | `preview` | até 800 px | as telas |
//! | `model` | até 1.024 px e 1 MB | o validador (Gemini) |

use std::io::Cursor;

use image::codecs::png::PngEncoder;
use image::imageops::{self, FilterType};
use image::{ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, RgbaImage};

use crate::sniff::Kind;
use crate::{Limits, Rejection};

/// Maior aresta da versão de produção.
pub const PRODUCTION: u32 = 3_840;
/// Maior aresta da prévia.
pub const PREVIEW: u32 = 800;
/// Maior aresta da versão do modelo.
pub const MODEL: u32 = 1_024;
/// Maior arquivo da versão do modelo.
pub const MODEL_MAX_BYTES: usize = 1024 * 1024;

/// Um PNG pronto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Png {
    /// Largura.
    pub width: u32,
    /// Altura.
    pub height: u32,
    /// O arquivo.
    pub bytes: Vec<u8>,
}

/// As três versões.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Versions {
    /// Até 3.840 px.
    pub production: Png,
    /// Até 800 px.
    pub preview: Png,
    /// Até 1.024 px e 1 MB.
    pub model: Png,
}

/// Decodifica com o teto de memória e confere que as dimensões são as do
/// cabeçalho já conferido.
///
/// # Errors
///
/// `unreadable` quando o arquivo está corrompido, passa do teto ou mente no
/// cabeçalho.
pub fn decode(bytes: &[u8], kind: Kind, limits: &Limits) -> Result<RgbaImage, Rejection> {
    let format = match kind {
        Kind::Jpeg => ImageFormat::Jpeg,
        Kind::Png => ImageFormat::Png,
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut caps = image::Limits::default();
    caps.max_alloc = Some(limits.memory_bytes);
    reader.limits(caps);
    let image = reader.decode().map_err(|_| Rejection::Unreadable)?;
    if u64::from(image.width()) * u64::from(image.height()) > limits.max_pixels {
        return Err(Rejection::TooManyPixels);
    }
    Ok(image.into_rgba8())
}

/// As dimensões com a maior aresta até `side`, mantendo a proporção.
#[must_use]
pub fn fit_dims(width: u32, height: u32, side: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= side {
        return (width, height);
    }
    let scale = |v: u32| {
        let scaled = (u64::from(v) * u64::from(side) + u64::from(longest) / 2) / u64::from(longest);
        u32::try_from(scaled).unwrap_or(side).max(1)
    };
    (scale(width), scale(height))
}

/// A imagem com a maior aresta até `side` (sem ampliar).
#[must_use]
pub fn fit(image: &RgbaImage, side: u32) -> RgbaImage {
    let (w, h) = fit_dims(image.width(), image.height(), side);
    if (w, h) == image.dimensions() {
        image.clone()
    } else {
        imageops::resize(image, w, h, FilterType::Lanczos3)
    }
}

/// Um PNG novo, só com os pixels (RGBA, sem nenhum bloco auxiliar).
///
/// # Errors
///
/// `unreadable` se o codificador falhar.
pub fn encode(image: &RgbaImage) -> Result<Png, Rejection> {
    let mut bytes = Vec::new();
    PngEncoder::new(Cursor::new(&mut bytes))
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|_| Rejection::Unreadable)?;
    Ok(Png {
        width: image.width(),
        height: image.height(),
        bytes,
    })
}

/// A versão do modelo: até 1.024 px e, se o arquivo passar de 1 MB, menor a
/// cada volta até caber.
///
/// # Errors
///
/// `unreadable` se nem com 64 px coube (não acontece com imagem de verdade).
pub fn model(image: &RgbaImage) -> Result<(RgbaImage, Png), Rejection> {
    let mut side = MODEL;
    loop {
        let small = fit(image, side);
        let png = encode(&small)?;
        if png.bytes.len() <= MODEL_MAX_BYTES {
            return Ok((small, png));
        }
        side = side * 4 / 5;
        if side < 64 {
            return Err(Rejection::Unreadable);
        }
    }
}

/// As três versões e a imagem do modelo (para as medidas).
///
/// # Errors
///
/// `unreadable` se a codificação falhar.
pub fn versions(image: &RgbaImage) -> Result<(Versions, RgbaImage), Rejection> {
    let production = fit(image, PRODUCTION);
    let preview = encode(&fit(&production, PREVIEW))?;
    let (model_image, model) = model(&production)?;
    Ok((
        Versions {
            production: encode(&production)?,
            preview,
            model,
        },
        model_image,
    ))
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, Rgba};

    use super::*;

    fn rgba(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            Rgba([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8, 255])
        })
    }

    /// Os nomes dos blocos de um PNG, na ordem.
    fn chunks(png: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut pos = 8;
        while pos + 8 <= png.len() {
            let len =
                u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
            out.push(String::from_utf8_lossy(&png[pos + 4..pos + 8]).into_owned());
            pos += 12 + len;
        }
        out
    }

    /// JPEG com um APP1 de EXIF que traz coordenadas de GPS.
    fn jpeg_with_gps(w: u32, h: u32) -> Vec<u8> {
        let mut jpeg = Vec::new();
        DynamicImage::ImageRgba8(rgba(w, h))
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg)
            .unwrap_or_default();
        let exif = b"Exif\0\0MM\0*\0\0\0\x08GPSLatitude=-23.5505;GPSLongitude=-46.6333";
        let len = u16::try_from(exif.len() + 2).unwrap_or(u16::MAX);
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend_from_slice(&len.to_be_bytes());
        app1.extend_from_slice(exif);
        jpeg.splice(2..2, app1);
        jpeg
    }

    #[test]
    fn reduz_sem_ampliar_e_mantem_a_proporcao() {
        assert_eq!(fit_dims(6_000, 4_000, PRODUCTION), (3_840, 2_560));
        assert_eq!(fit_dims(4_000, 6_000, PREVIEW), (533, 800));
        assert_eq!(fit_dims(700, 600, PRODUCTION), (700, 600));
        assert_eq!(fit_dims(3_840, 10, PREVIEW), (800, 2));
        assert_eq!(fit_dims(100_000, 1, MODEL), (1_024, 1));
    }

    #[test]
    fn jpeg_com_gps_sai_png_sem_exif() -> Result<(), String> {
        let jpeg = jpeg_with_gps(900, 700);
        assert!(
            jpeg.windows(11).any(|w| w == b"GPSLatitude"),
            "o teste precisa do GPS na entrada"
        );
        let image = decode(&jpeg, Kind::Jpeg, &Limits::default()).map_err(Rejection::reason)?;
        let (v, _) = versions(&image).map_err(Rejection::reason)?;
        for png in [&v.production, &v.preview, &v.model] {
            assert!(png.bytes.starts_with(&[0x89, b'P', b'N', b'G']));
            assert!(!png.bytes.windows(4).any(|w| w == b"Exif" || w == b"GPSL"));
            assert_eq!(chunks(&png.bytes).first().map(String::as_str), Some("IHDR"));
            for c in chunks(&png.bytes) {
                assert!(matches!(c.as_str(), "IHDR" | "IDAT" | "IEND"), "bloco {c}");
            }
        }
        Ok(())
    }

    #[test]
    fn seis_mil_por_quatro_mil_vira_as_tres_versoes() -> Result<(), String> {
        let image = rgba(6_000, 4_000);
        let (v, model_image) = versions(&image).map_err(Rejection::reason)?;
        assert_eq!((v.production.width, v.production.height), (3_840, 2_560));
        assert_eq!((v.preview.width, v.preview.height), (800, 533));
        assert!(v.model.width <= MODEL && v.model.height <= MODEL);
        assert!(
            v.model.bytes.len() <= MODEL_MAX_BYTES,
            "{}",
            v.model.bytes.len()
        );
        assert_eq!(model_image.dimensions(), (v.model.width, v.model.height));
        Ok(())
    }

    #[test]
    fn png_com_bytes_depois_do_iend_sai_limpo() -> Result<(), String> {
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(rgba(800, 600))
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        png.extend_from_slice(b"<script>alert(1)</script> carga escondida");
        let image = decode(&png, Kind::Png, &Limits::default()).map_err(Rejection::reason)?;
        let (v, _) = versions(&image).map_err(Rejection::reason)?;
        for out in [&v.production, &v.preview, &v.model] {
            assert!(
                out.bytes.ends_with(&[0xAE, 0x42, 0x60, 0x82]),
                "termina no IEND"
            );
            assert!(!out.bytes.windows(8).any(|w| w == b"<script>"));
        }
        assert_eq!((v.production.width, v.production.height), (800, 600));
        Ok(())
    }

    #[test]
    fn transparencia_fica() -> Result<(), String> {
        let image = RgbaImage::from_pixel(700, 700, Rgba([0, 0, 0, 0]));
        let (v, _) = versions(&image).map_err(Rejection::reason)?;
        let back = image::load_from_memory(&v.preview.bytes).map_err(|e| e.to_string())?;
        assert_eq!(back.to_rgba8().get_pixel(10, 10)[3], 0);
        Ok(())
    }

    #[test]
    fn modelo_de_ruido_cabe_em_1_mb() -> Result<(), String> {
        // Ruído não comprime: a versão do modelo precisa ficar menor que 1.024 px.
        let mut seed = 0x2545_F491_u32;
        let noise = RgbaImage::from_fn(1_024, 1_024, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let b = seed.to_le_bytes();
            Rgba([b[0], b[1], b[2], 255])
        });
        let (_, png) = model(&noise).map_err(Rejection::reason)?;
        assert!(png.bytes.len() <= MODEL_MAX_BYTES);
        assert!(png.width < MODEL);
        Ok(())
    }

    #[test]
    fn corrompido_e_teto_de_memoria_viram_unreadable() {
        assert_eq!(
            decode(b"\x89PNG\r\n\x1a\nlixo", Kind::Png, &Limits::default()).err(),
            Some(Rejection::Unreadable)
        );
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(rgba(1_000, 1_000))
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap_or_default();
        let tight = Limits {
            memory_bytes: 1024 * 1024,
            ..Limits::default()
        };
        assert_eq!(
            decode(&png, Kind::Png, &tight).err(),
            Some(Rejection::Unreadable)
        );
    }
}
