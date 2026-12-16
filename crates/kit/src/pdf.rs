//! PDF de texto, sem dependência: as etiquetas do `shipping` e os comprovantes
//! do atendimento (história 09, S-8).
//!
//! Só Helvetica, uma coluna, com quebra de linha e de página. A saída é ASCII
//! puro (os acentos vão em escape octal), então cabe também no corpo de texto
//! das respostas HTTP.

use std::fmt::Write as _;

/// Linhas por página A5 (420 × 595 pontos).
const LINES: usize = 34;
/// Colunas antes de quebrar a linha.
const COLUMNS: usize = 62;

/// Um texto no formato de string do PDF (`WinAnsiEncoding`). O que está fora do
/// Latin-1 vira o equivalente simples ou `?`.
fn escape(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        match c {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            '\u{a0}'..='\u{ff}' => {
                let _ = write!(out, "\\{:03o}", c as u32);
            }
            '–' | '—' => out.push('-'),
            '“' | '”' => out.push('"'),
            '‘' | '’' => out.push('\''),
            '…' => out.push_str("..."),
            '\u{202f}' | '\t' => out.push(' '),
            c if c.is_control() => {}
            _ => out.push('?'),
        }
    }
    out
}

/// Quebra uma linha em pedaços de até [`COLUMNS`] letras, nos espaços.
fn wrap(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut current, mut width) = (String::new(), 0);
    for word in line.split(' ') {
        let letters: Vec<char> = word.chars().collect();
        if width > 0 && width + 1 + letters.len() <= COLUMNS {
            current.push(' ');
            current.push_str(word);
            width += 1 + letters.len();
            continue;
        }
        // Palavra maior que a linha (um endereço, por exemplo) é cortada.
        for piece in letters.chunks(COLUMNS) {
            if width > 0 {
                out.push(std::mem::take(&mut current));
            }
            current.extend(piece);
            width = piece.len();
        }
    }
    out.push(current);
    out
}

/// Um PDF com as linhas dadas, em quantas páginas forem precisas.
#[must_use]
pub fn pdf(lines: &[String]) -> String {
    let wrapped: Vec<String> = lines
        .iter()
        .flat_map(|l| l.split('\n'))
        .flat_map(wrap)
        .collect();
    let mut pages: Vec<&[String]> = wrapped.chunks(LINES).collect();
    if pages.is_empty() {
        pages.push(&[]);
    }
    // 1 catálogo, 2 páginas, 3 fonte; depois, página e conteúdo de cada uma.
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_owned(),
    ];
    for (i, page) in pages.iter().enumerate() {
        let mut content = String::from("BT /F1 11 Tf 36 555 Td 15 TL\n");
        for line in *page {
            let _ = writeln!(content, "({}) Tj T*", escape(line));
        }
        content.push_str("ET");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 595] /Contents {} 0 R \
             /Resources << /Font << /F1 3 0 R >> >> >>",
            5 + i * 2
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        let _ = write!(out, "{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let xref = out.len();
    let _ = write!(out, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let _ = write!(
        out,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cada entrada da tabela `xref` aponta para o objeto certo.
    fn check_offsets(out: &str) {
        let start: usize = out
            .rsplit("startxref\n")
            .next()
            .and_then(|t| t.lines().next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_default();
        assert!(out[start..].starts_with("xref\n"));
        for (i, line) in out[start..].lines().skip(3).enumerate() {
            let Some(offset) = line
                .strip_suffix(" 00000 n ")
                .and_then(|n| n.parse::<usize>().ok())
            else {
                break;
            };
            assert!(out[offset..].starts_with(&format!("{} 0 obj", i + 1)));
        }
    }

    #[test]
    fn writes_ascii_with_accents_escaped() {
        let out = pdf(&["Devolução (peça) — R$ 36,00 \\ 日".into()]);
        assert!(out.is_ascii());
        assert!(out.contains("Devolu\\347\\343o \\(pe\\347a\\) - R$ 36,00 \\\\ ?"));
        assert!(out.starts_with("%PDF-1.4") && out.ends_with("%%EOF\n"));
        check_offsets(&out);
    }

    #[test]
    fn breaks_lines_and_pages() {
        let long = "palavra ".repeat(40);
        assert!(wrap(&long).iter().all(|l| l.chars().count() <= COLUMNS));
        assert_eq!(wrap(&"x".repeat(COLUMNS * 2 + 1)).len(), 3);
        assert_eq!(wrap(""), [""]);
        let out = pdf(&vec!["linha".to_owned(); LINES * 2 + 1]);
        assert!(out.contains("/Count 3"));
        check_offsets(&out);
    }

    #[test]
    fn empty_still_has_one_page() {
        let out = pdf(&[]);
        assert!(out.contains("/Count 1"));
        check_offsets(&out);
    }

    #[test]
    fn text_cannot_close_the_string() {
        let out = pdf(&[") Tj ET endstream".into()]);
        assert!(out.contains("(\\) Tj ET endstream) Tj"));
    }
}
