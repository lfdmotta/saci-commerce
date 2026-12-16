//! Etiqueta de volta e invalidação da de ida (história 09, tarefa 7).

use std::sync::Arc;

use saci_commerce_kit::clock::FixedClock;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply, unknown_op};
use saci_commerce_kit::objects::{DevUrlSigner, MemoryObjects, ObjectStore};
use saci_commerce_kit::store::MemoryStore;
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use crate::Shipping;
use crate::carrier::{TableCarrier, TableDirectory};

/// Um `orders` que só responde a venda da etiqueta.
#[derive(Debug)]
struct Orders;

impl InternalHandler for Orders {
    fn call<'a>(&'a self, op: &'a str, _body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            match op {
                "sale_for_label" => reply(&json!({
                    "storefront_id": "stf_1", "number": "48301-1", "service": "Correios PAC",
                    "sender": ["Ateliê"], "recipient": ["Pessoa"], "postal_code": "60165121",
                })),
                _ => Err(unknown_op("orders", op)),
            }
        })
    }
}

fn shipping() -> (Shipping, Arc<MemoryObjects>, Arc<FixedClock>) {
    let internal = LocalInternal::new();
    internal.register("orders", Arc::new(Orders));
    let files = Arc::new(MemoryObjects::new());
    let clock = Arc::new(FixedClock::at(1_800_000_000));
    let s = Shipping {
        store: Arc::new(MemoryStore::new().with_clock(clock.clone())),
        internal: Arc::new(internal),
        clock: clock.clone(),
        directory: Arc::new(TableDirectory),
        carrier: Arc::new(TableCarrier),
        files: files.clone(),
        signer: Arc::new(DevUrlSigner::new("http://localhost:8787/dev", b"teste")),
    };
    (s, files, clock)
}

fn request() -> Value {
    json!({
        "return_id": "ret_1", "sale_id": "sal_1", "storefront_id": "stf_1",
        "sale_number": "48301-1", "recipient_name": "Ateliê Barro Vivo",
        "paid_by": "artisan", "valid_days": 10,
    })
}

async fn call(s: &Shipping, op: &str, body: Value) -> Result<Value, String> {
    s.call(op, body).await.map_err(|p| p.code)
}

#[tokio::test]
async fn a_etiqueta_de_volta_tem_prazo_e_nao_se_repete() -> Result<(), String> {
    let (s, files, clock) = shipping();
    let first = call(&s, "create_return_label", request()).await?;
    assert_eq!(first["expires_at"], "2027-01-25T08:00:00Z");
    assert_eq!(first["paid_by"], "artisan");
    let code = first["tracking_code"].as_str().unwrap_or_default();
    assert!(
        code.starts_with("SV") && code.ends_with("BR") && code.len() == 13,
        "{code}"
    );
    clock.advance(3_600);
    let again = call(&s, "create_return_label", request()).await?;
    assert_eq!(again["tracking_code"], first["tracking_code"]);
    assert_eq!(
        again["expires_at"], first["expires_at"],
        "o prazo não recomeça"
    );
    assert_ne!(again["url"], first["url"], "o endereço assinado é novo");
    assert_eq!(files.keys(), ["labels/returns/ret_1.pdf"]);
    // Nada de quem comprou no PDF.
    let pdf = files
        .get("labels/returns/ret_1.pdf")
        .await
        .map_err(|e| e.to_string())?
        .ok_or("sem pdf")?;
    let text = String::from_utf8(pdf.bytes).map_err(|e| e.to_string())?;
    assert!(text.contains("48301-1") && text.contains("sem custo"));
    Ok(())
}

#[tokio::test]
async fn recusa_pagador_e_prazo_invalidos() {
    let (s, _, _) = shipping();
    for (field, value) in [
        ("paid_by", json!("customer")),
        ("valid_days", json!(0)),
        ("valid_days", json!(61)),
    ] {
        let mut body = request();
        body[field] = value;
        assert_eq!(
            call(&s, "create_return_label", body).await,
            Err("validation-failed".into()),
            "{field}"
        );
    }
}

#[tokio::test]
async fn invalidar_duas_vezes_e_inofensivo_e_postada_e_recusada() -> Result<(), String> {
    let (s, _, _) = shipping();
    s.buy_label("sal_1").await.map_err(|p| p.code)?;
    let void = json!({ "sale_id": "sal_1", "resolution_id": "res_1" });
    assert_eq!(call(&s, "void_label", void.clone()).await?["voided"], true);
    assert_eq!(call(&s, "void_label", void).await?["voided"], true);
    // Outra venda, já postada.
    s.buy_label("sal_2").await.map_err(|p| p.code)?;
    s.track("sal_2", "stf_1", "BR123")
        .await
        .map_err(|p| p.code)?;
    let void = json!({ "sale_id": "sal_2", "resolution_id": "res_2" });
    assert_eq!(
        call(&s, "void_label", void).await,
        Err("invalid-state".into())
    );
    Ok(())
}

#[tokio::test]
async fn venda_cancelada_antes_da_etiqueta_nao_compra_uma_depois() -> Result<(), String> {
    let (s, files, _) = shipping();
    let void = json!({ "sale_id": "sal_1", "resolution_id": "res_1" });
    assert_eq!(call(&s, "void_label", void).await?["voided"], false);
    // O `orders.sale.ready.v1` atrasado chega depois do cancelamento.
    s.buy_label("sal_1").await.map_err(|p| p.code)?;
    assert_eq!(files.keys(), Vec::<String>::new());
    Ok(())
}
