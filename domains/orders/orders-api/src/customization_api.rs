//! Rotas do pedido de personalização (história 08).
//!
//! | Rota | Acesso |
//! | --- | --- |
//! | `GET /v1/orders/me/customizations` | `USER` |
//! | `GET /v1/orders/customizations/{id}` | `USER` ou `CLAIM` |
//! | `POST /v1/orders/customizations/{id}/claim` | `USER` + comprovante |
//! | `POST /v1/orders/customizations/{id}/acceptance` | `USER` ou `CLAIM` |
//! | `POST /v1/orders/customizations/{id}/cancel` | `USER` ou `CLAIM` |
//! | `GET /v1/orders/me/customization-requests` | `SELLER:pedidos` |
//! | `GET /v1/orders/me/customization-requests/{id}` | `SELLER:pedidos` |
//! | `GET /v1/orders/me/customization-requests/{id}/image` | `SELLER:pedidos` (só a prévia) |
//! | `POST /v1/orders/me/customization-requests/{id}/response` | `SELLER:pedidos` |
//! | `POST /v1/orders/me/customization-requests/{id}/withdraw` | `SELLER:pedidos` |
//! | `GET /v1/orders/me/sales/{sale}/customizations/{id}/image` | `SELLER:pedidos` (venda paga, até 90 dias da entrega) |
//!
//! A posse é pela conta dona ou pelo comprovante no cabeçalho
//! `X-Customization-Claim`, nunca no endereço. Comprovante errado responde
//! 404, sem dizer se o pedido existe. A vitrine nunca vê dado de quem pediu
//! (nem conta, nem primeiro nome, nem cidade).

use std::sync::Arc;

use saci_commerce_kit::Problem;
use saci_commerce_kit::auth::{self, Section};
use saci_commerce_kit::http::{HttpResult, Request, Response};
use saci_commerce_kit::idempotency::{self, StoreIdempotency};
use saci_commerce_kit::internal;
use saci_commerce_kit::problem::{invalid, not_found, problem};
use saci_commerce_kit::store::{Query, StoreError, StoreExt};
use saci_commerce_kit::types::Page;
use serde_json::{Value, json};

use crate::api::Orders;
use crate::customization::{
    ArtisanResponse, CustomizationRecord, IndexEntry, OPEN_PER_ACCOUNT, ProposalAcceptance, status,
};
use crate::model::keys;

/// Cabeçalho do comprovante.
pub const CLAIM_HEADER: &str = "x-customization-claim";

/// Depois da entrega, a vitrine abre a imagem por 90 dias (CDC, art. 26).
pub const SALE_IMAGE_DAYS: i64 = 90;

/// O registro de cada acesso à imagem fica o mesmo prazo da imagem guardada.
const ACCESS_LOG_SECS: u64 = 1827 * 86_400;

/// Pedidos por página.
const PAGE: usize = 10;

/// A peça do pedido (`ListingRef`).
fn listing_ref(r: &CustomizationRecord) -> Value {
    let mut v = json!({
        "id": r.listing_id, "title": r.listing_title, "storefront_name": r.storefront_name,
    });
    if let Some(cover) = &r.cover_url {
        v["cover_url"] = json!(cover);
    }
    v
}

/// `CustomizationBase`: o que quem pediu e a vitrine veem. Nunca a conta, o
/// envio da imagem nem o comprovante.
#[must_use]
pub fn base_view(r: &CustomizationRecord) -> Value {
    let mut v = json!({
        "id": r.id,
        "status": r.status,
        "listing": listing_ref(r),
        "quantity": r.quantity,
        "listing_price": r.listing_price,
        "proposed_price": r.proposed_price,
        "agreed_price": r.agreed_price,
        "estimated_days": r.estimated_days,
        "proposed_days": r.proposed_days,
        "agreed_days": r.agreed_days,
        "expires_at": r.expires_at,
        "options": r.specification.options.iter().map(|o| json!({
            "name": o.name, "value": o.value, "changed": o.changed,
        })).collect::<Vec<_>>(),
        "text": r.specification.text,
        "instructions": r.specification.instructions,
        "created_at": r.created_at,
    });
    for (field, value) in [
        ("closed_reason", &r.closed_reason),
        ("price_reason", &r.price_reason),
        ("days_reason", &r.days_reason),
        ("decline_reason", &r.decline_reason),
    ] {
        if let Some(value) = value {
            v[field] = json!(value);
        }
    }
    if let Some(image) = &r.image {
        v["image"] = json!(image);
    }
    v
}

/// `Customization`: a base mais a compra, para quem pediu.
#[must_use]
pub fn buyer_view(r: &CustomizationRecord) -> Value {
    let mut v = base_view(r);
    if let Some(order) = &r.order_id {
        v["order_id"] = json!(order);
    }
    v
}

impl Orders {
    /// As rotas de personalização; `None` quando a rota não é delas.
    pub(crate) async fn customization_route(&self, req: &Request) -> Option<HttpResult> {
        let result = match (req.method.as_str(), req.segments().as_slice()) {
            ("GET", ["v1", "orders", "me", "customizations"]) => self.my_customizations(req).await,
            ("GET", ["v1", "orders", "customizations", id]) => self
                .buyer_customization(req, id)
                .await
                .map(|r| Response::ok(&buyer_view(&r))),
            ("POST", ["v1", "orders", "customizations", id, "claim"]) => {
                self.claim_customization(req, id).await
            }
            ("POST", ["v1", "orders", "customizations", id, "acceptance"]) => {
                self.buyer_write(req, id, true).await
            }
            ("POST", ["v1", "orders", "customizations", id, "cancel"]) => {
                self.buyer_write(req, id, false).await
            }
            (
                "GET",
                [
                    "v1",
                    "orders",
                    "me",
                    "sales",
                    sale,
                    "customizations",
                    id,
                    "image",
                ],
            ) => self.sale_customization_image(req, sale, id).await,
            ("GET", ["v1", "orders", "me", "customization-requests"]) => {
                self.customization_requests(req).await
            }
            ("GET", ["v1", "orders", "me", "customization-requests", id]) => self
                .storefront_customization(req, id)
                .await
                .map(|(r, _)| Response::ok(&base_view(&r))),
            ("GET", ["v1", "orders", "me", "customization-requests", id, "image"]) => {
                self.customization_request_image(req, id).await
            }
            (
                "POST",
                [
                    "v1",
                    "orders",
                    "me",
                    "customization-requests",
                    id,
                    "response",
                ],
            ) => self.storefront_write(req, id, true).await,
            (
                "POST",
                [
                    "v1",
                    "orders",
                    "me",
                    "customization-requests",
                    id,
                    "withdraw",
                ],
            ) => self.storefront_write(req, id, false).await,
            _ => return None,
        };
        Some(result)
    }

    /// O pedido, se quem chama é dono: a conta dona ou o comprovante certo.
    /// Qualquer outro caso é 404.
    ///
    /// # Errors
    /// `not-found`.
    pub async fn buyer_customization(
        &self,
        req: &Request,
        id: &str,
    ) -> Result<CustomizationRecord, Problem> {
        Ok(self.buyer_customization_versioned(req, id).await?.0)
    }

    /// Como [`Orders::buyer_customization`], com a versão para gravar.
    ///
    /// # Errors
    /// `not-found`.
    pub async fn buyer_customization_versioned(
        &self,
        req: &Request,
        id: &str,
    ) -> Result<(CustomizationRecord, u64), Problem> {
        let (record, version) = self.customization(id).await?.ok_or_else(not_found)?;
        let by_account = auth::optional_user(req)
            .is_some_and(|account| record.account_id.as_deref() == Some(account));
        let by_claim = req
            .header(CLAIM_HEADER)
            .is_some_and(|token| Self::claim_matches(&record, token));
        if by_account || by_claim {
            Ok((record, version))
        } else {
            Err(not_found())
        }
    }

    /// O pedido, se é da vitrine de quem chama (seção `pedidos`); senão 404.
    ///
    /// # Errors
    /// `unauthorized`, `forbidden`, `not-found`.
    pub async fn storefront_customization(
        &self,
        req: &Request,
        id: &str,
    ) -> Result<(CustomizationRecord, u64), Problem> {
        let storefront = auth::section(req, Section::Pedidos)?.to_owned();
        let (record, version) = self.customization(id).await?.ok_or_else(not_found)?;
        if record.storefront_id != storefront {
            return Err(not_found());
        }
        Ok((record, version))
    }

    /// "Personalizações a responder" (`status=awaiting_artisan`, as que vencem
    /// antes primeiro) e as outras, as mais novas primeiro.
    async fn customization_requests(&self, req: &Request) -> HttpResult {
        let storefront = auth::section(req, Section::Pedidos)?.to_owned();
        let wanted = req.query("status");
        if let Some(s) = wanted
            && ![
                status::AWAITING_ARTISAN,
                status::CHANGE_PROPOSED,
                status::APPROVED,
                status::ORDERED,
                status::CLOSED,
            ]
            .contains(&s)
        {
            return Err(invalid("status", "Situação desconhecida."));
        }
        let scope = format!(
            "{storefront}:customization-requests:{}",
            wanted.unwrap_or("all")
        );
        let after = req
            .query("cursor")
            .map(|c| self.cursors.decode(&scope, c))
            .transpose()?;
        let mut index: Vec<(String, IndexEntry)> = self
            .store
            .query_all(keys::storefront(&storefront), "CUS#".into())
            .await?
            .into_iter()
            .filter_map(|i| {
                serde_json::from_value::<IndexEntry>(i.doc)
                    .ok()
                    .map(|e| (i.sk, e))
            })
            .filter(|(_, e)| wanted.is_none_or(|w| e.status == w))
            .collect();
        // O índice é por criação: o prazo do artesão é a criação + 72 h, então
        // os mais antigos vencem antes.
        let oldest_first = wanted == Some(status::AWAITING_ARTISAN);
        if !oldest_first {
            index.reverse();
        }
        let start = after
            .as_deref()
            .and_then(|a| index.iter().position(|(sk, _)| sk == a).map(|p| p + 1))
            .unwrap_or(0);
        let mut items = Vec::new();
        let mut last = None;
        for (sk, entry) in index.iter().skip(start).take(PAGE) {
            if let Some((r, _)) = self.customization(&entry.customization_id).await?
                && r.storefront_id == storefront
            {
                items.push(base_view(&r));
            }
            last = Some(sk.clone());
        }
        let more = start + PAGE < index.len();
        let next_cursor = last
            .filter(|_| more)
            .map(|l| self.cursors.encode(&scope, &l));
        Ok(Response::ok(&Page { items, next_cursor }))
    }

    /// A prévia (800 px) por endereço assinado de 5 minutos. O arquivo de
    /// produção só sai com a comanda, depois do pagamento.
    async fn customization_request_image(&self, req: &Request, id: &str) -> HttpResult {
        let (record, _) = self.storefront_customization(req, id).await?;
        let upload_id = record
            .upload_id
            .as_deref()
            .filter(|_| record.is_open())
            .ok_or_else(not_found)?;
        let signed: Value = internal::call(
            self.internal.as_ref(),
            "media",
            "customization_image_url",
            &json!({ "upload_id": upload_id, "variant": "preview" }),
        )
        .await?;
        Ok(Response::ok(
            &json!({ "url": signed["url"], "expires_at": signed["expires_at"] }),
        ))
    }

    /// Aceite ou desistência de quem pediu (conta ou comprovante), com
    /// `Idempotency-Key`.
    async fn buyer_write(&self, req: &Request, id: &str, accept: bool) -> HttpResult {
        // A posse primeiro: comprovante errado é 404 antes de qualquer outra coisa.
        self.buyer_customization(req, id).await?;
        let seen: Option<ProposalAcceptance> = if accept { Some(req.json()?) } else { None };
        let scope = auth::optional_user(req).map_or_else(|| format!("claim:{id}"), str::to_owned);
        let store = StoreIdempotency(Arc::clone(&self.store));
        let now = self.clock.epoch();
        idempotency::run(&store, req, &scope, now, || async {
            let (record, version) = self.buyer_customization_versioned(req, id).await?;
            let record = match &seen {
                Some(seen) => self.accept_customization(record, version, seen).await?,
                None => self.cancel_customization(record, version).await?,
            };
            Ok(Response::ok(&buyer_view(&record)))
        })
        .await
    }

    /// Resposta (`answer`) ou retirada, com `Idempotency-Key`.
    async fn storefront_write(&self, req: &Request, id: &str, answer: bool) -> HttpResult {
        let (_, _) = self.storefront_customization(req, id).await?;
        let account = auth::user(req)?.to_owned();
        let parsed = if answer {
            let body: Value = req.json()?;
            Some(serde_json::from_value::<ArtisanResponse>(body).map_err(|_| {
                invalid(
                    "decision",
                    "Responda com approve, propose_change ou decline, só com os campos de cada um.",
                )
            })?)
        } else {
            None
        };
        let store = StoreIdempotency(Arc::clone(&self.store));
        let now = self.clock.epoch();
        idempotency::run(&store, req, &account, now, || async {
            let (record, version) = self.storefront_customization(req, id).await?;
            let record = match parsed {
                Some(a) => self.answer_customization(record, version, a).await?,
                None => self.withdraw_customization(record, version).await?,
            };
            Ok(Response::ok(&base_view(&record)))
        })
        .await
    }

    /// A imagem da peça personalizada na venda paga, para a comanda: prévia ou
    /// original, assinada por 5 minutos, só a vitrine dona com a seção
    /// `pedidos`, até 90 dias depois da entrega. Cada acesso é registrado.
    async fn sale_customization_image(&self, req: &Request, sale_id: &str, id: &str) -> HttpResult {
        let storefront = auth::section(req, Section::Pedidos)?.to_owned();
        let account = auth::user(req)?.to_owned();
        let variant = match req.query("variant") {
            Some(v @ ("preview" | "original")) => v.to_owned(),
            _ => return Err(invalid("variant", "Use preview ou original.")),
        };
        // Só venda paga da própria vitrine (a não paga ou de outra é 404).
        let sale = self.owned_sale(&storefront, sale_id).await?;
        let upload_id = sale
            .items
            .iter()
            .filter_map(|i| i.customization.as_ref())
            .find(|c| c["customization_id"].as_str() == Some(id))
            .and_then(|c| c["upload_id"].as_str())
            .ok_or_else(not_found)?
            .to_owned();
        if let Some(delivered) = sale.shipping.delivered_at.as_deref().and_then(|d| {
            time::OffsetDateTime::parse(d, &time::format_description::well_known::Rfc3339).ok()
        }) && self.clock.now() > delivered + time::Duration::days(SALE_IMAGE_DAYS)
        {
            return Err(not_found());
        }
        let signed: Value = internal::call(
            self.internal.as_ref(),
            "media",
            "customization_image_url",
            &json!({ "upload_id": upload_id, "variant": variant }),
        )
        .await?;
        let at = self.clock.rfc3339();
        tracing::info!(sale = %sale_id, customization = %id, %variant, account = %account, "acesso à imagem da personalização");
        self.store
            .write(vec![saci_commerce_kit::store::WriteOp::put(
                saci_commerce_kit::store::Item::new(
                    keys::sale(sale_id),
                    format!("IMGACCESS#{at}#{id}"),
                    &json!({ "customization_id": id, "variant": variant, "account_id": account, "at": at }),
                )?
                .expiring(self.clock.epoch() + ACCESS_LOG_SECS),
            )])
            .await?;
        Ok(Response::ok(
            &json!({ "url": signed["url"], "expires_at": signed["expires_at"] }),
        ))
    }

    async fn my_customizations(&self, req: &Request) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        let scope = format!("{account}:customizations");
        let after = req
            .query("cursor")
            .map(|c| self.cursors.decode(&scope, c))
            .transpose()?;
        let page = self
            .store
            .query(
                Query::prefix(keys::account(&account), "CUS#")
                    .limit(PAGE)
                    .after(after)
                    .desc(),
            )
            .await?;
        let mut items = Vec::with_capacity(page.items.len());
        for idx in &page.items {
            let id = idx.sk.rsplit('#').next().unwrap_or_default();
            // O índice pode durar um instante a mais que o pedido.
            if let Some((r, _)) = self.customization(id).await?
                && r.account_id.as_deref() == Some(account.as_str())
            {
                let mut summary = json!({
                    "id": r.id, "status": r.status, "listing": listing_ref(&r),
                    "created_at": r.created_at,
                });
                if r.is_open() {
                    summary["expires_at"] = json!(r.expires_at);
                }
                items.push(summary);
            }
        }
        let next_cursor = page.last.map(|l| self.cursors.encode(&scope, &l));
        Ok(Response::ok(&Page { items, next_cursor }))
    }

    async fn claim_customization(&self, req: &Request, id: &str) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        let store = StoreIdempotency(Arc::clone(&self.store));
        let now = self.clock.epoch();
        idempotency::run(&store, req, &account, now, || async {
            let (mut record, version) = self.customization(id).await?.ok_or_else(not_found)?;
            let token_ok = req
                .header(CLAIM_HEADER)
                .is_some_and(|token| Self::claim_matches(&record, token));
            if !token_ok {
                return Err(not_found());
            }
            match record.account_id.as_deref() {
                Some(owner) if owner == account => {
                    return Ok(Response::ok(&buyer_view(&record)));
                }
                // De outra conta: 404, como se não existisse.
                Some(_) => return Err(not_found()),
                None => {}
            }
            if record.is_open() && self.open_customizations(&account).await? >= OPEN_PER_ACCOUNT {
                return Err(problem("customization-limit-reached"));
            }
            record.account_id = Some(account.clone());
            record.updated_at = self.clock.rfc3339();
            match self
                .store
                .write(self.customization_writes(&record, Some(version))?)
                .await
            {
                Ok(()) => Ok(Response::ok(&buyer_view(&record))),
                // Mudou entre a leitura e a escrita: a pessoa tenta de novo.
                Err(StoreError::Conflict) => Err(problem("invalid-state")),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }
}

#[cfg(test)]
#[path = "customization_api_tests.rs"]
pub(crate) mod tests;
