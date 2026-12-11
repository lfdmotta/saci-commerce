//! Sementes do catálogo: regras de personalização de exemplo (história 08,
//! tarefa 9, S-37) e varredura de dado pessoal.

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::internal::LocalInternal;
use saci_commerce_kit::store::{Item, MemoryStore, StoreExt, WriteOp};
use saci_commerce_kit::text::{Violation, listing_violation};
use serde_json::Value;

use super::{LAUNCH, Launch, migrate};
use crate::api::Catalog;
use crate::customization::{self, CustomizationWrite, Mode};
use crate::model::{ListingRecord, keys};

const BARRO_VIVO: &str = "stf_01M6A6FT00CZM240S7HHZMNRKX";

fn launch() -> Result<Launch, String> {
    serde_json::from_str(LAUNCH).map_err(|e| e.to_string())
}

#[test]
fn regras_das_sementes_passam_na_validacao() -> Result<(), String> {
    for l in launch()?.listings {
        let Some(rules) = &l.customization else {
            continue;
        };
        assert!(l.customizable, "{}: regras sem personalização ligada", l.id);
        assert_eq!(rules.rules_version, 1, "{}", l.id);
        // As regras gravadas, mandadas de novo pelo artesão, voltam iguais.
        let mut write = serde_json::to_value(rules).map_err(|e| e.to_string())?;
        if let Some(o) = write.as_object_mut() {
            o.remove("rules_version");
        }
        let write: CustomizationWrite = serde_json::from_value(write).map_err(|e| e.to_string())?;
        let mut again = customization::validate(&write).map_err(|p| format!("{}: {p:?}", l.id))?;
        again.rules_version = 1;
        assert_eq!(&again, rules, "{}: regras fora da forma normalizada", l.id);
    }
    Ok(())
}

#[test]
fn sementes_cobrem_os_cinco_casos() -> Result<(), String> {
    let listings = launch()?.listings;
    let with_rules: Vec<&ListingRecord> = listings
        .iter()
        .filter(|l| l.customization.is_some())
        .collect();
    assert!(with_rules.len() >= 5);
    assert!(
        with_rules
            .iter()
            .filter(|l| l.storefront_id == BARRO_VIVO)
            .count()
            >= 3,
        "três do Ateliê Barro Vivo"
    );
    let rules = |title: &str| {
        listings
            .iter()
            .find(|l| l.title == title)
            .and_then(|l| l.customization.clone())
            .ok_or(format!("sem regras: {title}"))
    };
    let pano = rules("Pano de prato pintado à mão")?;
    assert_eq!(pano.image, Mode::Optional);
    assert_eq!(pano.production_days, 7);
    let keys: Vec<&str> = pano.attributes.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(keys, ["cor-do-pano", "tamanho"]);
    let caneca = rules("Caneca de grés esmaltada")?;
    assert_eq!(caneca.attributes[0].values, ["Branco", "Preto", "Azul"]);
    let all: Vec<_> = with_rules
        .iter()
        .filter_map(|l| l.customization.as_ref())
        .collect();
    assert!(all.iter().any(|c| c.text.on()), "uma peça com texto");
    assert!(all.iter().any(|c| c.people_photos), "um retrato");
    assert!(
        all.iter()
            .any(|c| c.image == Mode::Required && !c.people_photos),
        "imagem obrigatória sem pessoas"
    );
    // P-9: personalizável sem regras continua existindo.
    assert!(
        listings
            .iter()
            .any(|l| l.customizable && l.customization.is_none())
    );
    Ok(())
}

/// Dígito verificador do CPF para os dígitos dados (9 ou 10).
fn check_digit(digits: &[u8]) -> u8 {
    let n = digits.len() as u32;
    let sum: u32 = digits
        .iter()
        .zip((2..=n + 1).rev())
        .map(|(d, w)| u32::from(*d) * w)
        .sum();
    ((sum * 10 % 11) % 10) as u8
}

/// CPF com dígitos verificadores certos, numa sequência de 11 dígitos.
fn valid_cpf(digits: &[u8]) -> bool {
    digits.len() == 11
        && !digits.iter().all(|d| *d == digits[0])
        && check_digit(&digits[..9]) == digits[9]
        && check_digit(&digits[..10]) == digits[10]
}

/// Sequências de dígitos do texto, aceitando `.`, `-`, `/` e espaço no meio.
fn digit_runs(text: &str) -> Vec<Vec<u8>> {
    let mut runs = Vec::new();
    let mut cur = Vec::new();
    for c in text.chars() {
        if let Some(d) = c.to_digit(10) {
            cur.push(d as u8);
        } else if !matches!(c, '.' | '-' | '/' | ' ') && !cur.is_empty() {
            runs.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }
    runs
}

/// Todos os textos da semente, menos ids, datas e endereços de imagem.
fn texts<'a>(v: &'a Value, key: &str, out: &mut Vec<(String, &'a str)>) {
    match v {
        Value::String(s)
            if !s.starts_with("http") && !key.ends_with("id") && !key.ends_with("_at") =>
        {
            out.push((key.to_owned(), s));
        }
        Value::Array(a) => a.iter().for_each(|x| texts(x, key, out)),
        Value::Object(o) => o.iter().for_each(|(k, x)| texts(x, k, out)),
        _ => {}
    }
}

#[test]
fn varredura_sem_cpf_valido_nem_telefone() -> Result<(), String> {
    let raw: Value = serde_json::from_str(LAUNCH).map_err(|e| e.to_string())?;
    let mut all = Vec::new();
    texts(&raw, "", &mut all);
    assert!(all.len() > 100, "a varredura viu os textos");
    for (key, text) in all {
        for run in digit_runs(text) {
            assert!(
                !(11..=14).contains(&run.len()) || !run.windows(11).any(valid_cpf),
                "CPF válido em {key}: {text}"
            );
        }
        assert_ne!(
            listing_violation(text),
            Some(Violation::Contact),
            "contato em {key}: {text}"
        );
    }
    Ok(())
}

#[test]
fn varredura_acha_cpf_e_telefone() {
    // Sanidade: os detectores acham o que procuram. O CPF válido é montado na
    // hora, para nunca haver um no repositório.
    let mut cpf = vec![1, 2, 3, 4, 5, 6, 7, 8, 9];
    cpf.push(check_digit(&cpf));
    cpf.push(check_digit(&cpf));
    let mut text = String::new();
    for (i, d) in cpf.iter().enumerate() {
        if i == 9 {
            text.push('-');
        }
        text.push(char::from(b'0' + d));
    }
    assert!(digit_runs(&text).iter().any(|r| valid_cpf(r)), "{text}");
    cpf[10] = (cpf[10] + 1) % 10;
    assert!(!valid_cpf(&cpf));
    assert!(!valid_cpf(&[1; 11]));
    assert_eq!(
        listing_violation("ligue (85) 98888-7777"),
        Some(Violation::Contact)
    );
}

fn catalog() -> Catalog {
    Catalog {
        store: Arc::new(MemoryStore::new()),
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        internal: Arc::new(LocalInternal::new()),
        cursors: CursorSigner::new(b"teste"),
    }
}

async fn load(c: &Catalog, id: &str) -> Result<Option<(ListingRecord, u64)>, String> {
    c.store
        .load::<ListingRecord>(&keys::listing(id), keys::META)
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn migracao_0002_leva_as_regras_a_quem_rodou_a_0001_antes() -> Result<(), String> {
    let c = catalog();
    migrate(&c, true).await.map_err(|p| p.code)?;
    let data = launch()?;
    let id_of = |title: &str| {
        data.listings
            .iter()
            .find(|l| l.title == title)
            .map(|l| l.id.clone())
            .ok_or(format!("sem {title}"))
    };
    let pano = id_of("Pano de prato pintado à mão")?;
    let tigelas = id_of("Tigelas esmaltadas, jogo com 6")?;
    let caneca = id_of("Caneca de grés esmaltada")?;
    // O ambiente como era antes da história 08: sem a peça nova e sem regras.
    let (mut t, tv) = load(&c, &tigelas).await?.ok_or("sem tigelas")?;
    t.customization = None;
    // E uma peça cujas regras o artesão já mudou.
    let (mut k, kv) = load(&c, &caneca).await?.ok_or("sem caneca")?;
    let mut changed = k.customization.clone().ok_or("sem regras")?;
    changed.production_days = 9;
    changed.rules_version = 2;
    k.customization = Some(changed.clone());
    c.store
        .write(vec![
            WriteOp::delete(keys::listing(&pano), keys::META),
            WriteOp::replace(
                Item::new(keys::listing(&tigelas), keys::META, &t).map_err(|e| e.to_string())?,
                tv,
            ),
            WriteOp::replace(
                Item::new(keys::listing(&caneca), keys::META, &k).map_err(|e| e.to_string())?,
                kv,
            ),
            WriteOp::delete("MIGRATION", "0002-customization-rules"),
        ])
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(
        migrate(&c, true).await.map_err(|p| p.code)?,
        ["0002-customization-rules"]
    );
    assert!(load(&c, &pano).await?.is_some(), "peça nova gravada");
    let (t, _) = load(&c, &tigelas).await?.ok_or("sem tigelas")?;
    assert_eq!(t.customization.map(|r| r.rules_version), Some(1));
    let (k, _) = load(&c, &caneca).await?.ok_or("sem caneca")?;
    assert_eq!(k.customization, Some(changed), "regras do artesão ficam");
    // Rodar de novo não faz nada.
    assert_eq!(
        migrate(&c, true).await.map_err(|p| p.code)?,
        Vec::<String>::new()
    );
    Ok(())
}
