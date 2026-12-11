//! Regras de personalização de um anúncio (história 08, S-1 a S-4 e S-31;
//! contrato `CustomizationRules` em `saci-contracts/http/catalog.yaml`).
//!
//! O artesão diz o que aceita mudar na peça: atributos com valores permitidos,
//! imagem e texto (`off`, `optional` ou `required`), regras em texto livre e o
//! prazo **estimado** de produção, em dias úteis. A Caipora valida cada escolha
//! contra a cópia destas regras, guardada no início de cada atendimento por
//! [`Customization::rules_version`].
//!
//! Limites (os mesmos do contrato):
//!
//! | Campo | Limite |
//! | --- | --- |
//! | `attributes` | até 10, cada um com 1 a 30 valores |
//! | nomes e valores | 1 a 40 caracteres, sem repetição (sem acento nem maiúsculas) |
//! | `default_value` | dentro de `values`; ausente, o atributo é obrigatório |
//! | `instructions` | até 1.000 caracteres |
//! | `text_max_length` | 1 a 200, só (e obrigatório) com `text` ligado |
//! | `people_photos` | só com `image` ligado |
//! | `production_days` | 1 a 180, obrigatório |
//!
//! Nomes, valores e regras passam pelo [`listing_violation`], que recusa
//! contato, link e preço.

use saci_commerce_kit::Problem;
use saci_commerce_kit::problem::{invalid, problem};
use saci_commerce_kit::text::{Violation, listing_violation, normalize};
use serde::{Deserialize, Serialize};

/// Máximo de atributos.
pub const MAX_ATTRIBUTES: usize = 10;
/// Máximo de valores por atributo.
pub const MAX_VALUES: usize = 30;
/// Máximo de caracteres de nome, chave e valor.
pub const MAX_NAME: usize = 40;
/// Máximo de caracteres das regras escritas.
pub const MAX_INSTRUCTIONS: usize = 1_000;
/// Máximo do texto na peça.
pub const MAX_TEXT_LENGTH: u32 = 200;
/// Máximo do prazo estimado, em dias úteis.
pub const MAX_PRODUCTION_DAYS: u32 = 180;

/// `off`, `optional` ou `required`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Não aceita.
    #[default]
    Off,
    /// Aceita, sem exigir.
    Optional,
    /// Sem ele o pedido não fecha.
    Required,
}

impl Mode {
    /// Ligado (`optional` ou `required`).
    #[must_use]
    pub fn on(self) -> bool {
        self != Self::Off
    }
}

/// Um atributo que quem compra pode mudar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomizationAttribute {
    /// Chave estável, em minúsculas e hífens (`cor-do-pano`).
    pub key: String,
    /// Nome mostrado (`Cor do pano`).
    pub name: String,
    /// Valores permitidos, na ordem do artesão.
    pub values: Vec<String>,
    /// O valor da peça nas fotos. Ausente: o atributo é obrigatório.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
}

/// As regras como o artesão as manda (`CustomizationRulesWrite`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomizationWrite {
    /// Atributos.
    #[serde(default)]
    pub attributes: Vec<CustomizationAttribute>,
    /// Imagem.
    pub image: Mode,
    /// Aceita foto de pessoas (só com imagem ligada).
    #[serde(default)]
    pub people_photos: bool,
    /// Texto na peça.
    pub text: Mode,
    /// Tamanho máximo do texto (só com texto ligado).
    #[serde(default)]
    pub text_max_length: Option<u32>,
    /// Regras em texto livre.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Prazo estimado, em dias úteis.
    pub production_days: u32,
}

/// As regras gravadas no anúncio, com a versão (`CustomizationRules`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Customization {
    /// Soma 1 só quando as regras mudam de fato.
    pub rules_version: u32,
    /// Atributos.
    pub attributes: Vec<CustomizationAttribute>,
    /// Imagem.
    pub image: Mode,
    /// Aceita foto de pessoas.
    pub people_photos: bool,
    /// Texto na peça.
    pub text: Mode,
    /// Tamanho máximo do texto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_max_length: Option<u32>,
    /// Regras em texto livre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Prazo estimado, em dias úteis.
    pub production_days: u32,
}

impl Customization {
    /// As mesmas regras, sem olhar a versão.
    #[must_use]
    pub fn same_rules(&self, other: &Self) -> bool {
        Self {
            rules_version: 0,
            ..self.clone()
        } == Self {
            rules_version: 0,
            ..other.clone()
        }
    }

    /// Grava as regras novas sobre as atuais: a versão só sobe quando algo muda
    /// (S-4). Sem regras antes, nasce na versão 1.
    #[must_use]
    pub fn next(current: Option<&Self>, mut new: Self) -> Self {
        new.rules_version = match current {
            None => 1,
            Some(c) if c.same_rules(&new) => c.rules_version,
            Some(c) => c.rules_version.saturating_add(1),
        };
        new
    }
}

/// Mensagem do filtro de contato, link e preço para um campo das regras.
fn violation_message(v: Violation) -> &'static str {
    match v {
        Violation::Contact => "Tire o contato: a conversa com quem compra acontece pela Saci.",
        Violation::Link => "Tire o link: a peça precisa ser vendida pela Saci.",
        Violation::Price => {
            "Tire o preço do texto: o preço da peça personalizada é combinado em cada pedido."
        }
    }
}

/// Recusa `listing-rejected` no campo, quando o texto tem contato, link ou preço.
fn moderate(field: &str, text: &str) -> Result<(), Problem> {
    match listing_violation(text) {
        Some(v) => Err(problem("listing-rejected").with_field(field, violation_message(v))),
        None => Ok(()),
    }
}

/// Nome ou valor: 1 a 40 caracteres, depois de tirar os espaços das pontas.
fn short_text(field: &str, text: &str, what: &str) -> Result<String, Problem> {
    let t = text.trim();
    let n = t.chars().count();
    if n == 0 || n > MAX_NAME {
        return Err(invalid(
            field,
            &format!("{what} precisa ter de 1 a {MAX_NAME} caracteres."),
        ));
    }
    moderate(field, t)?;
    Ok(t.to_owned())
}

/// Chave estável: minúsculas, números e hífens, sem hífen nas pontas.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_NAME
        && !key.starts_with('-')
        && !key.ends_with('-')
        && !key.contains("--")
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Valida as regras e devolve a versão normalizada (espaços das pontas fora),
/// ainda sem a versão (ver [`Customization::next`]). Cada recusa aponta o
/// campo, no formato `customization.attributes[1].default_value`.
///
/// # Errors
///
/// `validation-failed` com o campo, ou `listing-rejected` quando há contato,
/// link ou preço.
pub fn validate(write: &CustomizationWrite) -> Result<Customization, Problem> {
    const F: &str = "customization";
    if write.attributes.len() > MAX_ATTRIBUTES {
        return Err(invalid(
            &format!("{F}.attributes"),
            &format!("Cadastre até {MAX_ATTRIBUTES} atributos."),
        ));
    }
    let mut attributes = Vec::with_capacity(write.attributes.len());
    let mut names: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for (i, a) in write.attributes.iter().enumerate() {
        let at = format!("{F}.attributes[{i}]");
        let key = a.key.trim();
        if !valid_key(key) {
            return Err(invalid(
                &format!("{at}.key"),
                "A chave usa letras minúsculas, números e hífens.",
            ));
        }
        if keys.iter().any(|k| k == key) {
            return Err(invalid(&format!("{at}.key"), "Esta chave já foi usada."));
        }
        keys.push(key.to_owned());
        let name = short_text(&format!("{at}.name"), &a.name, "O nome")?;
        let folded = normalize(&name);
        if names.contains(&folded) {
            return Err(invalid(
                &format!("{at}.name"),
                "Já há um atributo com este nome.",
            ));
        }
        names.push(folded);
        if a.values.is_empty() || a.values.len() > MAX_VALUES {
            return Err(invalid(
                &format!("{at}.values"),
                &format!("Cadastre de 1 a {MAX_VALUES} valores."),
            ));
        }
        let mut values = Vec::with_capacity(a.values.len());
        let mut seen: Vec<String> = Vec::new();
        for (j, v) in a.values.iter().enumerate() {
            let value = short_text(&format!("{at}.values[{j}]"), v, "O valor")?;
            let folded = normalize(&value);
            if seen.contains(&folded) {
                return Err(invalid(
                    &format!("{at}.values[{j}]"),
                    "Este valor já está na lista.",
                ));
            }
            seen.push(folded);
            values.push(value);
        }
        let default_value = match a.default_value.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(d) => {
                let folded = normalize(d);
                let found = values
                    .iter()
                    .find(|v| normalize(v) == folded)
                    .ok_or_else(|| {
                        invalid(
                            &format!("{at}.default_value"),
                            "O valor da foto precisa estar na lista de valores.",
                        )
                    })?;
                Some(found.clone())
            }
        };
        attributes.push(CustomizationAttribute {
            key: key.to_owned(),
            name,
            values,
            default_value,
        });
    }
    if write.people_photos && !write.image.on() {
        return Err(invalid(
            &format!("{F}.people_photos"),
            "Fotos de pessoas só valem quando a peça aceita imagem.",
        ));
    }
    let text_max_length = match (write.text.on(), write.text_max_length) {
        (true, Some(n)) if (1..=MAX_TEXT_LENGTH).contains(&n) => Some(n),
        (true, _) => {
            return Err(invalid(
                &format!("{F}.text_max_length"),
                &format!("Informe o tamanho do texto, de 1 a {MAX_TEXT_LENGTH} caracteres."),
            ));
        }
        (false, None) => None,
        (false, Some(_)) => {
            return Err(invalid(
                &format!("{F}.text_max_length"),
                "O tamanho do texto só vale quando a peça aceita texto.",
            ));
        }
    };
    let instructions = match write.instructions.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(t) if t.chars().count() > MAX_INSTRUCTIONS => {
            return Err(invalid(
                &format!("{F}.instructions"),
                "As regras podem ter até 1.000 caracteres.",
            ));
        }
        Some(t) => {
            moderate(&format!("{F}.instructions"), t)?;
            Some(t.to_owned())
        }
    };
    if !(1..=MAX_PRODUCTION_DAYS).contains(&write.production_days) {
        return Err(invalid(
            &format!("{F}.production_days"),
            "Informe o prazo estimado, de 1 a 180 dias úteis.",
        ));
    }
    if attributes.is_empty() && !write.image.on() && !write.text.on() && instructions.is_none() {
        return Err(invalid(
            F,
            "Cadastre ao menos um atributo, aceite imagem ou texto, ou escreva uma regra.",
        ));
    }
    Ok(Customization {
        rules_version: 0,
        attributes,
        image: write.image,
        people_photos: write.people_photos,
        text: write.text,
        text_max_length,
        instructions,
        production_days: write.production_days,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn pano() -> Value {
        json!({
            "attributes": [
                { "key": "cor-do-pano", "name": "Cor do pano", "values": ["Cru", "Verde", "Azul"], "default_value": "Cru" },
                { "key": "tamanho", "name": "Tamanho", "values": ["P", "M", "G"], "default_value": "M" }
            ],
            "image": "optional",
            "people_photos": false,
            "text": "off",
            "instructions": "Eu aceito uma imagem para pintar no pano de prato. A imagem precisa ser uma figura com fundo transparente e desenho de traçado monocromático.",
            "production_days": 7
        })
    }

    fn parse(v: &Value) -> Result<CustomizationWrite, String> {
        serde_json::from_value(v.clone()).map_err(|e| e.to_string())
    }

    fn ok(v: &Value) -> Result<Customization, String> {
        validate(&parse(v)?).map_err(|p| format!("{p:?}"))
    }

    /// O campo apontado e o código da recusa.
    fn refused(v: &Value) -> Result<(String, String), String> {
        let Err(p) = validate(&parse(v)?) else {
            return Err("devia recusar".into());
        };
        let body = serde_json::to_value(&p).map_err(|e| e.to_string())?;
        let field = body["fields"]
            .as_object()
            .and_then(|f| f.keys().next().cloned())
            .unwrap_or_default();
        Ok((field, body["code"].as_str().unwrap_or_default().to_owned()))
    }

    #[test]
    fn pano_de_prato_passa_e_mantem_a_ordem() -> Result<(), String> {
        let c = ok(&pano())?;
        assert_eq!(c.attributes.len(), 2);
        assert_eq!(c.attributes[0].values, ["Cru", "Verde", "Azul"]);
        assert_eq!(c.attributes[1].default_value.as_deref(), Some("M"));
        assert_eq!(c.image, Mode::Optional);
        assert_eq!(c.production_days, 7);
        Ok(())
    }

    #[test]
    fn campo_a_mais_nas_regras_e_recusado() {
        let mut v = pano();
        v["price"] = json!(100);
        assert!(serde_json::from_value::<CustomizationWrite>(v).is_err());
    }

    #[test]
    fn limite_de_atributos() -> Result<(), String> {
        let mut v = pano();
        let many: Vec<Value> = (0..11)
            .map(|i| json!({ "key": format!("a{i}"), "name": format!("Atributo {i}"), "values": ["x"] }))
            .collect();
        v["attributes"] = json!(many);
        assert_eq!(
            refused(&v)?,
            (
                "customization.attributes".into(),
                "validation-failed".into()
            )
        );
        v["attributes"] = json!(many[..10]);
        ok(&v)?;
        Ok(())
    }

    #[test]
    fn limite_de_valores() -> Result<(), String> {
        let mut v = pano();
        let values: Vec<String> = (0..31).map(|i| format!("v{i}")).collect();
        v["attributes"][0]["values"] = json!(values);
        v["attributes"][0]["default_value"] = Value::Null;
        assert_eq!(refused(&v)?.0, "customization.attributes[0].values");
        v["attributes"][0]["values"] = json!([]);
        assert_eq!(refused(&v)?.0, "customization.attributes[0].values");
        v["attributes"][0]["values"] = json!(values[..30]);
        ok(&v)?;
        Ok(())
    }

    #[test]
    fn nomes_e_valores_de_1_a_40() -> Result<(), String> {
        let mut v = pano();
        v["attributes"][1]["name"] = json!("x".repeat(41));
        assert_eq!(refused(&v)?.0, "customization.attributes[1].name");
        v["attributes"][1]["name"] = json!("   ");
        assert_eq!(refused(&v)?.0, "customization.attributes[1].name");
        let mut v = pano();
        v["attributes"][0]["values"][2] = json!("y".repeat(41));
        assert_eq!(refused(&v)?.0, "customization.attributes[0].values[2]");
        v["attributes"][0]["values"][2] = json!("y".repeat(40));
        ok(&v)?;
        Ok(())
    }

    #[test]
    fn repeticao_sem_acento_nem_maiusculas() -> Result<(), String> {
        let mut v = pano();
        v["attributes"][0]["values"] = json!(["Limão", "limao"]);
        v["attributes"][0]["default_value"] = Value::Null;
        assert_eq!(refused(&v)?.0, "customization.attributes[0].values[1]");
        let mut v = pano();
        v["attributes"][1]["name"] = json!("COR DO PANO");
        v["attributes"][1]["key"] = json!("outra");
        assert_eq!(refused(&v)?.0, "customization.attributes[1].name");
        let mut v = pano();
        v["attributes"][1]["key"] = json!("cor-do-pano");
        assert_eq!(refused(&v)?.0, "customization.attributes[1].key");
        Ok(())
    }

    #[test]
    fn chave_so_minusculas_numeros_e_hifens() -> Result<(), String> {
        for bad in ["Cor", "cor do pano", "-cor", "cor-", "cor--pano", ""] {
            let mut v = pano();
            v["attributes"][0]["key"] = json!(bad);
            assert_eq!(refused(&v)?.0, "customization.attributes[0].key", "{bad}");
        }
        Ok(())
    }

    #[test]
    fn padrao_dentro_da_lista_e_sem_padrao_e_obrigatorio() -> Result<(), String> {
        let mut v = pano();
        v["attributes"][0]["default_value"] = json!("Roxo");
        assert_eq!(refused(&v)?.0, "customization.attributes[0].default_value");
        // Sem acento nem maiúsculas, o padrão fica com a grafia da lista.
        v["attributes"][0]["default_value"] = json!("verde");
        let c = ok(&v)?;
        assert_eq!(c.attributes[0].default_value.as_deref(), Some("Verde"));
        v["attributes"][0]["default_value"] = Value::Null;
        let c = ok(&v)?;
        assert_eq!(c.attributes[0].default_value, None);
        Ok(())
    }

    #[test]
    fn fotos_de_pessoas_so_com_imagem() -> Result<(), String> {
        let mut v = pano();
        v["image"] = json!("off");
        v["people_photos"] = json!(true);
        assert_eq!(refused(&v)?.0, "customization.people_photos");
        v["image"] = json!("required");
        ok(&v)?;
        Ok(())
    }

    #[test]
    fn tamanho_do_texto_so_com_texto_e_obrigatorio_nele() -> Result<(), String> {
        let mut v = pano();
        v["text_max_length"] = json!(40);
        assert_eq!(refused(&v)?.0, "customization.text_max_length");
        v["text"] = json!("optional");
        ok(&v)?;
        v["text_max_length"] = Value::Null;
        assert_eq!(refused(&v)?.0, "customization.text_max_length");
        for n in [0, 201] {
            v["text_max_length"] = json!(n);
            assert_eq!(refused(&v)?.0, "customization.text_max_length");
        }
        for n in [1, 200] {
            v["text_max_length"] = json!(n);
            ok(&v)?;
        }
        Ok(())
    }

    #[test]
    fn regras_ate_1000_caracteres() -> Result<(), String> {
        let mut v = pano();
        v["instructions"] = json!("a".repeat(1_001));
        assert_eq!(refused(&v)?.0, "customization.instructions");
        v["instructions"] = json!("a".repeat(1_000));
        ok(&v)?;
        Ok(())
    }

    #[test]
    fn prazo_estimado_de_1_a_180() -> Result<(), String> {
        for d in [0, 181] {
            let mut v = pano();
            v["production_days"] = json!(d);
            assert_eq!(refused(&v)?.0, "customization.production_days", "{d}");
        }
        let mut v = pano();
        v.as_object_mut().map(|o| o.remove("production_days"));
        assert!(serde_json::from_value::<CustomizationWrite>(v).is_err());
        for d in [1, 180] {
            let mut v = pano();
            v["production_days"] = json!(d);
            ok(&v)?;
        }
        Ok(())
    }

    #[test]
    fn regra_com_telefone_link_ou_preco_e_recusada() -> Result<(), String> {
        for (text, field) in [
            (
                "Mande a imagem no zap 85 98888-7777",
                "customization.instructions",
            ),
            (
                "Veja exemplos em www.exemplo.com.br",
                "customization.instructions",
            ),
            ("Imagem custa R$ 10 a mais", "customization.instructions"),
        ] {
            let mut v = pano();
            v["instructions"] = json!(text);
            assert_eq!(
                refused(&v)?,
                (field.into(), "listing-rejected".into()),
                "{text}"
            );
        }
        let mut v = pano();
        v["attributes"][0]["values"][1] = json!("Verde whatsapp");
        assert_eq!(
            refused(&v)?,
            (
                "customization.attributes[0].values[1]".into(),
                "listing-rejected".into()
            )
        );
        Ok(())
    }

    #[test]
    fn regras_vazias_nao_concluem() -> Result<(), String> {
        let v = json!({ "attributes": [], "image": "off", "text": "off", "production_days": 7 });
        assert_eq!(refused(&v)?.0, "customization");
        let v = json!({ "attributes": [], "image": "off", "text": "off", "instructions": "  ", "production_days": 7 });
        assert_eq!(refused(&v)?.0, "customization");
        let v =
            json!({ "attributes": [], "image": "required", "text": "off", "production_days": 7 });
        ok(&v)?;
        Ok(())
    }

    #[test]
    fn versao_so_sobe_quando_as_regras_mudam() -> Result<(), String> {
        let first = Customization::next(None, ok(&pano())?);
        assert_eq!(first.rules_version, 1);
        let same = Customization::next(Some(&first), ok(&pano())?);
        assert_eq!(same.rules_version, 1);
        let mut v = pano();
        v["attributes"][0]["values"][1] = json!("Verde-musgo");
        let changed = Customization::next(Some(&same), ok(&v)?);
        assert_eq!(changed.rules_version, 2);
        Ok(())
    }
}

#[cfg(test)]
#[path = "customization_tests.rs"]
pub(crate) mod customization_tests;
