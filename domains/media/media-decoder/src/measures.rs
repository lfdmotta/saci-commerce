//! Medidas exatas da imagem, calculadas em código (tarefa 14, S-12).
//!
//! O validador (Gemini) recebe estas medidas junto da imagem, para não ter de
//! adivinhar o que dá para contar: "fundo transparente" e "traçado
//! monocromático" viram números. São calculadas na versão do modelo, a mesma
//! que ele vê.
//!
//! | Medida | Como |
//! | --- | --- |
//! | `transparent_fraction` | pixels com alfa abaixo de 255, sobre o total (4 casas) |
//! | `border_color` | a cor de 80% ou mais da moldura de 1 px: `#rrggbb`, `transparent` (alfa 0) ou `mixed` |
//! | `color_count` | cores distintas nos pixels opacos, com 5 bits por canal |
//! | `single_tone` | há pixel opaco e todos têm a mesma cor (5 bits por canal) |

use std::collections::{HashMap, HashSet};

use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};

/// Parte da moldura que define a cor da borda.
const BORDER_SHARE: f64 = 0.8;

/// As medidas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measures {
    /// Fração dos pixels com transparência (0 a 1, 4 casas).
    pub transparent_fraction: f64,
    /// `#rrggbb`, `transparent` ou `mixed`.
    pub border_color: String,
    /// Cores distintas nos pixels opacos.
    pub color_count: u32,
    /// Traçado de uma cor só.
    pub single_tone: bool,
}

/// A cor com 5 bits por canal (tira ruído de compressão).
fn quantize(p: Rgba<u8>) -> (u8, u8, u8) {
    (p[0] >> 3, p[1] >> 3, p[2] >> 3)
}

/// De volta a 8 bits (31 vira 255, 0 vira 0).
fn expand(v: u8) -> u8 {
    (v << 3) | (v >> 2)
}

/// O que conta na moldura.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Edge {
    Transparent,
    Color(u8, u8, u8),
    /// Semitransparente: não define cor nenhuma.
    Blend,
}

fn edge(p: Rgba<u8>) -> Edge {
    match p[3] {
        0 => Edge::Transparent,
        255 => {
            let (r, g, b) = quantize(p);
            Edge::Color(r, g, b)
        }
        _ => Edge::Blend,
    }
}

/// Os pixels da moldura de 1 px, cada um uma vez.
fn border(image: &RgbaImage) -> Vec<Rgba<u8>> {
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for x in 0..w {
        out.push(*image.get_pixel(x, 0));
        if h > 1 {
            out.push(*image.get_pixel(x, h - 1));
        }
    }
    for y in 1..h.saturating_sub(1) {
        out.push(*image.get_pixel(0, y));
        if w > 1 {
            out.push(*image.get_pixel(w - 1, y));
        }
    }
    out
}

fn border_color(image: &RgbaImage) -> String {
    let ring = border(image);
    let mut counts: HashMap<Edge, usize> = HashMap::new();
    for p in &ring {
        *counts.entry(edge(*p)).or_default() += 1;
    }
    let top = counts
        .into_iter()
        .filter(|(e, _)| *e != Edge::Blend)
        .max_by_key(|(_, n)| *n);
    match top {
        Some((kind, count)) if count as f64 >= BORDER_SHARE * ring.len() as f64 => match kind {
            Edge::Transparent => "transparent".into(),
            Edge::Color(red, green, blue) => {
                format!(
                    "#{:02x}{:02x}{:02x}",
                    expand(red),
                    expand(green),
                    expand(blue)
                )
            }
            Edge::Blend => "mixed".into(),
        },
        _ => "mixed".into(),
    }
}

/// Mede a imagem.
#[must_use]
pub fn measure(image: &RgbaImage) -> Measures {
    let total = u64::from(image.width()) * u64::from(image.height());
    let mut transparent = 0u64;
    let mut colors: HashSet<(u8, u8, u8)> = HashSet::new();
    for p in image.pixels() {
        if p[3] < 255 {
            transparent += 1;
        } else {
            colors.insert(quantize(*p));
        }
    }
    let fraction = if total == 0 {
        0.0
    } else {
        (transparent as f64 / total as f64 * 10_000.0).round() / 10_000.0
    };
    let color_count = u32::try_from(colors.len()).unwrap_or(u32::MAX);
    Measures {
        transparent_fraction: fraction,
        border_color: border_color(image),
        color_count,
        single_tone: color_count == 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAR: Rgba<u8> = Rgba([0, 0, 0, 0]);
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);
    const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);

    /// Traço preto em fundo transparente: um quadrado vazado de 2 px.
    fn line_art() -> RgbaImage {
        RgbaImage::from_fn(100, 100, |x, y| {
            let on_square = (20..80).contains(&x)
                && (20..80).contains(&y)
                && (!(22..78).contains(&x) || !(22..78).contains(&y));
            if on_square { BLACK } else { CLEAR }
        })
    }

    #[test]
    fn traco_preto_em_fundo_transparente() {
        let m = measure(&line_art());
        // Quadrado de 60 com borda de 2: 60² − 56² = 464 pixels pretos.
        assert_eq!(m.transparent_fraction, 0.9536);
        assert_eq!(m.border_color, "transparent");
        assert_eq!(m.color_count, 1);
        assert!(m.single_tone);
    }

    #[test]
    fn fundo_branco_opaco_com_desenho_preto() {
        let image = RgbaImage::from_fn(50, 40, |x, _| if x == 25 { BLACK } else { WHITE });
        let m = measure(&image);
        assert_eq!(m.transparent_fraction, 0.0);
        assert_eq!(m.border_color, "#ffffff");
        assert_eq!(m.color_count, 2);
        assert!(!m.single_tone);
    }

    #[test]
    fn foto_colorida() {
        let image = RgbaImage::from_fn(64, 64, |x, y| {
            Rgba([(x * 4) as u8, (y * 4) as u8, 128, 255])
        });
        let m = measure(&image);
        assert_eq!(m.transparent_fraction, 0.0);
        assert_eq!(m.border_color, "mixed");
        // 64 valores de 0 a 252 viram 32 níveis por canal: 32 × 32 cores.
        assert_eq!(m.color_count, 1_024);
        assert!(!m.single_tone);
    }

    #[test]
    fn ruido_de_compressao_nao_vira_cor_nova() {
        let image = RgbaImage::from_fn(10, 10, |x, _| {
            if x % 2 == 0 {
                Rgba([200, 30, 30, 255])
            } else {
                Rgba([203, 31, 28, 255])
            }
        });
        let m = measure(&image);
        assert_eq!(m.color_count, 1);
        assert!(m.single_tone);
        assert_eq!(m.border_color, "#ce1818");
    }

    #[test]
    fn borda_sem_predominancia_e_semitransparencia() {
        // Metade da moldura branca, metade transparente.
        let image = RgbaImage::from_fn(10, 10, |x, _| if x < 5 { WHITE } else { CLEAR });
        assert_eq!(measure(&image).border_color, "mixed");
        // Toda semitransparente: não define cor, e conta como transparente.
        let haze = RgbaImage::from_pixel(10, 10, Rgba([0, 0, 0, 128]));
        let m = measure(&haze);
        assert_eq!(m.border_color, "mixed");
        assert_eq!(m.transparent_fraction, 1.0);
        assert_eq!(m.color_count, 0);
        assert!(!m.single_tone, "sem pixel opaco não há traço");
    }

    #[test]
    fn imagens_minimas() {
        let one = RgbaImage::from_pixel(1, 1, BLACK);
        let m = measure(&one);
        assert_eq!((m.border_color.as_str(), m.color_count), ("#000000", 1));
        let line = RgbaImage::from_pixel(5, 1, WHITE);
        assert_eq!(border(&line).len(), 5);
        let empty = RgbaImage::new(0, 0);
        let m = measure(&empty);
        assert_eq!(
            (m.transparent_fraction, m.border_color.as_str()),
            (0.0, "mixed")
        );
    }
}
