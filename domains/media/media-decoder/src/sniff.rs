//! Tipo e dimensões **antes** de decodificar (tarefa 11, S-12).
//!
//! O tipo sai dos bytes iniciais; o `Content-Type` e a extensão do cliente não
//! valem, e tipo diferente do declarado é recusado. Só JPEG e PNG: WebP, GIF,
//! SVG e o resto são `unsupported-type` (DT-10). Largura e altura saem só do
//! cabeçalho (o `IHDR` do PNG, o `SOF` do JPEG), lidos à mão, sem chamar
//! nenhum decodificador: uma bomba de descompressão é recusada antes de
//! alocar um byte de pixel.

use crate::{Limits, Rejection};

/// Os tipos aceitos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// JPEG.
    Jpeg,
    /// PNG.
    Png,
}

impl Kind {
    /// O `Content-Type`.
    #[must_use]
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

/// O tipo pelos bytes iniciais.
///
/// # Errors
///
/// `unsupported-type` quando não é JPEG nem PNG.
pub fn sniff(bytes: &[u8]) -> Result<Kind, Rejection> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Ok(Kind::Jpeg)
    } else if bytes.starts_with(&PNG_SIGNATURE) {
        Ok(Kind::Png)
    } else {
        Err(Rejection::UnsupportedType)
    }
}

fn be_u32(b: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(..4)?.try_into().ok()?))
}

fn be_u16(b: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(..2)?.try_into().ok()?))
}

/// Largura e altura do `IHDR`, o primeiro bloco do PNG.
fn png_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let ihdr = bytes.get(8..)?;
    if be_u32(ihdr)? != 13 || ihdr.get(4..8)? != b"IHDR" {
        return None;
    }
    Some((be_u32(ihdr.get(8..)?)?, be_u32(ihdr.get(12..)?)?))
}

/// Largura e altura do primeiro `SOF` do JPEG, pulando os segmentos antes dele.
fn jpeg_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut pos = 2;
    loop {
        // Bytes de preenchimento 0xFF antes do marcador.
        if *bytes.get(pos)? != 0xFF {
            return None;
        }
        while *bytes.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = *bytes.get(pos)?;
        pos += 1;
        match marker {
            // Marcadores sem tamanho.
            0x01 | 0xD0..=0xD7 => continue,
            // Fim da imagem ou início dos dados antes de um SOF: corrompido.
            0xD8..=0xDA => return None,
            _ => {}
        }
        let len = usize::from(be_u16(bytes.get(pos..)?)?);
        if len < 2 {
            return None;
        }
        // SOF0 a SOF15, menos DHT (C4), JPG (C8) e DAC (CC).
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let height = be_u16(bytes.get(pos + 3..)?)?;
            let width = be_u16(bytes.get(pos + 5..)?)?;
            return Some((u32::from(width), u32::from(height)));
        }
        pos += len;
    }
}

/// Largura e altura só pelo cabeçalho.
///
/// # Errors
///
/// `unreadable` quando o cabeçalho está quebrado ou diz zero pixel.
pub fn header_dims(bytes: &[u8], kind: Kind) -> Result<(u32, u32), Rejection> {
    let dims = match kind {
        Kind::Png => png_dims(bytes),
        Kind::Jpeg => jpeg_dims(bytes),
    };
    match dims {
        Some((w, h)) if w > 0 && h > 0 => Ok((w, h)),
        _ => Err(Rejection::Unreadable),
    }
}

/// Os tetos: primeiro o de pixels (uma bomba também tem lados grandes), depois
/// o lado mínimo.
///
/// # Errors
///
/// `too-many-pixels` ou `too-small`.
pub fn check_dims(width: u32, height: u32, limits: &Limits) -> Result<(), Rejection> {
    if u64::from(width) * u64::from(height) > limits.max_pixels {
        return Err(Rejection::TooManyPixels);
    }
    if width.min(height) < limits.min_side {
        return Err(Rejection::TooSmall);
    }
    Ok(())
}

/// Tudo o que se confere sem decodificar: tipo pelos bytes, tipo declarado,
/// dimensões do cabeçalho e tetos.
///
/// # Errors
///
/// O motivo da recusa.
pub fn precheck(
    bytes: &[u8],
    declared: &str,
    limits: &Limits,
) -> Result<(Kind, u32, u32), Rejection> {
    let kind = sniff(bytes)?;
    if kind.content_type() != declared {
        return Err(Rejection::UnsupportedType);
    }
    let (w, h) = header_dims(bytes, kind)?;
    check_dims(w, h, limits)?;
    Ok((kind, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Um PNG que só tem a assinatura e o `IHDR` (nada para decodificar).
    pub(crate) fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut out = PNG_SIGNATURE.to_vec();
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        out
    }

    /// Um JPEG que só tem um APP0 e o SOF0.
    fn jpeg_header(width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        out.extend_from_slice(&[0xFF, 0xE0, 0, 16]);
        out.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        out.extend_from_slice(&[0xFF, 0xC0, 0, 17, 8]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        out
    }

    #[test]
    fn tipo_pelos_bytes() {
        assert_eq!(sniff(&png_header(800, 800)), Ok(Kind::Png));
        assert_eq!(sniff(&jpeg_header(800, 800)), Ok(Kind::Jpeg));
        // Texto renomeado para .png.
        assert_eq!(sniff(b"isto e um texto"), Err(Rejection::UnsupportedType));
        // WebP válido (RIFF....WEBP).
        assert_eq!(
            sniff(b"RIFF\x24\0\0\0WEBPVP8 "),
            Err(Rejection::UnsupportedType)
        );
        assert_eq!(sniff(b"GIF89a"), Err(Rejection::UnsupportedType));
        assert_eq!(sniff(b"<svg/>"), Err(Rejection::UnsupportedType));
        assert_eq!(sniff(b""), Err(Rejection::UnsupportedType));
    }

    #[test]
    fn tipo_diferente_do_declarado_e_recusado() {
        let l = Limits::default();
        assert_eq!(
            precheck(&png_header(800, 800), "image/jpeg", &l),
            Err(Rejection::UnsupportedType)
        );
        assert_eq!(
            precheck(&jpeg_header(800, 800), "image/png", &l),
            Err(Rejection::UnsupportedType)
        );
        assert_eq!(
            precheck(&jpeg_header(800, 900), "image/jpeg", &l),
            Ok((Kind::Jpeg, 800, 900))
        );
    }

    #[test]
    fn dimensoes_so_pelo_cabecalho() {
        assert_eq!(
            header_dims(&png_header(1200, 900), Kind::Png),
            Ok((1200, 900))
        );
        assert_eq!(
            header_dims(&jpeg_header(1600, 1200), Kind::Jpeg),
            Ok((1600, 1200))
        );
        // Cabeçalho cortado ou zerado.
        assert_eq!(
            header_dims(&png_header(1200, 900)[..20], Kind::Png),
            Err(Rejection::Unreadable)
        );
        assert_eq!(
            header_dims(&png_header(0, 900), Kind::Png),
            Err(Rejection::Unreadable)
        );
        assert_eq!(
            header_dims(&[0xFF, 0xD8, 0xFF], Kind::Jpeg),
            Err(Rejection::Unreadable)
        );
        // Início dos dados (SOS) antes do SOF.
        assert_eq!(
            header_dims(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2], Kind::Jpeg),
            Err(Rejection::Unreadable)
        );
    }

    #[test]
    fn bomba_de_60000_px_recusada_sem_decodificar() {
        // O arquivo tem só o cabeçalho: se algo tentasse decodificar, daria
        // `unreadable`, e não `too-many-pixels`.
        let bomb = png_header(60_000, 60_000);
        assert_eq!(
            precheck(&bomb, "image/png", &Limits::default()),
            Err(Rejection::TooManyPixels)
        );
    }

    #[test]
    fn lado_minimo_e_limite_configuravel() {
        let l = Limits::default();
        assert_eq!(
            precheck(&png_header(500, 2_000), "image/png", &l),
            Err(Rejection::TooSmall)
        );
        assert_eq!(
            precheck(&png_header(600, 600), "image/png", &l),
            Ok((Kind::Png, 600, 600))
        );
        // Exatamente no limite de pixels passa; um a mais, não.
        let edge = Limits {
            max_pixels: 1_000_000,
            ..l
        };
        assert!(check_dims(1_000, 1_000, &edge).is_ok());
        assert_eq!(
            check_dims(1_000, 1_001, &edge),
            Err(Rejection::TooManyPixels)
        );
    }
}
