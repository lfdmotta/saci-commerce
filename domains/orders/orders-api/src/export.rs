//! Pedidos e vendas na exportação de dados (história 41).
//!
//! | Seção | O que sai |
//! | --- | --- |
//! | `consumidor/pedidos` | As compras da conta (índice `ACC#`): o pedido e as vendas dele **como guardados**, sem os campos internos. As `address_ref` vão como referências; o identity as abre no cofre. Notas fiscais: [`InvoiceSource`] |
//! | `consumidor/pedidos` (`personalizacoes`) | Os pedidos de personalização da conta (história 08), comprados ou não, sem o resumo do comprovante, e a imagem enviada (a versão de produção), copiada pelo endereço assinado do `media` |
//! | `lojista/financeiro` | As vendas das vitrines da pessoa responsável (índice `STF#`), pela lista [`SELLER_SALE_FIELDS`]: nada que identifique quem comprou (decisão R3) |
//!
//! A venda vista pelo lojista é a **exceção** à regra da exportação: ela tem
//! dados de outra pessoa (quem comprou), então só sai o que está na lista, e um
//! campo novo na venda **não** passa sozinho. O teste de instantâneo
//! (`export_snapshot.json`) lista também os campos guardados e não exportados,
//! para a revisão de privacidade decidir.

use saci_commerce_kit::export::{ExportContext, PrivacyExporter, redacted, sink_problem};
use saci_commerce_kit::store::{DocumentStore, StoreExt};
use saci_commerce_kit::{BoxFut, Problem};
use saci_export::{Section, SectionCount, SectionStatus, allow_only};
use serde_json::{Value, json};

use crate::api::Orders;
use crate::model::keys;

/// O que sai da venda na exportação de lojista (R3). Tudo o mais fica:
/// `buyer`, `address_ref`, `address_fixture`, `customization` (texto e fotos de
/// referência), `shipping.tracking_code`, `return` (motivo), `ticket_protocol`
/// e `invoice` (a nota tem os dados de quem comprou).
pub const SELLER_SALE_FIELDS: &[&str] = &[
    "id",
    "order_id",
    "number",
    "storefront_id",
    "storefront_name",
    "status",
    "placed_at",
    "updated_at",
    "items[].listing_id",
    "items[].title",
    "items[].photo_url",
    "items[].quantity",
    "items[].unit_price",
    "deadline.ship_by",
    "deadline.production_days",
    "shipping.service",
    "shipping.price",
    "shipping.days",
    "shipping.label_available",
    "shipping.shipped_at",
    "shipping.delivered_at",
    "shipping.estimated_delivery",
    "return.opened_at",
    "history[].status",
    "history[].at",
];

/// A venda vista pelo lojista: a lista do que pode sair e, se a peça foi
/// personalizada, só `customized: true` (o texto e as fotos ficam).
#[must_use]
pub fn seller_sale(stored: &Value) -> Value {
    let mut out = allow_only(stored, SELLER_SALE_FIELDS);
    if let (Some(items), Some(src)) = (
        out.get_mut("items").and_then(Value::as_array_mut),
        stored["items"].as_array(),
    ) {
        for (item, original) in items.iter_mut().zip(src) {
            if let Some(map) = item.as_object_mut() {
                map.insert(
                    "customized".into(),
                    json!(!original["customization"].is_null()),
                );
            }
        }
    }
    out
}

/// De onde vêm as notas fiscais (CA 08). Hoje só [`NoInvoices`]: a integração
/// com o emissor é a pendência P1 da história 41.
pub trait InvoiceSource: Send + Sync + std::fmt::Debug {
    /// As notas das vendas, ou `None` quando a fonte não está disponível.
    fn invoices<'a>(&'a self, sale_ids: &'a [String]) -> BoxFut<'a, Option<Vec<Value>>>;
}

/// Sem emissor integrado: a seção de notas fiscais sai `unavailable`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoInvoices;

impl InvoiceSource for NoInvoices {
    fn invoices<'a>(&'a self, _sale_ids: &'a [String]) -> BoxFut<'a, Option<Vec<Value>>> {
        Box::pin(async { None })
    }
}

/// A nota quando não há notas fiscais.
pub const INVOICES_NOTE: &str =
    "As notas fiscais serão incluídas quando a integração com o emissor das notas estiver pronta.";

impl Orders {
    async fn doc(&self, pk: &str) -> Result<Option<Value>, Problem> {
        Ok(self.store.get(pk, keys::META).await?.map(|i| i.doc))
    }

    async fn export_purchases(
        &self,
        ctx: &ExportContext<'_>,
    ) -> Result<Vec<SectionCount>, Problem> {
        let section = Section::BuyerOrders;
        let mut w = ctx.writer(section, "pedidos", "saci-commerce/orders");
        let mut refs = Vec::new();
        let mut sale_ids = Vec::new();
        for item in self
            .store
            .query_all(keys::account(&ctx.subject.account_id), "ORD#".into())
            .await?
        {
            let Some(order_id) = item.sk.rsplit('#').next().map(str::to_owned) else {
                continue;
            };
            let Some(order) = self.doc(&keys::order(&order_id)).await? else {
                continue;
            };
            let mut sales = Vec::new();
            for id in order["sale_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if let Some(sale) = self.doc(&keys::sale(id)).await? {
                    if let Some(r) = sale["address_ref"].as_str() {
                        refs.push(r.to_owned());
                    }
                    sale_ids.push(id.to_owned());
                    sales.push(redacted(
                        sale,
                        &["address_fixture", "production_started_by"],
                    ));
                }
            }
            if let Some(r) = order["address_ref"].as_str() {
                refs.push(r.to_owned());
            }
            w.push(
                order_id,
                json!({ "order": redacted(order, &[]), "sales": sales }),
            )
            .await
            .map_err(sink_problem)?;
        }
        refs.sort();
        refs.dedup();
        ctx.address_refs(section, &refs).await?;
        let mut counts = vec![w.finish().await.map_err(sink_problem)?];
        counts.push(self.export_customizations(ctx, section).await?);
        counts.push(self.export_invoices(ctx, section, &sale_ids).await?);
        Ok(counts)
    }

    /// Os pedidos de personalização de quem pediu, com a imagem. Nunca vão
    /// na exportação do lojista: lá a venda leva só `customized: true`.
    async fn export_customizations(
        &self,
        ctx: &ExportContext<'_>,
        section: Section,
    ) -> Result<SectionCount, Problem> {
        let mut w = ctx.writer(section, "personalizacoes", "saci-commerce/orders");
        for entry in self
            .store
            .query_all(keys::account(&ctx.subject.account_id), "CUS#".into())
            .await?
        {
            let id = entry.sk.rsplit('#').next().unwrap_or_default().to_owned();
            let Some(item) = self
                .store
                .get(&crate::customization::customization_pk(&id), keys::META)
                .await?
            else {
                continue;
            };
            let mut doc = redacted(item.doc, &["claim_digest"]);
            if let Some(upload) = doc["upload_id"].as_str().map(str::to_owned) {
                // O arquivo é copiado pelo endereço (resolvedor de `files./customizations/`);
                // imagem já apagada não entra.
                let signed: Result<Value, Problem> = saci_commerce_kit::internal::call(
                    self.internal.as_ref(),
                    "media",
                    "customization_image_url",
                    &json!({ "upload_id": upload, "variant": "original" }),
                )
                .await;
                if let Ok(signed) = signed
                    && let Some(url) = signed["url"].as_str()
                {
                    doc["image_file"] = json!({ "url": url });
                }
            }
            w.push(id, doc).await.map_err(sink_problem)?;
        }
        w.finish().await.map_err(sink_problem)
    }

    async fn export_invoices(
        &self,
        ctx: &ExportContext<'_>,
        section: Section,
        sale_ids: &[String],
    ) -> Result<SectionCount, Problem> {
        let mut w = ctx.writer(section, "notas_fiscais", "saci-commerce/orders");
        // Sem emissor integrado (pendência P1): a fonte entra como campo do
        // `Orders` junto com o adaptador real.
        match NoInvoices.invoices(sale_ids).await {
            Some(list) => {
                for (i, nf) in list.into_iter().enumerate() {
                    w.push(format!("nfe_{i}"), nf).await.map_err(sink_problem)?;
                }
            }
            None => w.mark(SectionStatus::Partial, INVOICES_NOTE),
        }
        w.finish().await.map_err(sink_problem)
    }

    async fn export_sales(&self, ctx: &ExportContext<'_>) -> Result<Vec<SectionCount>, Problem> {
        let section = Section::SellerFinance;
        let mut w = ctx.writer(section, "vendas", "saci-commerce/orders");
        if !ctx.subject.is_owner() {
            w.mark(
                SectionStatus::Unavailable,
                "Só a pessoa responsável pela vitrine pode exportar as vendas.",
            );
        }
        for storefront in ctx
            .subject
            .storefront_ids
            .iter()
            .filter(|_| ctx.subject.is_owner())
        {
            for item in self
                .store
                .query_all(keys::storefront(storefront), "SAL#".into())
                .await?
            {
                let id = item.sk.trim_start_matches("SAL#").to_owned();
                if let Some(sale) = self.doc(&keys::sale(&id)).await? {
                    w.push(id, seller_sale(&sale)).await.map_err(sink_problem)?;
                }
            }
        }
        Ok(vec![w.finish().await.map_err(sink_problem)?])
    }
}

impl PrivacyExporter for Orders {
    fn domain(&self) -> &'static str {
        "orders"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn sections(&self) -> &'static [Section] {
        &[Section::BuyerOrders, Section::SellerFinance]
    }

    fn export<'a>(
        &'a self,
        ctx: &'a ExportContext<'a>,
        section: Section,
    ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>> {
        Box::pin(async move {
            match section {
                Section::BuyerOrders => self.export_purchases(ctx).await,
                Section::SellerFinance => self.export_sales(ctx).await,
                _ => Ok(Vec::new()),
            }
        })
    }
}
