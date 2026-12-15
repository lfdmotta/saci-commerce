//! Operações internas dos pedidos (função `orders-internal`) e o consumidor
//! de eventos que avança as vendas.
//!
//! | Operação | Quem chama | O que faz |
//! | --- | --- | --- |
//! | `create_order` | `checkout` | Cria o pedido e uma venda por vitrine, aguardando pagamento |
//! | `mark_paid` | `checkout` | Pagamento confirmado: as vendas entram em produção, com prazo |
//! | `cancel` | `checkout` | Pagamento recusado ou Pix vencido |
//! | `order_status` | `checkout` | Pedido e situação, para `GET /v1/checkout/orders/{id}/payment` |
//! | `listing_has_open_orders` | `catalog` | Peça com venda em aberto não pode ser retirada |
//! | `storefront_to_do` | `sellers` | Vendas "a fazer" (painel) |
//! | `sale_for_review` | `reviews` | Venda da conta e já entregue? |
//! | `sale_summary` | `shipping` | Vitrine, situação e rastreio de uma venda |
//! | `sale_for_label` | `shipping` | Remetente e destinatário da etiqueta (só em `awaiting_shipment`) |
//! | `sale_parties` | `notifications` | Conta de quem comprou e vitrine |
//! | `support_orders` | `assistant`, `support` (história 09) | Pedidos de uma pessoa, sem endereço ([`crate::support_orders`]) |
//! | `cancel_sale`, `open_return`, `close_return`, `refund_sale`, `create_replacement` | `support` (história 09) | O que o atendimento faz na venda ([`crate::returns`], [`crate::replacement`]) |
//! | `purchase_signals` | `assistant` (história 07) | Peças das compras confirmadas da conta: só id e data |

use saci_commerce_kit::business_days::Calendar;
use saci_commerce_kit::events::{ConsumeError, Consumer, Event, data};
use saci_commerce_kit::internal::{self, InternalHandler, payload, reply, unknown_op};
use saci_commerce_kit::problem::{internal as internal_error, not_found, problem};
use saci_commerce_kit::store::{Expect, Item, StoreError, StoreExt, WriteOp};
use saci_commerce_kit::types::Money;
use saci_commerce_kit::{BoxFut, Problem};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Orders, sale_event};
use crate::model::{
    Days, OrderLine, OrderRecord, SaleIndex, SaleItem, SaleRecord, SaleShipping, group_of, keys,
    sale_status as st,
};

/// Pedido novo, como o checkout manda (nenhum dado pessoal além do primeiro nome e da cidade).
#[derive(Debug, Clone, Deserialize)]
pub struct NewOrder {
    /// Id escolhido pelo checkout (idempotência da saga).
    pub order_id: String,
    /// Conta, quando há.
    #[serde(default)]
    pub account_id: Option<String>,
    /// `pix`, `credito` ou `debito`.
    pub payment_method: String,
    /// Endereço no cofre.
    pub address_ref: String,
    /// "Cidade, UF".
    pub destination: String,
    /// `{ first_name, city, state }`.
    pub buyer: Value,
    /// Linhas, com o preço do catálogo.
    pub lines: Vec<OrderLine>,
    /// Frete por vitrine.
    pub shipping: Vec<ShippingChoice>,
}

/// Frete escolhido para uma vitrine.
#[derive(Debug, Clone, Deserialize)]
pub struct ShippingChoice {
    /// Vitrine.
    pub storefront_id: String,
    /// Serviço.
    pub service: String,
    /// Preço.
    pub price: Money,
    /// Prazo.
    pub days: Days,
}

#[derive(Debug, Deserialize)]
struct OrderRef {
    order_id: String,
}

#[derive(Debug, Deserialize)]
struct SaleRef {
    sale_id: String,
    #[serde(default)]
    account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StorefrontRef {
    storefront_id: String,
}

#[derive(Debug, Deserialize)]
struct ListingRef {
    listing_id: String,
}

impl Orders {
    /// Próximo número legível (contador com escrita condicional).
    async fn next_number(&self) -> Result<String, Problem> {
        for _ in 0..10 {
            let current = self.store.get("SEQ", "ORDER").await?;
            let (n, expect, version) = match &current {
                Some(i) => (
                    i.doc["n"].as_u64().unwrap_or(48_300),
                    Expect::Version(i.version),
                    i.version + 1,
                ),
                None => (48_300, Expect::Absent, 1),
            };
            let item = Item::new("SEQ", "ORDER", &json!({ "n": n + 1 }))?.with_version(version);
            match self.store.write(vec![WriteOp::Put { item, expect }]).await {
                Ok(()) => return Ok((n + 1).to_string()),
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    /// Cria o pedido e as vendas. Repetir com o mesmo `order_id` devolve o existente.
    pub async fn create_order(&self, new: NewOrder) -> Result<Value, Problem> {
        if let Some((existing, _)) = self
            .store
            .load::<OrderRecord>(&keys::order(&new.order_id), keys::META)
            .await?
        {
            return self.order_view(&existing).await;
        }
        // Linhas personalizadas (história 08): o preço e o prazo combinados
        // valem, e o pedido passa a `ordered` na mesma transação.
        let mut new = new;
        let mut customizations = Vec::new();
        for line in &mut new.lines {
            let Some(cus) = line.customization_id.clone() else {
                continue;
            };
            let (mut record, version) = self
                .approved_customization(&cus, None, &line.listing_id, line.quantity)
                .await
                .map_err(|p| {
                    if p.code == "not-found" {
                        problem("customization-unavailable")
                    } else {
                        p
                    }
                })?;
            line.unit_price = record
                .agreed_price
                .clone()
                .ok_or_else(|| problem("customization-unavailable"))?;
            line.production_days = record.agreed_days.unwrap_or(line.production_days);
            record.status = crate::customization::status::ORDERED.into();
            record.order_id = Some(new.order_id.clone());
            record.updated_at = self.clock.rfc3339();
            customizations.push((record, version));
        }
        let number = self.next_number().await?;
        let at = self.clock.rfc3339();
        let subtotal: i64 = new
            .lines
            .iter()
            .map(|l| l.unit_price.amount * i64::from(l.quantity))
            .sum();
        let freight: i64 = new.shipping.iter().map(|s| s.price.amount).sum();
        let mut sales = Vec::new();
        for choice in &new.shipping {
            let lines: Vec<&OrderLine> = new
                .lines
                .iter()
                .filter(|l| l.storefront_id == choice.storefront_id)
                .collect();
            let Some(first) = lines.first() else { continue };
            // Outras peças da vitrine seguem o prazo mais longo.
            let production = lines.iter().map(|l| l.production_days).max().unwrap_or(0);
            let agreed = lines.iter().any(|l| l.customization_id.is_some());
            sales.push(SaleRecord {
                id: saci_ids::Id::new(saci_ids::prefix::SALE).to_string(),
                order_id: new.order_id.clone(),
                number: format!("{number}-{}", sales.len() + 1),
                storefront_id: choice.storefront_id.clone(),
                storefront_name: first.storefront_name.clone(),
                account_id: new.account_id.clone(),
                status: st::PENDING_PAYMENT.into(),
                placed_at: at.clone(),
                updated_at: at.clone(),
                buyer: new.buyer.clone(),
                items: lines
                    .iter()
                    .map(|l| SaleItem {
                        listing_id: l.listing_id.clone(),
                        title: l.title.clone(),
                        photo_url: l.photo_url.clone(),
                        quantity: l.quantity,
                        unit_price: l.unit_price.clone(),
                        customization: l.customization_id.as_ref().and_then(|id| {
                            customizations
                                .iter()
                                .find(|(r, _)| &r.id == id)
                                .map(|(r, _)| Self::sale_copy(r))
                        }),
                    })
                    .collect(),
                deadline: json!({
                    "ship_by": at,
                    "source": if agreed { "agreed" } else { "listing" },
                    "production_days": production,
                }),
                shipping: SaleShipping {
                    service: choice.service.clone(),
                    price: choice.price.clone(),
                    days: choice.days,
                    label_available: false,
                    tracking_code: None,
                    shipped_at: None,
                    delivered_at: None,
                    estimated_delivery: None,
                },
                address_ref: Some(new.address_ref.clone()),
                address_fixture: None,
                invoice: Some(json!({ "required": false })),
                return_info: None,
                returns: Vec::new(),
                refunded: 0,
                production_started_at: None,
                production_started_by: None,
                replacement_of: None,
                ticket_protocol: None,
                history: Vec::new(),
            });
        }
        let order = OrderRecord {
            id: new.order_id.clone(),
            number,
            account_id: new.account_id.clone(),
            status: "awaiting-payment".into(),
            lines: new.lines.clone(),
            subtotal: Money::brl(subtotal),
            shipping: Money::brl(freight),
            total: Money::brl(subtotal + freight),
            delivery_days: Days {
                min: new.shipping.iter().map(|s| s.days.min).max().unwrap_or(0),
                max: new.shipping.iter().map(|s| s.days.max).max().unwrap_or(0),
            },
            address_ref: Some(new.address_ref),
            destination: new.destination,
            payment_method: new.payment_method,
            sale_ids: sales.iter().map(|s| s.id.clone()).collect(),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let mut ops = vec![WriteOp::create(Item::new(
            keys::order(&order.id),
            keys::META,
            &order,
        )?)];
        if let Some(account) = &order.account_id {
            ops.push(WriteOp::put(Item::new(
                keys::account(account),
                format!("ORD#{at}#{}", order.id),
                &json!({}),
            )?));
        }
        for s in &sales {
            ops.push(WriteOp::create(Item::new(
                keys::sale(&s.id),
                keys::META,
                s,
            )?));
            ops.push(WriteOp::put(Item::new(
                keys::storefront(&s.storefront_id),
                format!("SAL#{}", s.id),
                &SaleIndex::from(s),
            )?));
            // Uma vez por anúncio: a mesma peça pode vir comum e personalizada.
            let mut listings: Vec<&str> = s.items.iter().map(|i| i.listing_id.as_str()).collect();
            listings.sort_unstable();
            listings.dedup();
            for listing in listings {
                ops.push(WriteOp::put(Item::new(
                    keys::listing(listing),
                    format!("SAL#{}", s.id),
                    &json!({}),
                )?));
            }
        }
        for (record, version) in &customizations {
            ops.extend(self.customization_writes(record, Some(*version))?);
        }
        match self.store.write(ops).await {
            Ok(()) => {}
            Err(StoreError::Conflict) => {
                // O pedido já existe (repetição da saga) ou um `cus_` já foi usado.
                if self
                    .store
                    .load::<OrderRecord>(&keys::order(&order.id), keys::META)
                    .await?
                    .is_none()
                {
                    return Err(problem("customization-unavailable"));
                }
            }
            Err(e) => return Err(e.into()),
        }
        // Antes da cobrança, a imagem passa à guarda do pedido (DT-7): a falha
        // volta ao `checkout`, que cancela a compra sem cobrar.
        self.keep_customization_images(&order).await?;
        self.order_view(&self.order(&order.id).await?).await
    }

    /// Pagamento confirmado: vendas em produção, com o prazo de postagem.
    pub async fn mark_paid(&self, order_id: &str) -> Result<Value, Problem> {
        let (mut order, version) = self
            .store
            .load::<OrderRecord>(&keys::order(order_id), keys::META)
            .await?
            .ok_or_else(not_found)?;
        if order.status == "awaiting-payment" {
            order.status = "paid".into();
            order.updated_at = self.clock.rfc3339();
            self.store
                .write(vec![WriteOp::replace(
                    Item::new(keys::order(order_id), keys::META, &order)?,
                    version,
                )])
                .await?;
        }
        let now = self.clock.now();
        // Dias úteis pela ANBIMA (história 08, S-31): ano fora do arquivo é erro, nunca palpite.
        let calendar = Calendar::anbima().map_err(|e| internal_error(&e))?;
        for id in &order.sale_ids {
            let result = self
                .transition(
                    id,
                    &[st::PENDING_PAYMENT],
                    st::IN_PRODUCTION,
                    |s| {
                        // Prazo: produção + 2 dias úteis para embalar, contados do
                        // dia útil seguinte ao pagamento; previsão: + o prazo da
                        // transportadora, também em dias úteis.
                        let production = s.deadline["production_days"]
                            .as_u64()
                            .and_then(|d| u32::try_from(d).ok())
                            .unwrap_or(0);
                        let ship_by = calendar
                            .add_to_instant(now, production.saturating_add(2))
                            .map_err(|e| internal_error(&e))?;
                        s.deadline["ship_by"] = json!(saci_commerce_kit::clock::rfc3339(ship_by));
                        let eta = calendar
                            .add_to_instant(ship_by, s.shipping.days.max)
                            .map_err(|e| internal_error(&e))?;
                        s.shipping.estimated_delivery =
                            Some(saci_commerce_kit::clock::rfc3339(eta));
                        Ok(())
                    },
                    None,
                )
                .await;
            match result {
                Ok(sale) => self.schedule_ship_reminder(&sale).await?,
                Err(e) if e.code == "invalid-state" => {}
                Err(e) => return Err(e),
            }
        }
        let used: Vec<String> = order
            .lines
            .iter()
            .filter_map(|l| l.customization_id.clone())
            .collect();
        self.settle_paid_customizations(order_id, &used).await?;
        self.order_view(&self.order(order_id).await?).await
    }

    /// Cancela um pedido não pago.
    pub async fn cancel(&self, order_id: &str) -> Result<Value, Problem> {
        let (mut order, version) = self
            .store
            .load::<OrderRecord>(&keys::order(order_id), keys::META)
            .await?
            .ok_or_else(not_found)?;
        if matches!(order.status.as_str(), "awaiting-payment" | "cancelled") {
            // Antes de marcar: a repetição (varredura) solta o que faltou.
            self.release_customizations(&order).await?;
        }
        if order.status == "awaiting-payment" {
            order.status = "cancelled".into();
            order.updated_at = self.clock.rfc3339();
            self.store
                .write(vec![WriteOp::replace(
                    Item::new(keys::order(order_id), keys::META, &order)?,
                    version,
                )])
                .await?;
            for id in &order.sale_ids {
                let _ = self
                    .transition(id, &[st::PENDING_PAYMENT], st::CANCELLED, |_| Ok(()), None)
                    .await;
            }
        }
        self.order_view(&self.order(order_id).await?).await
    }
}

/// Pedido de `purchase_signals`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurchaseSignalsRequest {
    /// Conta.
    pub account_id: String,
    /// Até 10.
    pub limit: usize,
}

impl Orders {
    /// As peças das compras confirmadas da conta, as mais recentes primeiro,
    /// sem repetir peça (história 07). Fica de fora o pedido cancelado, o que
    /// espera pagamento e o que teve todas as vendas canceladas. Só o id da
    /// peça e a data: nem valor, nem vitrine, nem endereço.
    ///
    /// # Errors
    ///
    /// `validation-failed` com `limit` fora de 1 a 10.
    pub async fn purchase_signals(
        &self,
        req: &PurchaseSignalsRequest,
    ) -> Result<Vec<Value>, Problem> {
        if req.limit == 0 || req.limit > 10 {
            return Err(saci_commerce_kit::problem::invalid(
                "limit",
                "Use de 1 a 10.",
            ));
        }
        let index = self
            .store
            .query_all(keys::account(&req.account_id), "ORD#".into())
            .await?;
        let mut out: Vec<Value> = Vec::new();
        for entry in index.iter().rev() {
            let Some((_, order_id)) = entry.sk.rsplit_once('#') else {
                continue;
            };
            let Some((order, _)) = self
                .store
                .load::<OrderRecord>(&keys::order(order_id), keys::META)
                .await?
            else {
                continue;
            };
            if order.status != "paid" {
                continue;
            }
            let mut confirmed = false;
            for id in &order.sale_ids {
                let (sale, _) = self.sale(id).await?;
                confirmed |= sale.status != st::CANCELLED && sale.status != st::PENDING_PAYMENT;
            }
            if !confirmed {
                continue;
            }
            for line in &order.lines {
                if out.len() == req.limit {
                    return Ok(out);
                }
                if !out
                    .iter()
                    .any(|s| s["listing_id"] == line.listing_id.as_str())
                {
                    out.push(
                        json!({ "listing_id": line.listing_id, "purchased_at": order.created_at }),
                    );
                }
            }
        }
        Ok(out)
    }
}

/// Lê o pedido de uma operação do atendimento. Campo a mais é recusado.
fn request<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, Problem> {
    serde_json::from_value(body)
        .map_err(|e| saci_commerce_kit::problem::invalid("body", &format!("Pedido inválido: {e}")))
}

impl InternalHandler for Orders {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            match op {
                "create_customization" => self.create_customization(body).await,
                "customizations_for_checkout" => self.customizations_for_checkout(body).await,
                "purchase_signals" => {
                    let req: PurchaseSignalsRequest =
                        serde_json::from_value(body).map_err(|e| {
                            saci_commerce_kit::problem::invalid(
                                "account_id",
                                &format!("Pedido inválido: {e}"),
                            )
                        })?;
                    reply(&json!({ "items": self.purchase_signals(&req).await? }))
                }
                "create_order" => {
                    reply(&json!({ "order": self.create_order(payload(body)?).await? }))
                }
                "mark_paid" => reply(
                    &json!({ "order": self.mark_paid(&payload::<OrderRef>(body)?.order_id).await? }),
                ),
                "cancel" => reply(
                    &json!({ "order": self.cancel(&payload::<OrderRef>(body)?.order_id).await? }),
                ),
                "order_status" => {
                    let order = self.order(&payload::<OrderRef>(body)?.order_id).await?;
                    reply(
                        &json!({ "order": self.order_view(&order).await?, "status": order.status, "account_id": order.account_id }),
                    )
                }
                "listing_has_open_orders" => {
                    let id = payload::<ListingRef>(body)?.listing_id;
                    let open = !self
                        .store
                        .query_all(keys::listing(&id), "SAL#".into())
                        .await?
                        .is_empty();
                    reply(&json!({ "open": open }))
                }
                "storefront_to_do" => {
                    let id = payload::<StorefrontRef>(body)?.storefront_id;
                    let index = self
                        .store
                        .query_all(keys::storefront(&id), "SAL#".into())
                        .await?;
                    let count = index
                        .iter()
                        .filter(|i| {
                            group_of(i.doc["status"].as_str().unwrap_or_default())
                                == Some("a-fazer")
                        })
                        .count();
                    reply(&json!({ "count": count }))
                }
                "sale_for_review" => {
                    let r: SaleRef = payload(body)?;
                    let (sale, _) = self.sale(&r.sale_id).await?;
                    if sale.account_id.is_none() || sale.account_id != r.account_id {
                        return Err(not_found());
                    }
                    reply(&json!({
                        "storefront_id": sale.storefront_id,
                        "delivered": matches!(sale.status.as_str(), st::DELIVERED | st::INVOICED),
                        "city": sale.buyer["city"], "state": sale.buyer["state"],
                    }))
                }
                "sales_for_finance" => {
                    // As vendas de um pedido (ou uma venda), com os valores que o
                    // saci-finance precisa para lançar: peças, frete e serviço.
                    #[derive(serde::Deserialize)]
                    struct Ref {
                        #[serde(default)]
                        order_id: Option<String>,
                        #[serde(default)]
                        sale_id: Option<String>,
                    }
                    let r: Ref = payload(body)?;
                    let ids = match (&r.order_id, &r.sale_id) {
                        (_, Some(sale)) => vec![sale.clone()],
                        (Some(order), None) => self.order(order).await?.sale_ids,
                        (None, None) => return Err(saci_commerce_kit::problem::not_found()),
                    };
                    let mut items = Vec::new();
                    for id in &ids {
                        let (s, _) = self.sale(id).await?;
                        items.push(json!({
                            "sale_id": s.id, "order_id": s.order_id, "number": s.number,
                            "storefront_id": s.storefront_id, "placed_at": s.placed_at, "status": s.status,
                            "items_total": s.items_total(),
                            "quantity": s.items.iter().map(|i| i.quantity).sum::<u32>(),
                            "shipping": { "service": s.shipping.service, "price": s.shipping.price, "delivered_at": s.shipping.delivered_at },
                            "destination_state": s.buyer["state"],
                        }));
                    }
                    reply(&json!({ "items": items }))
                }
                "sale_summary" => {
                    let (s, _) = self.sale(&payload::<SaleRef>(body)?.sale_id).await?;
                    reply(
                        &json!({ "storefront_id": s.storefront_id, "status": s.status, "number": s.number, "tracking_code": s.shipping.tracking_code }),
                    )
                }
                "sale_for_label" => {
                    let (s, _) = self.sale(&payload::<SaleRef>(body)?.sale_id).await?;
                    if s.status != st::AWAITING_SHIPMENT {
                        return Err(problem("label-not-ready"));
                    }
                    let address = self
                        .address_for_sale(&s, "label")
                        .await?
                        .ok_or_else(not_found)?;
                    let summary: Value = internal::call(
                        self.internal.as_ref(),
                        "sellers",
                        "storefront_summary",
                        &json!({ "storefront_id": s.storefront_id }),
                    )
                    .await
                    .unwrap_or_else(|_| json!({ "brand_name": s.storefront_name }));
                    let mut recipient =
                        vec![address["recipient"].as_str().unwrap_or_default().to_owned()];
                    recipient.extend(
                        address["lines"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_owned),
                    );
                    reply(&json!({
                        "storefront_id": s.storefront_id, "number": s.number, "service": s.shipping.service,
                        "sender": [summary["brand_name"].as_str().unwrap_or(&s.storefront_name)],
                        "recipient": recipient, "postal_code": address["postal_code"],
                    }))
                }
                "sale_parties" => {
                    let (s, _) = self.sale(&payload::<SaleRef>(body)?.sale_id).await?;
                    reply(
                        &json!({ "account_id": s.account_id, "storefront_id": s.storefront_id, "order_id": s.order_id }),
                    )
                }
                "order_parties" => {
                    let order = self.order(&payload::<OrderRef>(body)?.order_id).await?;
                    reply(&json!({ "account_id": order.account_id, "sale_ids": order.sale_ids }))
                }
                // Atendimento (história 09).
                "support_orders" => self.support_orders(&request(body)?).await,
                "cancel_sale" => self.cancel_sale(&request(body)?).await,
                "open_return" => self.open_return(&request(body)?).await,
                "close_return" => self.close_return(&request(body)?).await,
                "refund_sale" => self.refund_sale(&request(body)?).await,
                "create_replacement" => self.create_replacement(&request(body)?).await,
                // Exclusão de conta (história 40): ver o módulo privacy.
                "closure_blockers" => reply(&self.closure_blockers(payload(body)?).await?),
                _ => Err(unknown_op("orders", op)),
            }
        })
    }
}

/// Consumidor que passa os pedidos de visitante à conta que provou o contato
/// usado neles (`identity.account.guest_orders_claimed.v1`, #35).
#[derive(Debug, Clone)]
pub struct GuestOrderClaim(pub Orders);

#[derive(Debug, Deserialize)]
struct Claimed {
    account_id: String,
    order_ids: Vec<String>,
}

impl Orders {
    /// Passa um pedido sem dono à conta: o pedido, **cada venda** dele (as
    /// avaliações e o suporte conferem a conta na venda) e o histórico, com a
    /// data da compra. Pedido de outra conta nunca muda de dono; repetir não
    /// faz nada. Devolve se ligou agora.
    pub async fn claim_order(&self, order_id: &str, account: &str) -> Result<bool, ConsumeError> {
        let pk = keys::order(order_id);
        let Some((mut order, version)) = self.store.load::<OrderRecord>(&pk, keys::META).await?
        else {
            // O cofre só indexa pedido que existe: não há o que esperar.
            tracing::warn!(order = %order_id, "pedido de visitante inexistente, ignorado");
            return Ok(false);
        };
        if let Some(owner) = &order.account_id {
            if owner != account {
                tracing::warn!(target: "audit", order = %order_id, "pedido já é de outra conta");
            }
            return Ok(false);
        }
        order.account_id = Some(account.to_owned());
        let mut ops = vec![
            WriteOp::replace(Item::new(pk, keys::META, &order)?, version),
            WriteOp::put(Item::new(
                keys::account(account),
                format!("ORD#{}#{}", order.created_at, order.id),
                &json!({}),
            )?),
        ];
        for sale_id in &order.sale_ids {
            let (mut sale, version) = self.sale(sale_id).await?;
            sale.account_id = Some(account.to_owned());
            ops.push(WriteOp::replace(
                Item::new(keys::sale(sale_id), keys::META, &sale)?,
                version,
            ));
        }
        match self.store.write(ops).await {
            Ok(()) => Ok(true),
            // Uma venda mudou no meio do caminho: o barramento entrega de novo.
            Err(StoreError::Conflict) => {
                Err(ConsumeError::Retry("conflito ao ligar o pedido".into()))
            }
            Err(e) => Err(e.into()),
        }
    }
}

impl Consumer for GuestOrderClaim {
    fn name(&self) -> &'static str {
        "orders-guest-claim"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &["identity.account.guest_orders_claimed.v1"]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            let claimed: Claimed = data(event)?;
            for order in &claimed.order_ids {
                self.0.claim_order(order, &claimed.account_id).await?;
            }
            Ok(())
        })
    }
}

/// Consumidor que avança as vendas: etiqueta comprada, entrega, repasse.
#[derive(Debug, Clone)]
pub struct SaleProgress(pub Orders);

impl Consumer for SaleProgress {
    fn name(&self) -> &'static str {
        "orders-progress"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &[
            "shipping.label.purchased.v1",
            "shipping.tracking.updated.v1",
            "finance.payout.sent.v1",
        ]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            let o = &self.0;
            match event.event_type.as_str() {
                "shipping.label.purchased.v1" => {
                    let e: SaleRef = data(event)?;
                    for _ in 0..5 {
                        let (mut sale, version) = o.sale(&e.sale_id).await?;
                        sale.shipping.label_available = true;
                        match o
                            .store
                            .write(vec![WriteOp::replace(
                                Item::new(keys::sale(&sale.id), keys::META, &sale)?,
                                version,
                            )])
                            .await
                        {
                            Err(StoreError::Conflict) => {}
                            other => return other.map_err(ConsumeError::from),
                        }
                    }
                    Err(ConsumeError::Retry("conflito ao liberar a etiqueta".into()))
                }
                "shipping.tracking.updated.v1" => {
                    #[derive(Deserialize)]
                    struct Tracking {
                        sale_id: String,
                        status: String,
                    }
                    let e: Tracking = data(event)?;
                    if e.status == "delivered" {
                        let at = o.clock.rfc3339();
                        let result = o
                            .transition(
                                &e.sale_id,
                                &[st::SHIPPED],
                                st::DELIVERED,
                                |s| {
                                    s.shipping.delivered_at = Some(at.clone());
                                    Ok(())
                                },
                                Some("orders.sale.delivered.v1"),
                            )
                            .await;
                        if let Err(p) = result
                            && p.code != "invalid-state"
                        {
                            return Err(p.into());
                        }
                    }
                    Ok(())
                }
                _ => {
                    #[derive(Deserialize)]
                    struct Payout {
                        sale_ids: Vec<String>,
                    }
                    for id in data::<Payout>(event)?.sale_ids {
                        let _ = o
                            .transition(&id, &[st::DELIVERED], st::INVOICED, |_| Ok(()), None)
                            .await;
                    }
                    Ok(())
                }
            }
        })
    }
}

/// Usado pelo seed para gravar uma venda já num estado avançado.
pub(crate) fn index_ops(sale: &SaleRecord) -> Result<Vec<WriteOp>, Problem> {
    let mut ops = vec![
        WriteOp::put(Item::new(keys::sale(&sale.id), keys::META, sale)?),
        WriteOp::put(Item::new(
            keys::storefront(&sale.storefront_id),
            format!("SAL#{}", sale.id),
            &SaleIndex::from(sale),
        )?),
    ];
    if matches!(
        sale.status.as_str(),
        st::IN_PRODUCTION | st::AWAITING_SHIPMENT | st::SHIPPED | st::RETURN_OPENED
    ) {
        for item in &sale.items {
            ops.push(WriteOp::put(Item::new(
                keys::listing(&item.listing_id),
                format!("SAL#{}", sale.id),
                &json!({}),
            )?));
        }
    }
    let _ = sale_event;
    Ok(ops)
}

#[cfg(test)]
#[path = "purchase_signals_tests.rs"]
mod purchase_signals_tests;

#[cfg(test)]
#[path = "deadline_tests.rs"]
mod deadline_tests;

#[cfg(test)]
#[path = "customization_order_tests.rs"]
mod customization_order_tests;
