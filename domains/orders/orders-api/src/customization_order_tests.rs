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
    let text = serde_json::to_string(&crate::customization::public_items(
        &sale.items,
        Some(&sale.number),
    ))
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

/// Venda paga com uma peça comum e duas versões personalizadas do pano.
async fn paid_sale(o: &Orders) -> Result<String, String> {
    approved(o, "cus_01A").await?;
    let mut second = request("cus_01B");
    second["specification"]["options"][0]["value"] = json!("Azul");
    second["specification"]["text"] = json!("Casa da Vó");
    second["specification"]["instructions"] = json!(["Letra cursiva"]);
    create(o, second).await?;
    let (rec, v) = o
        .customization("cus_01B")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?;
    o.answer_customization(rec, v, ArtisanResponse::Approve {})
        .await
        .map_err(|p| p.code)?;
    let order = new_order(
        "ord_1",
        &[
            line(None, 4800),
            line(Some("cus_01A"), 4800),
            line(Some("cus_01B"), 4800),
        ],
    )?;
    o.create_order(order).await.map_err(|p| p.code)?;
    o.mark_paid("ord_1").await.map_err(|p| p.code)?;
    Ok(o.order("ord_1").await.map_err(|p| p.code)?.sale_ids[0].clone())
}

#[tokio::test]
async fn comanda_sem_conversa_nem_quem_comprou_uma_por_versao() -> Result<(), String> {
    let o = orders_with(Arc::new(Catalog::default()));
    let sale_id = paid_sale(&o).await?;
    let r = crate::customization_api::tests::as_storefront(
        &o,
        STF,
        &["pedidos"],
        saci_commerce_kit::http::Request::new("GET", &format!("/v1/orders/me/sales/{sale_id}")),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).map_err(|e| e.to_string())?;
    let comandas: Vec<&Value> = v["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter_map(|i| i.get("comanda"))
        .collect();
    assert_eq!(
        comandas.len(),
        2,
        "duas versões da mesma peça, duas comandas"
    );
    assert_eq!(
        comandas[1],
        &json!({
            "sale_number": comandas[1]["sale_number"], "customization_id": "cus_01B",
            "item": "Pano de prato pintado à mão", "quantity": 1,
            "options": [{ "name": "Cor do pano", "value": "Azul" }, { "name": "Tamanho", "value": "M" }],
            "text": "Casa da Vó", "instructions": ["Letra cursiva"],
            "image": { "format": "png", "width": 1800, "height": 1800 },
        })
    );
    let custom = &v["items"][2]["customization"];
    assert_eq!(
        custom["summary"],
        "Cor do pano: Azul · Tamanho: M · Texto para a peça: Casa da Vó"
    );
    assert_eq!(custom["details"][3], "Instrução: Letra cursiva");
    for c in &comandas {
        let text = c.to_string();
        for leaked in ["acc_", "upl_", "Ana", "Recife", "claim", "cnv_"] {
            assert!(!text.contains(leaked), "{leaked} na comanda {text}");
        }
    }
    assert!(!r.body.contains("upl_"));
    Ok(())
}

#[tokio::test]
async fn imagem_da_venda_so_da_dona_e_ate_90_dias_da_entrega() -> Result<(), String> {
    let clock = Arc::new(saci_commerce_kit::clock::FixedClock::at(1_796_904_000));
    let mut o = orders_with(Arc::new(Catalog::default()));
    o.clock = clock.clone();
    let sale_id = paid_sale(&o).await?;
    let path = |variant: &str| {
        format!("/v1/orders/me/sales/{sale_id}/customizations/cus_01A/image?variant={variant}")
    };
    let get = |stf: &'static str, p: String| {
        let o = &o;
        async move {
            crate::customization_api::tests::as_storefront(
                o,
                stf,
                &["pedidos"],
                saci_commerce_kit::http::Request::new("GET", &p),
            )
            .await
        }
    };
    let r = get(STF, path("original")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("production.png") || r.body.contains("original.png"));
    assert_eq!(get("stf_01OUTRA", path("original")).await.status, 404);
    assert_eq!(get(STF, path("tela-cheia")).await.status, 422);
    // O acesso fica registrado.
    let log = o
        .store
        .query_all(keys::sale(&sale_id), "IMGACCESS#".into())
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].doc["variant"], "original");

    // Entregue: 90 dias abre, 91 não.
    let (mut sale, version): (SaleRecord, u64) = o.sale(&sale_id).await.map_err(|p| p.code)?;
    sale.shipping.delivered_at = Some("2026-12-10T12:00:00Z".into());
    sale.status = "delivered".into();
    o.store
        .write(vec![saci_commerce_kit::store::WriteOp::replace(
            saci_commerce_kit::store::Item::new(keys::sale(&sale_id), keys::META, &sale)
                .map_err(|e| e.to_string())?,
            version,
        )])
        .await
        .map_err(|e| e.to_string())?;
    clock.advance(90 * 86_400);
    assert_eq!(get(STF, path("preview")).await.status, 200);
    clock.advance(86_400);
    assert_eq!(get(STF, path("preview")).await.status, 404);
    Ok(())
}

#[tokio::test]
async fn exportacao_leva_os_pedidos_e_a_imagem_so_para_quem_pediu() -> Result<(), String> {
    use saci_export::{FileResolver, MemorySink, ObjectRef, Section};
    let o = orders_with(Arc::new(Catalog::default()));
    paid_sale(&o).await?;
    create(&o, request("cus_01C")).await?;
    let resolvers = || {
        vec![FileResolver::url(
            "https://files.saci.art.br/customizations/",
            "customizations",
            "customizations/",
        )]
    };
    let png = b"\x89PNG-teste".to_vec();

    // Uma rodada só (o estado da exportação é por pedido): quem pediu também
    // é dono da vitrine que vendeu, e as duas seções ficam em pastas próprias.
    let sink = Arc::new(MemorySink::new());
    sink.add_source(
        ObjectRef {
            bucket: "customizations".into(),
            key: "customizations/pending/upl_01JEX1/original.png".into(),
        },
        png.clone(),
    );
    saci_commerce_kit::export::run_in_memory(
        o,
        "acc_01JC8Z3K4Q",
        vec![Section::BuyerOrders, Section::SellerFinance],
        true,
        resolvers(),
        sink.clone(),
    )
    .await
    .map_err(|p| p.code)?;
    let objects = sink.objects();
    let part = |seller: bool| -> Vec<(&String, &Vec<u8>)> {
        objects
            .iter()
            .filter(|(k, _)| k.contains("lojista") == seller)
            .collect()
    };
    let text = |items: &[(&String, &Vec<u8>)]| {
        items
            .iter()
            .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let buyer = part(false);
    let buyer_text = text(&buyer);
    for id in ["cus_01A", "cus_01B", "cus_01C"] {
        assert!(buyer_text.contains(id), "{id} fora da exportação");
    }
    assert!(buyer_text.contains("personalizacoes"));
    assert!(!buyer_text.contains("claim_digest"));
    assert!(
        buyer.iter().any(|(_, b)| *b == &png),
        "a imagem foi copiada"
    );

    let seller = part(true);
    let seller_text = text(&seller);
    let keys: Vec<&String> = objects.keys().collect();
    let compact: String = seller_text.split_whitespace().collect();
    assert_eq!(
        compact.matches("\"customized\":true").count(),
        2,
        "{keys:?} {seller_text}"
    );
    for leaked in [
        "cus_",
        "upl_",
        "Verde",
        "Casa da Vó",
        "personalizacoes",
        "acc_01JC8Z3K4Q",
    ] {
        assert!(
            !seller_text.contains(leaked),
            "{leaked} na exportação do lojista"
        );
    }
    assert!(!seller.iter().any(|(_, b)| *b == &png));
    Ok(())
}

#[tokio::test]
async fn exclusao_encerra_os_abertos_e_guarda_os_comprados() -> Result<(), String> {
    use saci_commerce_kit::privacy::{PrivacyParticipant, PrivacySubject};
    let media = Arc::new(crate::customization::tests::Media::default());
    let o =
        crate::customization::tests::orders_with_media(Arc::new(Catalog::default()), media.clone());
    paid_sale(&o).await?;
    create(&o, request("cus_01C")).await?;
    let before = media.0.lock().map(|c| c.len()).unwrap_or_default();
    let counts = o
        .execute(&PrivacySubject {
            request_id: "prv_1".into(),
            account_id: "acc_01JC8Z3K4Q".into(),
            kind: Some("delete".into()),
            roles: vec!["buyer".into()],
            storefront_ids: vec![],
        })
        .await
        .map_err(|p| format!("{p:?}"))?;
    let open = o
        .customization("cus_01C")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?
        .0;
    assert_eq!(
        (open.status.as_str(), open.closed_reason.as_deref()),
        ("closed", Some("account_closed"))
    );
    for id in ["cus_01A", "cus_01B"] {
        let r = o
            .customization(id)
            .await
            .map_err(|p| p.code)?
            .ok_or("sumiu")?
            .0;
        assert_eq!(
            r.closed_reason.as_deref(),
            Some("paid"),
            "{id} segue com a venda"
        );
    }
    let calls: Vec<(String, Value)> = media
        .0
        .lock()
        .map(|c| c[before..].to_vec())
        .unwrap_or_default();
    let discards: Vec<&Value> = calls
        .iter()
        .filter(|(op, _)| op == "discard_customization_image")
        .map(|(_, b)| b)
        .collect();
    assert_eq!(
        discards.len(),
        1,
        "só a imagem do pedido aberto sai: {calls:?}"
    );
    assert_eq!(discards[0]["reason"], "privacy");
    assert!(counts.retained >= 2);
    let index = o
        .store
        .query_all(keys::account("acc_01JC8Z3K4Q"), "CUS#".into())
        .await
        .map_err(|e| e.to_string())?;
    assert!(index.is_empty(), "o índice da conta sai");
    // A venda continua com a cópia da especificação (guarda legal).
    let ord = o.order("ord_1").await.map_err(|p| p.code)?;
    let (sale, _): (SaleRecord, u64) = o.sale(&ord.sale_ids[0]).await.map_err(|p| p.code)?;
    assert_eq!(
        sale.items
            .iter()
            .filter(|i| i.customization.is_some())
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn a_compra_guarda_a_imagem_antes_da_cobranca() -> Result<(), String> {
    let media = Arc::new(crate::customization::tests::Media::default());
    let o =
        crate::customization::tests::orders_with_media(Arc::new(Catalog::default()), media.clone());
    approved(&o, "cus_01A").await?;
    o.create_order(new_order("ord_1", &[line(Some("cus_01A"), 4800)])?)
        .await
        .map_err(|p| p.code)?;
    let keeps: Vec<Value> = media
        .0
        .lock()
        .map(|c| {
            c.iter()
                .filter(|(op, _)| op == "keep_customization_image")
                .map(|(_, b)| b.clone())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        keeps,
        [json!({ "upload_id": "upl_01JEX1", "customization_id": "cus_01A", "order_id": "ord_1" })]
    );
    Ok(())
}

#[tokio::test]
async fn compra_que_nao_se_paga_devolve_o_pedido_e_a_imagem() -> Result<(), String> {
    let media = Arc::new(crate::customization::tests::Media::default());
    let clock = Arc::new(saci_commerce_kit::clock::FixedClock::at(1_796_904_000));
    let mut o =
        crate::customization::tests::orders_with_media(Arc::new(Catalog::default()), media.clone());
    o.clock = clock.clone();
    approved(&o, "cus_01A").await?;
    approved(&o, "cus_01B").await?;
    let ops = |op: &str| -> Vec<Value> {
        media
            .0
            .lock()
            .map(|c| {
                c.iter()
                    .filter(|(o, _)| o == op)
                    .map(|(_, b)| b.clone())
                    .collect()
            })
            .unwrap_or_default()
    };

    // Pix vencido ou cartão recusado: o checkout cancela o pedido.
    o.create_order(new_order("ord_1", &[line(Some("cus_01A"), 4800)])?)
        .await
        .map_err(|p| p.code)?;
    o.cancel("ord_1").await.map_err(|p| p.code)?;
    let rec = o
        .customization("cus_01A")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?
        .0;
    assert_eq!(
        (rec.status.as_str(), rec.order_id.as_deref()),
        ("approved", None)
    );
    assert_eq!(
        ops("release_customization_image"),
        [json!({ "upload_id": "upl_01JEX1", "customization_id": "cus_01A" })]
    );
    // Repetir o cancelamento não solta de novo.
    o.cancel("ord_1").await.map_err(|p| p.code)?;
    assert_eq!(ops("release_customization_image").len(), 1);

    // Uma nova compra com o mesmo cus_ funciona.
    let again = o
        .create_order(new_order("ord_2", &[line(Some("cus_01A"), 4800)])?)
        .await
        .map_err(|p| p.code)?;
    assert_eq!(again["subtotal"]["amount"], 6200);
    let rec = o
        .customization("cus_01A")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?
        .0;
    assert_eq!(
        (rec.status.as_str(), rec.order_id.as_deref()),
        ("ordered", Some("ord_2"))
    );

    // Fora do prazo para pagar: o pedido se encerra e a imagem sai.
    o.create_order(new_order("ord_3", &[line(Some("cus_01B"), 4800)])?)
        .await
        .map_err(|p| p.code)?;
    clock.advance(121 * 3600);
    o.cancel("ord_3").await.map_err(|p| p.code)?;
    let rec = o
        .customization("cus_01B")
        .await
        .map_err(|p| p.code)?
        .ok_or("sumiu")?
        .0;
    assert_eq!(
        (rec.status.as_str(), rec.closed_reason.as_deref()),
        ("closed", Some("customer_timeout"))
    );
    assert_eq!(
        ops("release_customization_image").len(),
        1,
        "não solta o que vai ser apagado"
    );
    assert_eq!(
        ops("discard_customization_image")
            .last()
            .map(|b| b["reason"].clone()),
        Some(json!("closed"))
    );
    Ok(())
}

#[tokio::test]
async fn o_papel_do_assistant_so_alcanca_as_operacoes_dele() -> Result<(), String> {
    use saci_commerce_kit::internal::{InternalHandler, Restricted};
    let o = orders_with(Arc::new(Catalog::default()));
    approved(&o, "cus_01A").await?;
    o.create_order(new_order("ord_1", &[line(Some("cus_01A"), 4800)])?)
        .await
        .map_err(|p| p.code)?;
    let assistant = Restricted {
        inner: Arc::new(o.clone()),
        ops: crate::customization::ASSISTANT_OPS,
    };
    for op in [
        "mark_paid",
        "create_order",
        "cancel",
        "customizations_for_checkout",
        "sale_parties",
        "closure_blockers",
    ] {
        let r = assistant.call(op, json!({ "order_id": "ord_1" })).await;
        assert_eq!(
            r.err().map(|p| p.code).as_deref(),
            Some("forbidden"),
            "{op}"
        );
    }
    // Nada mudou: a compra segue aguardando pagamento.
    assert_eq!(
        o.order("ord_1").await.map_err(|p| p.code)?.status,
        "awaiting-payment"
    );
    // A operação dela passa.
    let created = assistant
        .call("create_customization", request("cus_01Z"))
        .await
        .map_err(|p| p.code)?;
    assert_eq!(created["status"], "awaiting_artisan");
    Ok(())
}
