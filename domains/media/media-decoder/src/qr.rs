//! Leitura do QR Code (tarefa 15, S-21).
//!
//! A esteira procura QR Codes na imagem, lê o conteúdo em código e classifica:
//!
//! | Resultado | Quando |
//! | --- | --- |
//! | **passa** | endereço de site, ou texto sem contato nem dado pessoal |
//! | **não passa** (`qr-contact`) | WhatsApp (inclusive `wa.me`), telefone, e-mail, cartão de contato, endereço, rede social ou CPF |
//! | **ilegível** (`qr-unreadable`) | achou o QR Code e não conseguiu ler |
//!
//! O conteúdo lido não sai desta função: não é guardado, não vai para log nem
//! para ninguém. Sai só a classificação. O servidor nunca abre o link.

use image::RgbaImage;

use crate::{ContactKind, Rejection};

/// O que a imagem tem de QR Code, quando passa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrOutcome {
    /// Nenhum QR Code.
    None,
    /// QR Code sem contato nem dado pessoal.
    Pass,
}

impl QrOutcome {
    /// O nome no contrato.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pass => "pass",
        }
    }
}

/// Luminância sobre fundo branco (o transparente vira branco).
fn luma(pixel: image::Rgba<u8>) -> u8 {
    let [red, green, blue, alpha] = pixel.0;
    let light = (299 * u32::from(red) + 587 * u32::from(green) + 114 * u32::from(blue)) / 1_000;
    let alpha = u32::from(alpha);
    u8::try_from((light * alpha + 255 * (255 - alpha)) / 255).unwrap_or(u8::MAX)
}

/// Procura e classifica os QR Codes da imagem.
///
/// # Errors
///
/// `qr-contact` (com o tipo) ou `qr-unreadable`.
pub fn scan(image: &RgbaImage) -> Result<QrOutcome, Rejection> {
    let (w, h) = image.dimensions();
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(w as usize, h as usize, |x, y| {
            luma(*image.get_pixel(x as u32, y as u32))
        });
    let grids = prepared.detect_grids();
    if grids.is_empty() {
        return Ok(QrOutcome::None);
    }
    for grid in grids {
        let Ok((_, content)) = grid.decode() else {
            return Err(Rejection::QrUnreadable);
        };
        if let Some(kind) = classify(&content) {
            return Err(Rejection::QrContact(kind));
        }
    }
    Ok(QrOutcome::Pass)
}

/// Domínios de redes sociais.
const SOCIAL: [&str; 14] = [
    "instagram.com",
    "instagr.am",
    "facebook.com",
    "fb.com",
    "fb.me",
    "m.me",
    "tiktok.com",
    "twitter.com",
    "x.com",
    "t.me",
    "telegram.me",
    "linkedin.com",
    "threads.net",
    "kwai.com",
];

/// Palavras que abrem um endereço de rua.
const STREET: [&str; 9] = [
    "rua ",
    "r. ",
    "avenida ",
    "av. ",
    "travessa ",
    "rodovia ",
    "estrada ",
    "alameda ",
    "praça ",
];

/// O domínio de uma URL (`https://www.x.com/a` → `x.com`), quando é URL.
fn host(text: &str) -> Option<&str> {
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))?;
    let host = rest
        .split(['/', '?', '#'])
        .next()?
        .rsplit('@')
        .next()?
        .split(':')
        .next()?;
    Some(host.strip_prefix("www.").unwrap_or(host))
}

/// O domínio é `domain` ou um subdomínio dele.
fn is_domain(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Sequências de dígitos, aceitando `.`, `-`, `/`, `(`, `)`, `+` e espaço no meio.
fn digit_runs(text: &str) -> Vec<Vec<u8>> {
    let mut runs = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    for c in text.chars() {
        if let Some(d) = c.to_digit(10) {
            cur.push(u8::try_from(d).unwrap_or(0));
        } else if !matches!(c, '.' | '-' | '/' | ' ' | '(' | ')' | '+') && !cur.is_empty() {
            runs.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }
    runs
}

/// Dígito verificador do CPF.
fn cpf_digit(digits: &[u8]) -> u8 {
    let n = u32::try_from(digits.len()).unwrap_or(0);
    let sum: u32 = digits
        .iter()
        .zip((2..=n + 1).rev())
        .map(|(d, w)| u32::from(*d) * w)
        .sum();
    u8::try_from(sum * 10 % 11 % 10).unwrap_or(0)
}

/// Onze dígitos com os verificadores certos (e não todos iguais).
fn is_cpf(d: &[u8]) -> bool {
    d.len() == 11
        && !d.iter().all(|x| *x == d[0])
        && cpf_digit(&d[..9]) == d[9]
        && cpf_digit(&d[..10]) == d[10]
}

/// CEP (`01310-100`), sem dígito colado antes nem depois.
fn has_cep(text: &str) -> bool {
    let b = text.as_bytes();
    let digit = |i: Option<usize>| i.and_then(|i| b.get(i)).is_some_and(u8::is_ascii_digit);
    (0..b.len().saturating_sub(8)).any(|i| {
        let w = &b[i..i + 9];
        w[..5].iter().all(u8::is_ascii_digit)
            && w[5] == b'-'
            && w[6..].iter().all(u8::is_ascii_digit)
            && !digit(i.checked_sub(1))
            && !digit(Some(i + 9))
    })
}

/// A classificação do conteúdo de um QR Code: o tipo de contato, ou `None`
/// quando passa.
#[must_use]
pub fn classify(content: &str) -> Option<ContactKind> {
    let text = content.trim().to_lowercase();
    if text.contains("wa.me") || text.contains("whatsapp") || text.contains("wa.link") {
        return Some(ContactKind::Whatsapp);
    }
    if text.starts_with("begin:vcard")
        || text.starts_with("mecard:")
        || text.starts_with("bizcard:")
    {
        return Some(ContactKind::Vcard);
    }
    if text.starts_with("mailto:") || text.starts_with("matmsg:") || text.starts_with("smtp:") {
        return Some(ContactKind::Email);
    }
    if ["tel:", "sms:", "smsto:", "mms:", "facetime:"]
        .iter()
        .any(|p| text.starts_with(p))
    {
        return Some(ContactKind::Phone);
    }
    if text.starts_with("geo:") || text.contains("maps.google.") || text.contains("goo.gl/maps") {
        return Some(ContactKind::Address);
    }
    if let Some(host) = host(&text) {
        if SOCIAL.iter().any(|d| is_domain(host, d)) {
            return Some(ContactKind::Social);
        }
        // Um site: passa, sem olhar o caminho (o servidor nunca abre o link).
        return None;
    }
    // Texto livre.
    let runs = digit_runs(&text);
    if runs.iter().any(|r| r.windows(11).any(is_cpf)) {
        return Some(ContactKind::Cpf);
    }
    if text.split_whitespace().any(|w| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '@' && c != '.');
        let at = w.find('@');
        at.is_some_and(|i| i > 0 && w[i + 1..].contains('.'))
    }) {
        return Some(ContactKind::Email);
    }
    if text
        .split_whitespace()
        .any(|w| w.starts_with('@') && w.len() > 2)
    {
        return Some(ContactKind::Social);
    }
    if has_cep(&text) || (STREET.iter().any(|s| text.contains(s)) && !runs.is_empty()) {
        return Some(ContactKind::Address);
    }
    if runs.iter().any(|r| r.len() >= 8) {
        return Some(ContactKind::Phone);
    }
    None
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    /// Um QR Code de verdade, desenhado no próprio teste (4 px por módulo,
    /// margem de 4 módulos).
    fn qr_image(data: &str) -> RgbaImage {
        let Ok(code) = qrcode::QrCode::new(data.as_bytes()) else {
            return RgbaImage::new(1, 1);
        };
        let colors = code.to_colors();
        let n = code.width();
        let (module, quiet) = (4usize, 4usize);
        let side = u32::try_from((n + 2 * quiet) * module).unwrap_or(1);
        RgbaImage::from_fn(side, side, |x, y| {
            let (mx, my) = (x as usize / module, y as usize / module);
            let dark = mx >= quiet
                && my >= quiet
                && mx < quiet + n
                && my < quiet + n
                && colors[(my - quiet) * n + (mx - quiet)] == qrcode::Color::Dark;
            if dark {
                Rgba([0, 0, 0, 255])
            } else {
                Rgba([255, 255, 255, 255])
            }
        })
    }

    #[test]
    fn qr_de_site_passa() {
        assert_eq!(
            scan(&qr_image("https://ateliebarrovivo.exemplo/colecao")),
            Ok(QrOutcome::Pass)
        );
    }

    #[test]
    fn qr_de_wa_me_nao_passa() {
        assert_eq!(
            scan(&qr_image("https://wa.me/5500000000000")),
            Err(Rejection::QrContact(ContactKind::Whatsapp))
        );
    }

    #[test]
    fn qr_de_vcard_nao_passa() {
        let vcard = "BEGIN:VCARD\nVERSION:3.0\nFN:Pessoa Ficticia\nEND:VCARD";
        assert_eq!(
            scan(&qr_image(vcard)),
            Err(Rejection::QrContact(ContactKind::Vcard))
        );
    }

    #[test]
    fn qr_ilegivel_e_recusado() {
        // Um QR Code com o miolo apagado: as três âncoras ficam, os dados não.
        let mut image = qr_image("https://ateliebarrovivo.exemplo/uma-pagina-com-texto-longo");
        let side = image.width();
        for y in side * 2 / 5..side * 3 / 5 {
            for x in 0..side {
                image.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        for x in side * 2 / 5..side * 3 / 5 {
            for y in 0..side {
                image.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
        assert_eq!(scan(&image), Err(Rejection::QrUnreadable));
    }

    #[test]
    fn imagem_sem_qr() {
        let blank = RgbaImage::from_pixel(200, 200, Rgba([255, 255, 255, 255]));
        assert_eq!(scan(&blank), Ok(QrOutcome::None));
        let clear = RgbaImage::from_pixel(200, 200, Rgba([0, 0, 0, 0]));
        assert_eq!(scan(&clear), Ok(QrOutcome::None));
    }

    #[test]
    fn classificacao_do_conteudo() {
        use ContactKind::*;
        // Os números de telefone e o CPF dos testes são inventados; o CPF
        // válido é montado na hora.
        let mut cpf = vec![1, 2, 3, 4, 5, 6, 7, 8, 9];
        cpf.push(cpf_digit(&cpf));
        cpf.push(cpf_digit(&cpf));
        let cpf: String = cpf.iter().map(|d| char::from(b'0' + d)).collect();
        for (content, expected) in [
            ("https://api.whatsapp.com/send?phone=5500", Some(Whatsapp)),
            ("WA.ME/5500", Some(Whatsapp)),
            ("tel:+5500000000000", Some(Phone)),
            ("Ligue (00) 90000-0000", Some(Phone)),
            ("mailto:alguem@exemplo.invalid", Some(Email)),
            ("escreva para alguem@exemplo.invalid", Some(Email)),
            ("MECARD:N:Pessoa;TEL:000;;", Some(Vcard)),
            ("geo:-23.5,-46.6", Some(Address)),
            ("Rua das Flores, 100", Some(Address)),
            ("CEP 00000-000", Some(Address)),
            ("https://www.instagram.com/perfil", Some(Social)),
            ("https://t.me/perfil", Some(Social)),
            ("siga @perfil", Some(Social)),
            (cpf.as_str(), Some(Cpf)),
            ("https://ateliebarrovivo.exemplo/p/12345678", None),
            ("https://exemplo.invalid/?ref=tex.com", None),
            ("Feliz aniversário, Joana", None),
            ("Lote 2026", None),
            ("", None),
        ] {
            assert_eq!(classify(content), expected, "{content}");
        }
    }

    #[test]
    fn dominio_e_subdominio() {
        assert_eq!(host("https://www.x.com/a"), Some("x.com"));
        assert_eq!(
            host("http://usuario@site.exemplo:8080/a"),
            Some("site.exemplo")
        );
        assert!(is_domain("m.facebook.com", "facebook.com"));
        assert!(!is_domain("notfacebook.com", "facebook.com"));
        assert_eq!(host("ftp://site"), None);
    }
}
