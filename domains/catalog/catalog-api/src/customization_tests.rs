//! Regras de personalização pela API do anúncio (história 08, tarefas 6 e 7).

use std::sync::Arc;

use saci_commerce_kit::auth::user_context;
use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::http::{HttpService, Request, Response};
use saci_commerce_kit::internal::{InternalHandler, LocalInternal};
use saci_commerce_kit::store::{MemoryStore, StoreExt};
use serde_json::{Value, json};

use crate::api::Catalog;
use crate::model::{ListingRecord, keys};

/// Uma peça das sementes, de uma vitrine conhecida.
pub(crate) async fn seeded() -> Result<(Catalog, ListingRecord), String> {
    seeded_in(Arc::new(MemoryStore::new())).await
}

/// Como [`seeded`], num armazém dado (para ver os eventos).
pub(crate) async fn seeded_in(store: Arc<MemoryStore>) -> Result<(Catalog, ListingRecord), String> {
    let c = Catalog {
        store,
        clock: Arc::new(FixedClock::at(1_800_000_000)),
        internal: Arc::new(LocalInternal::new()),
        cursors: CursorSigner::new(b"teste"),
    };
    crate::seed::migrate(&c, true).await.map_err(|p| p.code)?;
    let launch: Value =
        serde_json::from_str(include_str!("../migrations/0001-launch-catalog.json"))
            .map_err(|e| e.to_string())?;
    let id = launch["listings"][0]["id"]
        .as_str()
        .ok_or("sem peça nas sementes")?
        .to_owned();
    let (record, _) = c
        .store
        .load::<ListingRecord>(&keys::listing(&id), keys::META)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("peça sem registro")?;
    Ok((c, record))
}

/// Chamada com a vitrine dona do anúncio e a seção `anuncios`.
pub(crate) async fn as_seller(c: &Catalog, record: &ListingRecord, req: Request) -> Response {
    let sections: &[&str] = &["anuncios"];
    c.handle(req.with_auth(user_context(
        "acc_dona",
        1_800_000_000,
        Some((&record.storefront_id, "owner", sections)),
    )))
    .await
}

pub(crate) fn body(r: &Response) -> Result<Value, String> {
    serde_json::from_str(&r.body).map_err(|e| e.to_string())
}

/// O anúncio como está, no formato de `ListingWrite`, e o `ETag`.
pub(crate) async fn current(
    c: &Catalog,
    record: &ListingRecord,
) -> Result<(Value, String), String> {
    let path = format!("/v1/catalog/me/listings/{}", record.id);
    let r = as_seller(c, record, Request::new("GET", &path)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let etag = r.header_value("etag").ok_or("sem etag")?.to_owned();
    let b = body(&r)?;
    let attributes: Vec<Value> = b["attributes"]
        .as_array()
        .ok_or("sem atributos")?
        .iter()
        .map(|a| json!({ "key": a["key"], "label": a["label"], "value": a["value"] }))
        .collect();
    let photos: Vec<Value> = b["photos"]
        .as_array()
        .ok_or("sem fotos")?
        .iter()
        .map(|p| p["photo_id"].clone())
        .collect();
    let write = json!({
        "title": b["title"], "description": b["description"], "category": b["category"],
        "price": b["price"], "quantity": b["quantity"], "production_days": b["production_days"],
        "customizable": true, "ships_abroad": b["ships_abroad"], "attributes": attributes,
        "photo_upload_ids": photos,
    });
    Ok((write, etag))
}

pub(crate) fn pano_rules() -> Value {
    json!({
        "attributes": [
            { "key": "cor-do-pano", "name": "Cor do pano", "values": ["Cru", "Verde", "Azul"], "default_value": "Cru" },
            { "key": "tamanho", "name": "Tamanho", "values": ["P", "M", "G"], "default_value": "M" }
        ],
        "image": "optional",
        "text": "off",
        "instructions": "Eu aceito uma imagem para pintar no pano de prato. A imagem precisa ser uma figura com fundo transparente e desenho de traçado monocromático.",
        "production_days": 7
    })
}

/// Salva o anúncio com o corpo dado.
pub(crate) async fn save(
    c: &Catalog,
    record: &ListingRecord,
    write: &Value,
    etag: &str,
) -> Response {
    let path = format!("/v1/catalog/me/listings/{}", record.id);
    as_seller(
        c,
        record,
        Request::new("PUT", &path)
            .with_header("if-match", etag)
            .with_json(write),
    )
    .await
}

/// Grava as regras dadas no anúncio e devolve o novo `ETag`.
pub(crate) async fn save_rules(
    c: &Catalog,
    record: &ListingRecord,
    rules: Value,
) -> Result<String, String> {
    let (mut write, etag) = current(c, record).await?;
    write["customization"] = rules;
    let r = save(c, record, &write, &etag).await;
    assert_eq!(r.status, 200, "{}", r.body);
    Ok(r.header_value("etag").ok_or("sem etag")?.to_owned())
}

pub(crate) async fn stored(c: &Catalog, id: &str) -> Result<ListingRecord, String> {
    Ok(c.store
        .load::<ListingRecord>(&keys::listing(id), keys::META)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("sem anúncio")?
        .0)
}

#[tokio::test]
async fn grava_e_rele_as_regras() -> Result<(), String> {
    let (c, record) = seeded().await?;
    save_rules(&c, &record, pano_rules()).await?;
    let path = format!("/v1/catalog/me/listings/{}", record.id);
    let b = body(&as_seller(&c, &record, Request::new("GET", &path)).await)?;
    assert_eq!(b["customization"]["rules_version"], 1);
    assert_eq!(
        b["customization"]["attributes"][0]["values"],
        json!(["Cru", "Verde", "Azul"])
    );
    assert_eq!(b["customization"]["production_days"], 7);
    Ok(())
}

#[tokio::test]
async fn limite_recusado_com_422_no_campo_certo() -> Result<(), String> {
    let (c, record) = seeded().await?;
    let (mut write, etag) = current(&c, &record).await?;
    let mut rules = pano_rules();
    rules["attributes"][1]["default_value"] = json!("GG");
    write["customization"] = rules;
    let r = save(&c, &record, &write, &etag).await;
    assert_eq!(r.status, 422);
    let b = body(&r)?;
    assert_eq!(b["code"], "validation-failed");
    assert!(
        b["fields"]["customization.attributes[1].default_value"].is_string(),
        "{b}"
    );
    Ok(())
}

#[tokio::test]
async fn regra_com_telefone_e_recusada() -> Result<(), String> {
    let (c, record) = seeded().await?;
    let (mut write, etag) = current(&c, &record).await?;
    let mut rules = pano_rules();
    rules["instructions"] = json!("Mande o desenho pelo telefone (85) 98888-7777");
    write["customization"] = rules;
    let r = save(&c, &record, &write, &etag).await;
    assert_eq!(r.status, 422);
    let b = body(&r)?;
    assert_eq!(b["code"], "listing-rejected");
    assert!(b["fields"]["customization.instructions"].is_string());
    assert_eq!(stored(&c, &record.id).await?.customization, None);
    Ok(())
}

#[tokio::test]
async fn editar_sem_o_campo_mantem_as_regras() -> Result<(), String> {
    let (c, record) = seeded().await?;
    save_rules(&c, &record, pano_rules()).await?;
    // App antigo: o corpo não traz `customization`.
    let (mut write, etag) = current(&c, &record).await?;
    write["title"] = json!("Pano de prato pintado à mão");
    let r = save(&c, &record, &write, &etag).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let after = stored(&c, &record.id).await?;
    assert_eq!(after.title, "Pano de prato pintado à mão");
    let rules = after.customization.ok_or("as regras sumiram")?;
    assert_eq!(rules.rules_version, 1);
    assert_eq!(rules.attributes.len(), 2);
    Ok(())
}

#[tokio::test]
async fn versao_sobe_so_quando_muda() -> Result<(), String> {
    let (c, record) = seeded().await?;
    save_rules(&c, &record, pano_rules()).await?;
    save_rules(&c, &record, pano_rules()).await?;
    assert_eq!(
        stored(&c, &record.id)
            .await?
            .customization
            .ok_or("sem regras")?
            .rules_version,
        1,
        "gravar igual não muda a versão"
    );
    let mut rules = pano_rules();
    rules["attributes"][0]["values"][1] = json!("Verde-musgo");
    save_rules(&c, &record, rules).await?;
    assert_eq!(
        stored(&c, &record.id)
            .await?
            .customization
            .ok_or("sem regras")?
            .rules_version,
        2
    );
    Ok(())
}

#[tokio::test]
async fn leitura_publica_e_interna_trazem_as_regras() -> Result<(), String> {
    let (c, record) = seeded().await?;
    save_rules(&c, &record, pano_rules()).await?;
    let r = c
        .handle(Request::new(
            "GET",
            &format!("/v1/catalog/listings/{}", record.id),
        ))
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)?["customization"]["rules_version"], 1);
    let out = c
        .call("listing_details", json!({ "ids": [record.id] }))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(
        out["items"][0]["customization"]["attributes"][1]["default_value"],
        "M"
    );
    Ok(())
}

#[tokio::test]
async fn personalizavel_sem_regras_ou_desligado_nao_mostra_regras() -> Result<(), String> {
    let (c, record) = seeded().await?;
    // Marcado como personalizável, sem regras (P-9): sem `customization`.
    let (write, etag) = current(&c, &record).await?;
    let r = save(&c, &record, &write, &etag).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let path = format!("/v1/catalog/listings/{}", record.id);
    let b = body(&c.handle(Request::new("GET", &path)).await)?;
    assert_eq!(b["customizable"], true);
    assert!(b.get("customization").is_none(), "{b}");
    // Com regras e a personalização desligada: as regras ficam, mas não saem.
    save_rules(&c, &record, pano_rules()).await?;
    let (mut write, etag) = current(&c, &record).await?;
    write["customizable"] = json!(false);
    let r = save(&c, &record, &write, &etag).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let b = body(&c.handle(Request::new("GET", &path)).await)?;
    assert!(b.get("customization").is_none(), "{b}");
    assert!(stored(&c, &record.id).await?.customization.is_some());
    Ok(())
}
