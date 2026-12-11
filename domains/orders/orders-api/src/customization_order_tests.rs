//! Pedido de personalização na compra (tarefa 26).

use std::sync::Arc;

use saci_commerce_kit::store::StoreExt;
use serde_json::{Value, json};

use crate::api::Orders;
use crate::customization::ArtisanResponse;
use crate::customization::tests::{Catalog, PANO, STF, create, orders_with, request};
use crate::internal::NewOrder;
use crate::model::{SaleRecord, keys};

/// Um pedido aprovado com preço e prazo propostos (R$ 62,00, 12 dias).
async fn approved(o: &Orders, id: &str) -> Result<String, String> {
    let out = create(o, request(id)).await?;
    let (rec, v) = o
        .customization(id)
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?;
    let rec = o
        .answer_customization(
            rec,
            v,
            ArtisanResponse::ProposeChange {
                unit_price: Some(saci_commerce_kit::types::Money::brl(6200)),
                price_reason: Some("labor".into()),
                production_days: Some(12),
                days_reason: Some("quantity".into()),
            },
        )
        .await
        .map_err(|p| p.code)?;
    let (_, v) = o
        .customization(id)
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?;
    o.accept_customization(
        rec,
        v,
        &crate::customization::ProposalAcceptance {
            unit_price: saci_commerce_kit::types::Money::brl(6200),
            production_days: 12,
        },
    )
    .await
    .map_err(|p| p.code)?;
    out["claim_token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "sem comprovante".into())
}

fn line(customization: Option<&str>, price: i64) -> Value {
    let mut l = json!({
        "listing_id": PANO, "title": "Pano de prato pintado à mão", "storefront_id": STF,
        "storefront_name": "Ateliê Barro Vivo", "quantity": 1,
        "unit_price": { "amount": price, "currency": "BRL" }, "production_days": 0,
    });
    if let Some(c) = customization {
        l["customization_id"] = json!(c);
    }
    l
}

fn new_order(id: &str, lines: &[Value]) -> Result<NewOrder, String> {
    serde_json::from_value(json!({
        "order_id": id, "account_id": "acc_01JC8Z3K4Q", "payment_method": "pix",
        "address_ref": "addr_1", "destination": "Recife, PE",
        "buyer": { "first_name": "Ana", "city": "Recife", "state": "PE" },
        "lines": lines,
        "shipping": [{ "storefront_id": STF, "service": "PAC", "price": { "amount": 1500, "currency": "BRL" }, "days": { "min": 3, "max": 5 } }],
    }))
    .map_err(|e| e.to_string())
}

#[tokio::test]
async fn checkout_recebe_preco_e_prazo_combinados() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let token = approved(&o, "cus_01A").await?;
    create(&o, request("cus_01B")).await?;
    let ask = |id: &str, token: &str| json!({ "items": [{ "customization_id": id, "claim_token": token, "listing_id": PANO, "quantity": 1 }] });
    let out = o
        .customizations_for_checkout(ask("cus_01A", &token))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(out["items"][0]["unit_price"]["amount"], 6200);
    assert_eq!(out["items"][0]["production_days"], 12);
    assert_eq!(out["items"][0]["storefront_id"], STF);
    assert_eq!(out["items"][0]["upload_id"], "upl_01JEX1");
    // Sem aceite.
    let b = o.claim_token("cus_01B");
    assert_eq!(
        o.customizations_for_checkout(ask("cus_01B", &b))
            .await
            .err()
            .map(|p| p.code)
            .as_deref(),
        Some("customization-not-approved")
    );
    // Comprovante errado.
    assert_eq!(
        o.customizations_for_checkout(ask("cus_01A", &b))
            .await
            .err()
            .map(|p| p.code)
            .as_deref(),
        Some("not-found")
    );
    // Outra quantidade.
    let mut wrong = ask("cus_01A", &token);
    wrong["items"][0]["quantity"] = json!(2);
    assert_eq!(
        o.customizations_for_checkout(wrong)
            .await
            .err()
            .map(|p| p.code)
            .as_deref(),
        Some("customization-unavailable")
    );
    Ok(())
}

#[tokio::test]
async fn mesma_peca_comum_e_personalizada_numa_transacao_e_cus_de_uso_unico() -> Result<(), String>
{
    let o = orders_with(Arc::new(Catalog::default()));
    approved(&o, "cus_01A").await?;
    // O checkout manda o preço do catálogo; o combinado prevalece.
    let order = new_order("ord_1", &[line(None, 4800), line(Some("cus_01A"), 4800)])?;
    let view = o.create_order(order).await.map_err(|p| p.code)?;
    assert_eq!(view["subtotal"]["amount"], 4800 + 6200);
    let sale_id = view["package_count"].as_u64().ok_or("pacotes")?;
    assert_eq!(sale_id, 1);
    let ord = o.order("ord_1").await.map_err(|p| p.code)?;
    let (sale, _) = o.sale(&ord.sale_ids[0]).await.map_err(|p| p.code)?;
    let custom: Vec<&crate::model::SaleItem> = sale
        .items
        .iter()
        .filter(|i| i.customization.is_some())
        .collect();
    assert_eq!(sale.items.len(), 2);
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].unit_price.amount, 6200);
    let copy = custom[0].customization.as_ref().ok_or("cópia")?;
    assert_eq!(copy["customization_id"], "cus_01A");
    assert_eq!(copy["options"][0]["value"], "Verde");
    assert_eq!(sale.deadline["source"], "agreed");
    assert_eq!(
        sale.deadline["production_days"], 12,
        "o prazo mais longo vale para a venda"
    );
    // O índice do anúncio foi gravado uma vez.
    let idx = o
        .store
        .query_all(keys::listing(PANO), "SAL#".into())
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(idx.len(), 1);
    let rec = o
        .customization("cus_01A")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?
        .0;
    assert_eq!(
        (rec.status.as_str(), rec.order_id.as_deref()),
        ("ordered", Some("ord_1"))
    );
    // A vitrine não vê o envio da imagem na venda.
    let text = serde_json::to_string(&crate::customization::public_items(&sale.items))
        .map_err(|e| e.to_string())?;
    assert!(!text.contains("upl_"));

    // Repetir a saga devolve o mesmo pedido.
    let again = o
        .create_order(new_order(
            "ord_1",
            &[line(None, 4800), line(Some("cus_01A"), 4800)],
        )?)
        .await
        .map_err(|p| p.code)?;
    assert_eq!(again["subtotal"], view["subtotal"]);
    // Usar o cus_ noutra compra: 409, não "pedido já existe".
    let reuse = o
        .create_order(new_order("ord_2", &[line(Some("cus_01A"), 4800)])?)
        .await;
    assert_eq!(
        reuse.err().map(|p| p.code).as_deref(),
        Some("customization-unavailable")
    );

    // Pago: o cus_ se encerra como paid e a venda conta os 12 dias úteis.
    o.mark_paid("ord_1").await.map_err(|p| p.code)?;
    let rec = o
        .customization("cus_01A")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?
        .0;
    assert_eq!(
        (rec.status.as_str(), rec.closed_reason.as_deref()),
        ("closed", Some("paid"))
    );
    let (sale, _): (SaleRecord, u64) = o.sale(&ord.sale_ids[0]).await.map_err(|p| p.code)?;
    // 10/12/2026 + 14 dias úteis (12 + 2): pula 25/12 e 01/01.
    assert_eq!(sale.deadline["ship_by"], "2026-12-31T12:00:00Z");
    Ok(())
}
