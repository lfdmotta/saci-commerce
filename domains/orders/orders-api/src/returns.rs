//! O que o atendimento faz numa venda (história 09, etapa D; contrato
//! `saci-contracts/internal/orders.yaml`). Só o `support` chama.
//!
//! | Operação | O que faz |
//! | --- | --- |
//! | `cancel_sale` | Cancela o pedido ou a parte de uma vitrine (tabela da S-19) |
//! | `open_return` | Abre a devolução: só retém o repasse ou já pede a remessa |
//! | `close_return` | Encerra a devolução |
//! | `refund_sale` | Estorna sem remessa e encerra a devolução |
//! | `create_replacement` | Venda de reposição, com preço zero ([`crate::replacement`]) |
//!
//! # Como nada acontece duas vezes
//!
//! A decisão é **uma gravação condicional na venda** (o mesmo `META` que o envio
//! grava: um dos dois vence). O que vem depois (etiqueta, estoque, estorno) é
//! idempotente pelo `resolution_id` e retomado na repetição, pelo registro
//! `RES#<resolução>` ou pela devolução guardada na venda.

use saci_commerce_kit::clock::rfc3339_epoch;
use saci_commerce_kit::events::{self, ConsumeError, Consumer, Event, data};
use saci_commerce_kit::internal;
use saci_commerce_kit::problem::{invalid, not_found, problem, unavailable};
use saci_commerce_kit::refund;
use saci_commerce_kit::store::{Item, StoreError, StoreExt, WriteOp};
use saci_commerce_kit::types::Money;
use saci_commerce_kit::{BoxFut, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{Orders, sale_event};
use crate::model::{
    OrderRecord, ReturnItem, ReturnRecord, ReturnShipment, SaleIndex, SaleRecord, keys,
    return_status as rs, sale_status as st,
};

/// Devoluções esperando a postagem.
const RETURN_DUE: &str = "RETDUE";
/// Guarda do registro da resolução, em segundos (a mesma do atendimento, 5 anos).
const RESOLUTION_TTL: u64 = 1_827 * 86_400;
/// Tentativas de uma gravação disputada.
pub(crate) const ATTEMPTS: usize = 20;

/// Pedido de `cancel_sale`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelSale {
    /// Resolução (`res_`).
    pub resolution_id: String,
    /// Pedido.
    pub order_id: String,
    /// Só a parte de uma vitrine.
    #[serde(default)]
    pub sale_id: Option<String>,
}

/// Pedido de `open_return`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenReturn {
    /// Resolução.
    pub resolution_id: String,
    /// Atendimento.
    pub case_id: String,
    /// Venda.
    pub sale_id: String,
    /// `withdrawal`, `complaint` ou `billing`.
    pub kind: String,
    /// Motivo de lista.
    #[serde(default)]
    pub reason: Option<String>,
    /// Peças.
    pub items: Vec<ReturnItem>,
    /// Fotos.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Remessa de volta. Ausente: só retém o repasse.
    #[serde(default)]
    pub shipment: Option<ReturnShipment>,
}

/// Pedido de `close_return`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseReturn {
    /// Resolução.
    pub resolution_id: String,
    /// Venda.
    pub sale_id: String,
    /// `refunded`, `partially_refunded`, `replaced` ou `dismissed`.
    pub outcome: String,
}

/// Pedido de `refund_sale`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefundSale {
    /// Resolução.
    pub resolution_id: String,
    /// Venda.
    pub sale_id: String,
    /// Valor.
    pub amount: Money,
}

/// Um estorno da resolução.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RefundPart {
    sale_id: String,
    refund_id: String,
    amount: i64,
    /// Resposta do `payments`. Ausente: ainda não pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

/// A resolução guardada: o que foi decidido e o que falta fazer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Resolution {
    /// `cancel_sale` ou `refund_sale`.
    op: String,
    order_id: String,
    sale_ids: Vec<String>,
    refunds: Vec<RefundPart>,
    /// Vendas pagas cuja etiqueta de ida deixa de valer.
    #[serde(default)]
    void_labels: Vec<String>,
    /// Peças que voltam ao estoque.
    #[serde(default)]
    restock: Vec<ReturnItem>,
    /// Etiquetas, estoque e estornos feitos.
    #[serde(default)]
    done: bool,
}

/// O que uma mudança na venda grava junto.
pub(crate) enum Change {
    /// Nada a gravar (repetição).
    Keep,
    /// Grava a venda, o índice e mais estas operações.
    Save(Vec<WriteOp>),
}

/// `ret_01J…` a partir de `res_01J…`: a repetição chega ao mesmo id.
pub(crate) fn derived(prefix: &str, resolution: &str) -> Result<String, Problem> {
    match resolution.split_once('_') {
        Some(("res", rest))
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            Ok(format!("{prefix}_{rest}"))
        }
        _ => Err(invalid("resolution_id", "Resolução inválida.")),
    }
}

/// A resolução já serviu a outra operação.
pub(crate) fn reused() -> Problem {
    invalid("resolution_id", "Resolução já usada em outra operação.")
}

fn resolution_pk(id: &str) -> String {
    format!("RES#{id}")
}

/// Recusa do cancelamento, com a situação real.
fn not_cancellable(status: &str) -> Problem {
    problem("sale-not-cancellable").with_extension("sale_status", json!(status))
}

fn set_status(sale: &mut SaleRecord, to: &str, at: &str) {
    if sale.status != to {
        to.clone_into(&mut sale.status);
        sale.history.push(json!({ "status": to, "at": at }));
    }
}

/// Valor das peças escolhidas, com a parte do frete.
pub(crate) fn chosen(sale: &SaleRecord, items: &[ReturnItem]) -> Option<refund::Returned> {
    let lines: Vec<refund::Line<'_>> = sale
        .items
        .iter()
        .map(|i| refund::Line {
            listing_id: &i.listing_id,
            unit_price: i.unit_price.amount,
            quantity: i.quantity,
        })
        .collect();
    let wanted: Vec<(&str, u32)> = items
        .iter()
        .map(|i| (i.listing_id.as_str(), i.quantity))
        .collect();
    refund::amount(&lines, sale.shipping.price.amount, &wanted)
}

/// A devolução que a vitrine vê (`SaleReturn` do contrato).
fn public_return(r: &ReturnRecord) -> Value {
    let mut v = json!({ "status": r.status, "kind": r.kind, "opened_at": r.opened_at });
    if let Some(reason) = &r.reason {
        v["reason"] = json!(reason);
    }
    if let Some(s) = &r.shipment {
        v["amount"] = json!(s.amount);
    }
    if !r.evidence.is_empty() {
        v["evidence"] = json!(r.evidence);
    }
    if let Some(o) = &r.outcome {
        v["outcome"] = json!(o);
    }
    v
}

fn closed_event(sale: &SaleRecord, r: &ReturnRecord) -> Result<Event, Problem> {
    events::event(
        "orders",
        "orders.return.closed.v1",
        &sale.id,
        &json!({
            "return_id": r.id, "sale_id": sale.id, "order_id": sale.order_id,
            "storefront_id": sale.storefront_id, "case_id": r.case_id, "outcome": r.outcome,
        }),
    )
}

fn due_op(post_by: &str, sale_id: &str) -> WriteOp {
    WriteOp::delete(RETURN_DUE, format!("{post_by}#{sale_id}"))
}

/// Encerra a devolução aberta dentro da venda. A venda volta ao que era, ou
/// fica devolvida quando tudo foi estornado (menos na cobrança indevida, em que
/// a peça continua com quem comprou).
pub(crate) fn finish(
    sale: &mut SaleRecord,
    outcome: &str,
    at: &str,
) -> Result<Vec<WriteOp>, Problem> {
    let Some(r) = sale.returns.last_mut().filter(|r| r.is_open()) else {
        return Ok(Vec::new());
    };
    r.status = rs::CLOSED.into();
    r.outcome = Some(outcome.to_owned());
    r.closed_at = Some(at.to_owned());
    let closed = r.clone();
    let returned = outcome == "refunded" && closed.kind != "billing";
    match sale.status.as_str() {
        // `shipped` aqui é a venda que não chegou e foi toda estornada.
        st::RETURN_OPENED | st::SHIPPED if returned => set_status(sale, st::RETURNED, at),
        st::RETURN_OPENED => set_status(sale, &closed.previous_status, at),
        _ => {}
    }
    let mut ops = vec![WriteOp::Publish(closed_event(sale, &closed)?)];
    if let Some(post_by) = &closed.post_by {
        ops.push(due_op(post_by, &sale.id));
    }
    Ok(ops)
}

/// As gravações de uma venda mudada: o documento, o índice do painel e, quando
/// a venda termina, a trava de retirada do anúncio.
fn sale_ops(sale: &mut SaleRecord, version: u64, at: &str) -> Result<Vec<WriteOp>, Problem> {
    at.clone_into(&mut sale.updated_at);
    if let Some(r) = sale.returns.last() {
        sale.return_info = Some(public_return(r));
    }
    let sk = format!("SAL#{}", sale.id);
    let mut ops = vec![
        WriteOp::replace(
            Item::new(keys::sale(&sale.id), keys::META, &*sale)?,
            version,
        ),
        WriteOp::put(Item::new(
            keys::storefront(&sale.storefront_id),
            sk.clone(),
            &SaleIndex::from(&*sale),
        )?),
    ];
    if matches!(sale.status.as_str(), st::CANCELLED | st::RETURNED) {
        let mut listings: Vec<&str> = sale.items.iter().map(|i| i.listing_id.as_str()).collect();
        listings.sort_unstable();
        listings.dedup();
        ops.extend(
            listings
                .into_iter()
                .map(|l| WriteOp::delete(keys::listing(l), sk.clone())),
        );
    }
    Ok(ops)
}

impl Orders {
    /// Muda uma venda por gravação condicional, repetindo quando outra escrita
    /// vence.
    pub(crate) async fn change_sale(
        &self,
        id: &str,
        change: impl Fn(&mut SaleRecord, &str) -> Result<Change, Problem> + Send + Sync,
    ) -> Result<SaleRecord, Problem> {
        for _ in 0..ATTEMPTS {
            let (mut sale, version) = self.sale(id).await?;
            let at = self.clock.rfc3339();
            let Change::Save(extra) = change(&mut sale, &at)? else {
                return Ok(sale);
            };
            let mut ops = sale_ops(&mut sale, version, &at)?;
            ops.extend(extra);
            match self.store.write(ops).await {
                Ok(()) => return Ok(sale),
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    async fn resolution(&self, id: &str) -> Result<Option<(Resolution, u64)>, Problem> {
        Ok(self.store.load(&resolution_pk(id), keys::META).await?)
    }

    fn resolution_item(&self, id: &str, r: &Resolution) -> Result<Item, Problem> {
        Ok(Item::new(resolution_pk(id), keys::META, r)?
            .expiring(self.clock.epoch() + RESOLUTION_TTL))
    }

    /// As entradas vencidas de um índice de prazos (`<instante>#<venda>`).
    pub(crate) async fn due(&self, partition: &str) -> Result<Vec<(String, String)>, Problem> {
        let now = self.clock.rfc3339();
        Ok(self
            .store
            .query_all(partition.to_owned(), String::new())
            .await?
            .into_iter()
            .filter_map(|i| {
                let (at, sale) = i.sk.split_once('#')?;
                (at <= now.as_str()).then(|| (i.sk.clone(), sale.to_owned()))
            })
            .collect())
    }

    // --- cancelamento -----------------------------------------------------------------------

    /// Cancela o pedido inteiro ou a parte de uma vitrine.
    ///
    /// # Errors
    /// `sale-not-cancellable` com a situação real em `sale_status`;
    /// `service-unavailable` quando o estorno ou a etiqueta não respondem (a
    /// venda já está cancelada, e repetir termina o que falta).
    pub async fn cancel_sale(&self, r: &CancelSale) -> Result<Value, Problem> {
        derived("rfd", &r.resolution_id)?;
        for _ in 0..ATTEMPTS {
            if let Some((found, version)) = self.resolution(&r.resolution_id).await? {
                let same = found.op == "cancel_sale"
                    && found.order_id == r.order_id
                    && r.sale_id
                        .as_ref()
                        .is_none_or(|s| found.sale_ids == [s.clone()]);
                if !same {
                    return Err(reused());
                }
                return self.settle(&r.resolution_id, found, version).await;
            }
            let (order, order_version) = self
                .store
                .load::<OrderRecord>(&keys::order(&r.order_id), keys::META)
                .await?
                .ok_or_else(not_found)?;
            let sales = self.sales_to_cancel(r, &order).await?;
            if let Some(resolution) = self.write_cancel(r, order, order_version, sales).await? {
                return self.settle(&r.resolution_id, resolution, 1).await;
            }
            // Outra escrita venceu (envio, produção, pagamento): lê de novo.
        }
        Err(problem("service-unavailable"))
    }

    /// As vendas do cancelamento, já conferidas pela tabela da S-19.
    async fn sales_to_cancel(
        &self,
        r: &CancelSale,
        order: &OrderRecord,
    ) -> Result<Vec<(SaleRecord, u64)>, Problem> {
        let unpaid = order.status == "awaiting-payment";
        if order.status == "cancelled" {
            return Err(not_cancellable(st::CANCELLED));
        }
        if let Some(id) = &r.sale_id {
            if !order.sale_ids.contains(id) {
                return Err(not_found());
            }
            // Um só pagamento cobre o pedido: sem pagar, cancela-se tudo.
            if unpaid && order.sale_ids.len() > 1 {
                return Err(not_cancellable(st::PENDING_PAYMENT));
            }
        }
        let mut sales = Vec::new();
        for id in &order.sale_ids {
            if r.sale_id.as_ref().is_some_and(|s| s != id) {
                continue;
            }
            let (sale, version) = self.sale(id).await?;
            // Já cancelada ou devolvida: fica fora do cancelamento do resto.
            if r.sale_id.is_none() && matches!(sale.status.as_str(), st::CANCELLED | st::RETURNED) {
                continue;
            }
            sales.push((sale, version));
        }
        if sales.is_empty() {
            return Err(not_cancellable(st::CANCELLED));
        }
        if let Some((sale, _)) = sales.iter().find(|(s, _)| !s.cancellable()) {
            return Err(not_cancellable(&sale.status));
        }
        if !unpaid && sales.iter().any(|(s, _)| s.status == st::PENDING_PAYMENT) {
            // Pagamento entrando agora: em instantes a venda está em produção.
            return Err(problem("service-unavailable"));
        }
        Ok(sales)
    }

    /// Grava o cancelamento inteiro numa transação. `None` se outra escrita
    /// venceu.
    async fn write_cancel(
        &self,
        r: &CancelSale,
        mut order: OrderRecord,
        order_version: u64,
        mut sales: Vec<(SaleRecord, u64)>,
    ) -> Result<Option<Resolution>, Problem> {
        let unpaid = order.status == "awaiting-payment";
        let refund_id = derived("rfd", &r.resolution_id)?;
        let at = self.clock.rfc3339();
        let mut ops = Vec::new();
        let mut resolution = Resolution {
            op: "cancel_sale".into(),
            order_id: order.id.clone(),
            sale_ids: sales.iter().map(|(s, _)| s.id.clone()).collect(),
            refunds: Vec::new(),
            void_labels: Vec::new(),
            restock: Vec::new(),
            done: false,
        };
        for (n, (sale, version)) in sales.iter_mut().enumerate() {
            if !unpaid {
                resolution.void_labels.push(sale.id.clone());
                let due = sale.paid() - sale.refunded;
                if due > 0 {
                    resolution.refunds.push(RefundPart {
                        sale_id: sale.id.clone(),
                        refund_id: format!("{refund_id}V{n}"),
                        amount: due,
                        status: None,
                    });
                    sale.refunded += due;
                }
                // Peça personalizada não volta ao estoque.
                for item in sale.items.iter().filter(|i| i.customization.is_none()) {
                    let known = resolution
                        .restock
                        .iter_mut()
                        .find(|x| x.listing_id == item.listing_id);
                    match known {
                        Some(x) => x.quantity += item.quantity,
                        None => resolution.restock.push(ReturnItem {
                            listing_id: item.listing_id.clone(),
                            quantity: item.quantity,
                        }),
                    }
                }
            }
            ops.extend(finish(sale, "refunded", &at)?);
            set_status(sale, st::CANCELLED, &at);
            ops.extend(sale_ops(sale, *version, &at)?);
            ops.push(WriteOp::Publish(sale_event(
                "orders.sale.cancelled.v1",
                sale,
            )?));
        }
        if unpaid {
            // Antes de marcar: se a gravação falhar, a repetição solta de novo.
            self.release_customizations(&order).await?;
            order.status = "cancelled".into();
            order.updated_at.clone_from(&at);
            ops.push(WriteOp::replace(
                Item::new(keys::order(&order.id), keys::META, &order)?,
                order_version,
            ));
        }
        ops.push(WriteOp::create(
            self.resolution_item(&r.resolution_id, &resolution)?,
        ));
        match self.store.write(ops).await {
            Ok(()) => Ok(Some(resolution)),
            Err(StoreError::Conflict) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Termina uma resolução: etiquetas, estoque e estornos. Cada passo é
    /// idempotente, então a repetição refaz do começo sem efeito dobrado.
    async fn settle(
        &self,
        id: &str,
        mut resolution: Resolution,
        version: u64,
    ) -> Result<Value, Problem> {
        if !resolution.done {
            for sale_id in &resolution.void_labels {
                let voided: Result<Value, Problem> = internal::call(
                    self.internal.as_ref(),
                    "shipping",
                    "void_label",
                    &json!({ "sale_id": sale_id, "resolution_id": id }),
                )
                .await;
                match voided {
                    Ok(_) => {}
                    // Entregue à transportadora sem a vitrine marcar: a venda já
                    // está cancelada, e a equipe acompanha a volta.
                    Err(p) if p.code == "invalid-state" => {
                        tracing::warn!(%sale_id, "venda cancelada com etiqueta já postada");
                    }
                    Err(p) => return Err(p),
                }
            }
            for item in &resolution.restock {
                let done: Result<Value, Problem> = internal::call(
                    self.internal.as_ref(),
                    "catalog",
                    "restock",
                    &json!({ "listing_id": item.listing_id, "quantity": item.quantity, "resolution_id": id }),
                )
                .await;
                match done {
                    Ok(_) => {}
                    Err(p) if p.code == "not-found" => {
                        tracing::info!(listing = %item.listing_id, "anúncio já não existe, estoque não volta");
                    }
                    Err(p) => return Err(p),
                }
            }
            let reason = if resolution.op == "cancel_sale" {
                "Cancelamento da venda"
            } else {
                "Reembolso combinado no atendimento"
            };
            for part in &mut resolution.refunds {
                part.status = Some(self.ask_refund(&resolution.order_id, part, reason).await?);
            }
            resolution.done = true;
            let item = self.resolution_item(id, &resolution)?;
            match self
                .store
                .write(vec![WriteOp::replace(item, version)])
                .await
            {
                // Conflito: outra repetição já terminou.
                Ok(()) | Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let status = if resolution.refunds.is_empty() {
            "none"
        } else if resolution
            .refunds
            .iter()
            .all(|p| p.status.as_deref() == Some("completed"))
        {
            "completed"
        } else {
            "pending"
        };
        let amount = resolution.refunds.iter().map(|p| p.amount).sum();
        let mut out = json!({
            "resolution_id": id,
            "refund": { "status": status, "amount": Money::brl(amount) },
        });
        if resolution.op == "cancel_sale" {
            out["sale_ids"] = json!(resolution.sale_ids);
        } else {
            out["sale_id"] = json!(resolution.sale_ids.first());
        }
        Ok(out)
    }

    /// Pede um estorno ao `payments`. Devolve `pending` ou `completed`.
    async fn ask_refund(
        &self,
        order_id: &str,
        part: &RefundPart,
        reason: &str,
    ) -> Result<String, Problem> {
        let out: Value = internal::call(
            self.internal.as_ref(),
            "payments",
            "refund",
            &json!({
                "order_id": order_id, "refund_id": part.refund_id, "amount": Money::brl(part.amount),
                "reason": reason, "sale_id": part.sale_id, "source": "support",
            }),
        )
        .await
        .map_err(|p| {
            tracing::warn!(refund = %part.refund_id, code = %p.code, "estorno não aceito");
            problem("service-unavailable")
        })?;
        match out["status"].as_str() {
            Some("completed") => Ok("completed".into()),
            Some("processing" | "pending") => Ok("pending".into()),
            _ => {
                tracing::warn!(refund = %part.refund_id, "estorno recusado pelo meio de pagamento");
                Err(problem("service-unavailable"))
            }
        }
    }

    // --- devolução --------------------------------------------------------------------------

    /// Abre a devolução, ou transforma a retenção do mesmo atendimento em
    /// remessa.
    ///
    /// # Errors
    /// `invalid-state` se a venda não foi paga, já terminou ou tem devolução de
    /// outro atendimento; `validation-failed` com peça ou valor que não conferem.
    pub async fn open_return(&self, r: &OpenReturn) -> Result<Value, Problem> {
        check_open(r)?;
        let return_id = derived("ret", &r.resolution_id)?;
        let now = self.clock.epoch();
        let sale = self
            .change_sale(&r.sale_id, |sale, at| {
                if sale
                    .returns
                    .iter()
                    .any(|x| x.resolutions.contains(&r.resolution_id))
                {
                    return Ok(Change::Keep);
                }
                open_in(sale, r, &return_id, at, now)
            })
            .await?;
        let current = sale
            .returns
            .iter()
            .find(|x| x.resolutions.contains(&r.resolution_id))
            .ok_or_else(|| problem("service-unavailable"))?;
        self.return_state(&sale, current).await
    }

    /// `ReturnState` do contrato. Enquanto a postagem é esperada, leva a
    /// etiqueta (emitida agora, se a tentativa anterior parou antes dela).
    pub(crate) async fn return_state(
        &self,
        sale: &SaleRecord,
        r: &ReturnRecord,
    ) -> Result<Value, Problem> {
        let mut out = json!({ "return_id": r.id, "sale_id": sale.id, "status": r.status });
        if let Some(post_by) = &r.post_by {
            out["post_by"] = json!(post_by);
        }
        if let Some(code) = &r.tracking_code {
            out["tracking_code"] = json!(code);
        }
        let Some(shipment) = r
            .shipment
            .as_ref()
            .filter(|_| r.status == rs::AWAITING_POST)
        else {
            return Ok(out);
        };
        let label: Value = internal::call(
            self.internal.as_ref(),
            "shipping",
            "create_return_label",
            &json!({
                "return_id": r.id, "sale_id": sale.id, "storefront_id": sale.storefront_id,
                "sale_number": sale.number, "recipient_name": sale.storefront_name,
                "paid_by": shipment.paid_by,
                // Vale também no segundo prazo.
                "valid_days": (shipment.post_within_days * 2).min(60),
            }),
        )
        .await?;
        let code = label["tracking_code"]
            .as_str()
            .ok_or_else(|| unavailable(&"etiqueta sem rastreio"))?
            .to_owned();
        if r.tracking_code.is_none() {
            self.change_sale(&sale.id, |s, _| {
                match s.returns.iter_mut().find(|x| x.id == r.id) {
                    Some(x) if x.tracking_code.is_none() => {
                        x.tracking_code = Some(code.clone());
                        Ok(Change::Save(Vec::new()))
                    }
                    _ => Ok(Change::Keep),
                }
            })
            .await?;
        }
        out["tracking_code"] = json!(code);
        out["label_url"] = label["url"].clone();
        Ok(out)
    }

    /// Encerra a devolução. Encerrada, devolve o mesmo estado sem novo evento.
    ///
    /// # Errors
    /// `not-found` se a venda nunca teve devolução; `invalid-state` ao dispensar
    /// uma devolução cuja peça já foi postada.
    pub async fn close_return(&self, r: &CloseReturn) -> Result<Value, Problem> {
        derived("ret", &r.resolution_id)?;
        if !["refunded", "partially_refunded", "replaced", "dismissed"]
            .contains(&r.outcome.as_str())
        {
            return Err(invalid("outcome", "Desfecho desconhecido."));
        }
        let sale = self
            .change_sale(&r.sale_id, |sale, at| {
                let current = sale.returns.last_mut().ok_or_else(not_found)?;
                if !current.is_open() {
                    return Ok(Change::Keep);
                }
                // Dispensar com a peça a caminho deixaria a pessoa sem peça e sem dinheiro.
                if r.outcome == "dismissed"
                    && matches!(current.status.as_str(), rs::POSTED | rs::RECEIVED)
                {
                    return Err(problem("invalid-state"));
                }
                current.resolutions.push(r.resolution_id.clone());
                Ok(Change::Save(finish(sale, &r.outcome, at)?))
            })
            .await?;
        let last = sale.returns.last().ok_or_else(not_found)?;
        Ok(json!({ "return_id": last.id, "sale_id": sale.id, "status": last.status }))
    }

    /// A remessa de volta andou (`shipping.return.updated.v1`): estorna no
    /// momento combinado e, com a peça de volta, encerra.
    ///
    /// # Errors
    /// `service-unavailable` quando o `payments` não responde: o evento volta, e
    /// o estorno continua de onde parou.
    pub async fn progress_return(
        &self,
        sale_id: &str,
        return_id: &str,
        status: &str,
    ) -> Result<(), Problem> {
        let received = status == "received";
        let sale = self
            .change_sale(sale_id, |sale, _| {
                Ok(move_return(sale, return_id, received))
            })
            .await?;
        let Some(r) = sale.returns.iter().find(|r| r.id == return_id) else {
            tracing::warn!(%return_id, "remessa de devolução desconhecida");
            return Ok(());
        };
        if r.is_open()
            && r.refund_status.as_deref() == Some("requested")
            && let Some(shipment) = &r.shipment
        {
            let part = RefundPart {
                sale_id: sale.id.clone(),
                refund_id: r.id.replacen("ret_", "rfd_", 1),
                amount: shipment.amount.amount,
                status: None,
            };
            let done = self
                .ask_refund(&sale.order_id, &part, "Devolução da venda")
                .await?;
            self.change_sale(sale_id, |sale, _| {
                match sale.returns.iter_mut().find(|r| r.id == return_id) {
                    Some(r) if r.refund_status.as_deref() == Some("requested") => {
                        r.refund_status = Some(done.clone());
                        Ok(Change::Save(Vec::new()))
                    }
                    _ => Ok(Change::Keep),
                }
            })
            .await?;
        }
        self.change_sale(sale_id, |sale, at| {
            let outcome = match sale.open_return() {
                Some(r) if r.id == return_id && r.status == rs::RECEIVED && r.whole => "refunded",
                Some(r) if r.id == return_id && r.status == rs::RECEIVED => "partially_refunded",
                _ => return Ok(Change::Keep),
            };
            Ok(Change::Save(finish(sale, outcome, at)?))
        })
        .await?;
        Ok(())
    }

    /// Põe o prazo de postagem da devolução em curso em "agora" e roda a
    /// varredura, como se o tempo tivesse passado. Simulação do servidor de
    /// desenvolvimento; nenhuma rota pública chega aqui.
    ///
    /// # Errors
    /// `invalid-state` sem devolução esperando a postagem.
    pub async fn expire_return_post(&self, sale_id: &str) -> Result<(), Problem> {
        let now = self.clock.rfc3339();
        self.change_sale(sale_id, |sale, _| {
            let id = sale.id.clone();
            let Some(r) = sale
                .returns
                .last_mut()
                .filter(|r| r.status == rs::AWAITING_POST)
            else {
                return Err(problem("invalid-state"));
            };
            let mut ops: Vec<WriteOp> = r.post_by.iter().map(|p| due_op(p, &id)).collect();
            r.post_by = Some(now.clone());
            ops.push(WriteOp::put(Item::new(
                RETURN_DUE,
                format!("{now}#{id}"),
                &json!({}),
            )?));
            Ok(Change::Save(ops))
        })
        .await?;
        self.sweep_returns().await?;
        Ok(())
    }

    /// Prazo de postagem vencido: na primeira vez corre um segundo prazo igual;
    /// na segunda, a devolução se encerra sem estorno. Devolve quantas mudaram.
    ///
    /// # Errors
    /// Falha do armazenamento.
    pub async fn sweep_returns(&self) -> Result<usize, Problem> {
        let mut changed = 0;
        let now = self.clock.epoch();
        for (sk, sale_id) in self.due(RETURN_DUE).await? {
            let post_by = sk.split('#').next().unwrap_or_default().to_owned();
            let result = self
                .change_sale(&sale_id, |sale, at| {
                    let Some(r) = sale.returns.last_mut().filter(|r| {
                        r.status == rs::AWAITING_POST && r.post_by.as_deref() == Some(&post_by)
                    }) else {
                        // Entrada velha: só sai do índice.
                        return Ok(Change::Keep);
                    };
                    if r.second_term {
                        return Ok(Change::Save(finish(sale, "dismissed", at)?));
                    }
                    let days = r.shipment.as_ref().map_or(0, |s| s.post_within_days);
                    let next = rfc3339_epoch(now + u64::from(days) * 86_400);
                    r.second_term = true;
                    r.post_by = Some(next.clone());
                    Ok(Change::Save(vec![WriteOp::put(Item::new(
                        RETURN_DUE,
                        format!("{next}#{}", sale.id),
                        &json!({}),
                    )?)]))
                })
                .await;
            match result {
                Ok(_) => changed += 1,
                Err(p) if p.code == "not-found" => {}
                Err(p) => return Err(p),
            }
            self.store
                .write(vec![WriteOp::delete(RETURN_DUE, sk)])
                .await?;
        }
        Ok(changed)
    }

    // --- estorno sem remessa ----------------------------------------------------------------

    /// Estorna uma venda sem remessa e encerra a devolução.
    ///
    /// # Errors
    /// `solution-not-allowed` acima do que foi pago e não estornado, ou com uma
    /// remessa de volta em curso.
    pub async fn refund_sale(&self, r: &RefundSale) -> Result<Value, Problem> {
        let refund_id = derived("rfd", &r.resolution_id)?;
        if r.amount.currency != "BRL" || r.amount.amount <= 0 {
            return Err(invalid("amount", "Informe um valor em reais."));
        }
        if self.resolution(&r.resolution_id).await?.is_none() {
            let written = self
                .change_sale(&r.sale_id, |sale, _| {
                    let ended = matches!(
                        sale.status.as_str(),
                        st::PENDING_PAYMENT | st::CANCELLED | st::RETURNED
                    );
                    let shipping = sale.open_return().is_some_and(|x| x.shipment.is_some());
                    if ended || shipping || r.amount.amount > sale.paid() - sale.refunded {
                        return Err(problem("solution-not-allowed"));
                    }
                    sale.refunded += r.amount.amount;
                    let resolution = Resolution {
                        op: "refund_sale".into(),
                        order_id: sale.order_id.clone(),
                        sale_ids: vec![sale.id.clone()],
                        refunds: vec![RefundPart {
                            sale_id: sale.id.clone(),
                            refund_id: refund_id.clone(),
                            amount: r.amount.amount,
                            status: None,
                        }],
                        void_labels: Vec::new(),
                        restock: Vec::new(),
                        done: false,
                    };
                    Ok(Change::Save(vec![WriteOp::create(
                        self.resolution_item(&r.resolution_id, &resolution)?,
                    )]))
                })
                .await;
            // Duas chamadas juntas: a que perdeu segue a resolução gravada.
            if let Err(p) = written
                && self.resolution(&r.resolution_id).await?.is_none()
            {
                return Err(p);
            }
        }
        let (found, version) = self
            .resolution(&r.resolution_id)
            .await?
            .ok_or_else(|| problem("service-unavailable"))?;
        if found.op != "refund_sale"
            || found.sale_ids != [r.sale_id.clone()]
            || found.refunds.iter().map(|p| p.amount).sum::<i64>() != r.amount.amount
        {
            return Err(reused());
        }
        let out = self.settle(&r.resolution_id, found, version).await?;
        self.change_sale(&r.sale_id, |sale, at| {
            let outcome = if sale.refunded >= sale.paid() {
                "refunded"
            } else {
                "partially_refunded"
            };
            if sale.open_return().is_none() {
                return Ok(Change::Keep);
            }
            Ok(Change::Save(finish(sale, outcome, at)?))
        })
        .await?;
        Ok(out)
    }
}

/// Abre (ou transforma em remessa) a devolução dentro da venda.
fn open_in(
    sale: &mut SaleRecord,
    r: &OpenReturn,
    return_id: &str,
    at: &str,
    now: u64,
) -> Result<Change, Problem> {
    if matches!(
        sale.status.as_str(),
        st::PENDING_PAYMENT | st::CANCELLED | st::RETURNED
    ) {
        return Err(problem("invalid-state"));
    }
    let amount =
        chosen(sale, &r.items).ok_or_else(|| invalid("items", "Confira as peças da venda."))?;
    let mut ops = Vec::new();
    match sale.open_return() {
        Some(open) if open.case_id != r.case_id || open.shipment.is_some() => {
            return Err(problem("invalid-state"));
        }
        Some(_) => {}
        None => {
            ops.push(WriteOp::Publish(sale_event(
                "orders.return.opened.v1",
                sale,
            )?));
            sale.returns.push(ReturnRecord {
                id: return_id.to_owned(),
                case_id: r.case_id.clone(),
                resolutions: Vec::new(),
                kind: r.kind.clone(),
                reason: r.reason.clone(),
                items: r.items.clone(),
                evidence: r.evidence.clone(),
                status: rs::DISPUTED.into(),
                previous_status: sale.status.clone(),
                shipment: None,
                whole: amount.all,
                tracking_code: None,
                post_by: None,
                second_term: false,
                refund_status: None,
                outcome: None,
                opened_at: at.to_owned(),
                closed_at: None,
            });
        }
    }
    let cap = sale.paid() - sale.refunded;
    let status = sale.status.clone();
    let sale_id = sale.id.clone();
    let current = sale
        .returns
        .last_mut()
        .ok_or_else(|| problem("invalid-state"))?;
    current.resolutions.push(r.resolution_id.clone());
    if let Some(shipment) = &r.shipment {
        if !matches!(
            status.as_str(),
            st::SHIPPED | st::DELIVERED | st::INVOICED | st::RETURN_OPENED
        ) {
            return Err(problem("invalid-state"));
        }
        if cap <= 0 || shipment.amount != Money::brl(amount.total().min(cap)) {
            return Err(invalid("shipment", "O valor não confere com as peças."));
        }
        let post_by = rfc3339_epoch(now + u64::from(shipment.post_within_days) * 86_400);
        current.kind.clone_from(&r.kind);
        current.items.clone_from(&r.items);
        current.whole = amount.all;
        current.status = rs::AWAITING_POST.into();
        current.shipment = Some(shipment.clone());
        ops.push(WriteOp::put(Item::new(
            RETURN_DUE,
            format!("{post_by}#{sale_id}"),
            &json!({}),
        )?));
        current.post_by = Some(post_by);
    }
    // Sem entrega nem remessa, a venda segue o caminho dela.
    if r.shipment.is_some() || matches!(status.as_str(), st::DELIVERED | st::INVOICED) {
        set_status(sale, st::RETURN_OPENED, at);
    }
    Ok(Change::Save(ops))
}

/// A peça foi postada ou recebida: muda a situação e reserva o estorno.
fn move_return(sale: &mut SaleRecord, return_id: &str, received: bool) -> Change {
    let Some(r) = sale
        .returns
        .iter_mut()
        .find(|r| r.id == return_id && r.is_open())
    else {
        return Change::Keep;
    };
    let Some(shipment) = r.shipment.clone() else {
        return Change::Keep;
    };
    let next = if received { rs::RECEIVED } else { rs::POSTED };
    let refund_now = r.refund_status.is_none() && (received || shipment.refund_trigger == "posted");
    // Um aviso atrasado de "postada" não desfaz o recebimento.
    let moves = r.status != next && r.status != rs::RECEIVED;
    if !moves && !refund_now {
        return Change::Keep;
    }
    if moves {
        next.clone_into(&mut r.status);
    }
    if refund_now {
        r.refund_status = Some("requested".into());
        sale.refunded += shipment.amount.amount;
    }
    Change::Save(r.post_by.iter().map(|p| due_op(p, &sale.id)).collect())
}

fn check_open(r: &OpenReturn) -> Result<(), Problem> {
    const REASONS: [&str; 7] = [
        "changed_mind",
        "not_as_described",
        "defective",
        "not_received",
        "missing_item",
        "wrong_charge",
        "other",
    ];
    if !["withdrawal", "complaint", "billing"].contains(&r.kind.as_str()) {
        return Err(invalid("kind", "Tipo de devolução desconhecido."));
    }
    if r.reason
        .as_ref()
        .is_some_and(|x| !REASONS.contains(&x.as_str()))
    {
        return Err(invalid("reason", "Motivo desconhecido."));
    }
    if r.evidence.len() > 5 {
        return Err(invalid("evidence", "Até 5 fotos."));
    }
    if let Some(s) = &r.shipment
        && (!["saci", "artisan"].contains(&s.paid_by.as_str())
            || !["posted", "received"].contains(&s.refund_trigger.as_str())
            || !(1..=60).contains(&s.post_within_days))
    {
        return Err(invalid("shipment", "Confira a remessa de volta."));
    }
    Ok(())
}

/// Consumidor da remessa de volta.
#[derive(Debug, Clone)]
pub struct ReturnProgress(pub Orders);

impl Consumer for ReturnProgress {
    fn name(&self) -> &'static str {
        "orders-returns"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &["shipping.return.updated.v1"]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Moved {
                return_id: String,
                sale_id: String,
                status: String,
            }
            let e: Moved = data(event)?;
            self.0
                .progress_return(&e.sale_id, &e.return_id, &e.status)
                .await
                .map_err(ConsumeError::from)
        })
    }
}

#[cfg(test)]
#[path = "returns_tests.rs"]
mod tests;
