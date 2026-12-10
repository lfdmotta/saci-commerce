//! Operações internas da busca (função `catalog-search-internal`, alvo
//! `search`).
//!
//! | Operação | Quem chama | O que faz |
//! | --- | --- | --- |
//! | `reindex_storefront` | `catalog` | Refaz as peças e a banca de uma vitrine |
//! | `rebuild` | `catalog` (migração) | Refaz a projeção inteira |
//! | `search_internal` | `assistant` (história 07) | Peças publicadas por filtros, sem página |
//!
//! `search_internal` nunca devolve `placements`, `rank` nem `sponsored`: a
//! Caipora trata todos os anúncios em pé de igualdade (decisão D8 da história
//! 07). A ordem é a do catálogo (`seq`), sem destaque pago.

use std::sync::Arc;

use saci_catalog_api::model::Listing;
use saci_commerce_kit::internal::{InternalHandler, payload, reply, unknown_op};
use saci_commerce_kit::problem::invalid;
use saci_commerce_kit::text::{matches_all, normalize, words};
use saci_commerce_kit::types::REGIONS;
use saci_commerce_kit::{BoxFut, Problem};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::indexer::Indexer;
use crate::search::Search;

/// Máximo de peças por chamada.
pub const MAX_LIMIT: usize = 50;

/// Filtros de `search_internal` (`internal/catalog.yaml`). Todos opcionais.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InternalFilters {
    /// Palavras, sem acento.
    pub q: Option<String>,
    /// `slug` da categoria.
    pub category: Option<String>,
    /// Região do Brasil.
    pub region: Option<String>,
    /// UF do artesão.
    pub state: Option<String>,
    /// Matéria.
    pub material: Option<String>,
    /// Piso, em centavos (inclusivo).
    pub price_min: Option<i64>,
    /// Teto, em centavos (inclusivo).
    pub price_max: Option<i64>,
    /// Vitrine.
    pub storefront_id: Option<String>,
    /// Só pronta-entrega com estoque.
    pub ready_to_ship: Option<bool>,
    /// Corta o que demora mais para ficar pronto.
    pub max_production_days: Option<u32>,
}

/// Pedido de `search_internal`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InternalSearch {
    /// Filtros.
    pub filters: InternalFilters,
    /// Restringe aos anúncios.
    #[serde(default)]
    pub ids: Vec<String>,
    /// Até 50.
    pub limit: usize,
}

impl Search {
    /// As peças publicadas que passam em todos os filtros, até `limit`.
    ///
    /// # Errors
    ///
    /// `validation-failed` com limite ou região fora do contrato.
    pub async fn search_internal(&self, req: &InternalSearch) -> Result<Vec<Listing>, Problem> {
        if req.limit == 0 || req.limit > MAX_LIMIT {
            return Err(invalid("limit", "Use de 1 a 50."));
        }
        if req.ids.len() > MAX_LIMIT {
            return Err(invalid("ids", "Use no máximo 50 ids."));
        }
        let f = &req.filters;
        if f.region.as_deref().is_some_and(|r| !REGIONS.contains(&r)) {
            return Err(invalid("region", "Região inválida."));
        }
        let w = words(f.q.as_deref());
        let material = f.material.as_deref().map(normalize);
        let snap = self.docs().await?;
        Ok(snap
            .docs
            .iter()
            .filter(|d| req.ids.is_empty() || req.ids.contains(&d.listing.id))
            .filter(|d| matches_all(&d.text, &w))
            .filter(|d| {
                f.category
                    .as_ref()
                    .is_none_or(|c| d.listing.category.slug == *c)
            })
            .filter(|d| {
                f.region
                    .as_ref()
                    .is_none_or(|r| d.listing.artisan.region == *r)
            })
            .filter(|d| {
                f.state
                    .as_ref()
                    .is_none_or(|s| d.listing.artisan.state == *s)
            })
            .filter(|d| {
                material
                    .as_ref()
                    .is_none_or(|m| d.materials_norm.contains(m))
            })
            .filter(|d| f.price_min.is_none_or(|m| d.listing.price.amount >= m))
            .filter(|d| f.price_max.is_none_or(|m| d.listing.price.amount <= m))
            .filter(|d| {
                f.storefront_id
                    .as_ref()
                    .is_none_or(|s| d.listing.artisan.id == *s)
            })
            .filter(|d| {
                f.ready_to_ship != Some(true)
                    || d.listing.availability.as_deref() == Some("ready_to_ship")
            })
            .filter(|d| {
                f.max_production_days
                    .is_none_or(|m| d.listing.production_days <= m)
            })
            .take(req.limit)
            .map(|d| {
                let mut l = d.listing.clone();
                l.sponsored = None;
                l
            })
            .collect())
    }
}

/// A função `catalog-search-internal`: reindexação e a busca da Caipora.
#[derive(Debug, Clone)]
pub struct SearchInternal {
    /// O indexador.
    pub indexer: Indexer,
    /// A leitura da projeção.
    pub search: Arc<Search>,
}

#[derive(Debug, Deserialize)]
struct StorefrontRef {
    storefront_id: String,
}

impl InternalHandler for SearchInternal {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            match op {
                "reindex_storefront" => {
                    self.indexer
                        .reindex_storefront(&payload::<StorefrontRef>(body)?.storefront_id)
                        .await?;
                    reply(&json!({}))
                }
                "rebuild" => reply(&json!({ "storefronts": self.indexer.rebuild().await? })),
                "search_internal" => {
                    let req: InternalSearch = serde_json::from_value(body)
                        .map_err(|e| invalid("filters", &format!("Pedido inválido: {e}")))?;
                    reply(&json!({ "items": self.search.search_internal(&req).await? }))
                }
                _ => Err(unknown_op("search", op)),
            }
        })
    }
}
