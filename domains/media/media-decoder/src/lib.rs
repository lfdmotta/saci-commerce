//! `saci-media-decoder`: a parte da esteira que toca nos bytes da imagem de
//! personalização (história 08, S-12 e S-21).
//!
//! ```text
//! antes de decodificar (processo da esteira)     no worker isolado
//! ───────────────────────────────────────────    ──────────────────────────────
//! tipo pelos bytes iniciais (JPEG ou PNG)        decodifica com teto de memória
//! tipo igual ao declarado                        reduz e reescreve em PNG novo
//! largura e altura só pelo cabeçalho             três versões: 3.840, 800 e 1.024 px
//! limite de pixels e lado mínimo                 medidas e leitura do QR Code
//! ```
//!
//! O worker é um processo à parte ([`worker::run`]), sem variáveis de ambiente
//! (logo sem credenciais), que só lê a imagem pela entrada padrão e devolve as
//! versões pela saída padrão. No Linux ele ainda se fecha antes de ler a
//! imagem: teto de memória, de CPU e de arquivos abertos, nenhum arquivo
//! gravado e chamadas de rede e de criação de processo bloqueadas (seccomp).
//! Estourar um teto vira a recusa `unreadable`, nunca um erro 500.
//!
//! Os decodificadores são só Rust (`image` com `png` e `zune-jpeg`, `rqrr`):
//! nenhum código em C na cadeia.

pub mod measures;
pub mod qr;
pub mod render;
pub mod sniff;
pub mod worker;

use std::time::Duration;

/// O argumento que faz um binário da plataforma rodar como worker
/// (o `saci-media` na nuvem e o `saci-commerce-dev` no local).
pub const WORKER_FLAG: &str = "--saci-media-decoder";

/// Tetos da esteira, configuráveis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Mais pixels aceitos (largura × altura).
    pub max_pixels: u64,
    /// Menor lado aceito, em pixels.
    pub min_side: u32,
    /// Memória que a decodificação pode usar.
    pub memory_bytes: u64,
    /// Tempo total do worker.
    pub timeout: Duration,
    /// Lê e confere o QR Code. Desligado nas fotos de evidência do atendimento
    /// (história 09), em que uma etiqueta fotografada não é motivo de recusa.
    pub check_qr: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pixels: 64_000_000,
            min_side: 600,
            memory_bytes: 1024 * 1024 * 1024,
            timeout: Duration::from_secs(20),
            check_qr: true,
        }
    }
}

/// O tipo de contato achado num QR Code (contrato `qr_contact_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactKind {
    /// WhatsApp, inclusive `wa.me`.
    Whatsapp,
    /// Telefone.
    Phone,
    /// E-mail.
    Email,
    /// Cartão de contato (vCard, MeCard).
    Vcard,
    /// Endereço ou localização.
    Address,
    /// Rede social.
    Social,
    /// CPF.
    Cpf,
}

impl ContactKind {
    /// O nome no contrato.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Whatsapp => "whatsapp",
            Self::Phone => "phone",
            Self::Email => "email",
            Self::Vcard => "vcard",
            Self::Address => "address",
            Self::Social => "social",
            Self::Cpf => "cpf",
        }
    }

    /// Pelo nome no contrato.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Whatsapp,
            Self::Phone,
            Self::Email,
            Self::Vcard,
            Self::Address,
            Self::Social,
            Self::Cpf,
        ]
        .into_iter()
        .find(|k| k.as_str() == name)
    }
}

/// Por que a imagem foi recusada (contrato `rejection_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// Não é JPEG nem PNG, ou não é o tipo declarado.
    UnsupportedType,
    /// Menor lado abaixo do mínimo.
    TooSmall,
    /// Pixels acima do limite.
    TooManyPixels,
    /// Arquivo corrompido, ou um teto estourado.
    Unreadable,
    /// QR Code que não deu para ler.
    QrUnreadable,
    /// QR Code com contato ou dado pessoal.
    QrContact(ContactKind),
}

impl Rejection {
    /// O motivo no contrato.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::UnsupportedType => "unsupported-type",
            Self::TooSmall => "too-small",
            Self::TooManyPixels => "too-many-pixels",
            Self::Unreadable => "unreadable",
            Self::QrUnreadable => "qr-unreadable",
            Self::QrContact(_) => "qr-contact",
        }
    }

    /// O tipo de contato, quando é `qr-contact`.
    #[must_use]
    pub fn contact_kind(self) -> Option<ContactKind> {
        match self {
            Self::QrContact(k) => Some(k),
            _ => None,
        }
    }

    /// Pelo motivo e o tipo de contato (o inverso de [`Rejection::reason`]).
    #[must_use]
    pub fn parse(reason: &str, kind: Option<&str>) -> Option<Self> {
        Some(match reason {
            "unsupported-type" => Self::UnsupportedType,
            "too-small" => Self::TooSmall,
            "too-many-pixels" => Self::TooManyPixels,
            "unreadable" => Self::Unreadable,
            "qr-unreadable" => Self::QrUnreadable,
            "qr-contact" => Self::QrContact(ContactKind::parse(kind?)?),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motivos_vao_e_voltam() {
        for r in [
            Rejection::UnsupportedType,
            Rejection::TooSmall,
            Rejection::TooManyPixels,
            Rejection::Unreadable,
            Rejection::QrUnreadable,
            Rejection::QrContact(ContactKind::Whatsapp),
            Rejection::QrContact(ContactKind::Cpf),
        ] {
            let kind = r.contact_kind().map(ContactKind::as_str);
            assert_eq!(Rejection::parse(r.reason(), kind), Some(r));
        }
        assert_eq!(Rejection::parse("qr-contact", None), None);
        assert_eq!(Rejection::parse("qr-contact", Some("fax")), None);
        assert_eq!(Rejection::parse("malware", None), None);
    }
}
