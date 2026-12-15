//! Pedidos de exemplo para o atendimento (história 09): um de cada situação,
//! com as datas contadas do relógio do servidor. Só o servidor de
//! desenvolvimento chama (`local-env/dev-server`); nenhuma Lambda usa.

use saci_commerce_kit::Problem;
use saci_commerce_kit::clock::rfc3339;
use serde::Serialize;
use serde_json::json;
use time::{Duration, OffsetDateTime};

use crate::api::Orders;
use crate::model::{SaleRecord, sale_status as st};
use crate::seed::{Purchase, PurchaseItem, demo_address, purchase};

/// Tigelas do Ateliê Barro Vivo: pronta entrega e aceita personalização.
const TIGELAS: &str = "lst_01M6A6FT00T7A3XNBF6AV1RE3Q";
/// Par de jarras do Barro Vivo: feita sob encomenda, em 20 dias úteis.
const JARRAS: &str = "lst_01M6A6FT00QHT5ACHRY7553V3Q";

/// Um pedido de exemplo criado.
#[derive(Debug, Clone, Serialize)]
pub struct Example {
    /// A situação, como em [`SITUATIONS`].
    pub situation: &'static str,
    /// Pedido.
    pub order_id: String,
    /// Número legível.
    pub number: String,
}

/// A peça de um pedido de exemplo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece {
    /// Sem personalização.
    Common,
    /// Personalizada, com a produção por começar.
    Custom,
    /// Personalizada, com a produção começada.
    CustomStarted,
}
use Piece::{Common, Custom, CustomStarted};

/// Uma situação: nome, situação da venda, dias desde a última mudança e a peça.
struct Situation(&'static str, &'static str, i64, Piece);

const TABLE: [Situation; 11] = [
    Situation("aguardando-pagamento", st::PENDING_PAYMENT, 0, Common),
    Situation("pago", st::AWAITING_SHIPMENT, 1, Common),
    Situation("em-producao", st::IN_PRODUCTION, 2, Common),
    Situation(
        "personalizado-em-producao",
        st::IN_PRODUCTION,
        2,
        CustomStarted,
    ),
    Situation("enviado", st::SHIPPED, 2, Common),
    Situation("atrasado", st::SHIPPED, 30, Common),
    Situation("entregue-hoje", st::DELIVERED, 0, Common),
    Situation("entregue-ha-7-dias", st::DELIVERED, 7, Common),
    Situation("entregue-ha-8-dias", st::DELIVERED, 8, Common),
    Situation("personalizado-entregue", st::DELIVERED, 2, CustomStarted),
    Situation("personalizado-pago", st::IN_PRODUCTION, 0, Custom),
];

/// Os nomes das situações, na ordem em que são criadas.
#[must_use]
pub fn situations() -> Vec<&'static str> {
    TABLE.iter().map(|s| s.0).collect()
}

/// Cria um pedido de cada situação para a conta, com os números `49SSNN`
/// (`SS` é a remessa, `NN` a situação).
///
/// # Errors
/// Falha do armazenamento, do catálogo ou do cofre de endereços.
pub async fn create(orders: &Orders, account: &str, batch: u32) -> Result<Vec<Example>, Problem> {
    let address = demo_address()?;
    let now = orders.clock.now();
    let mut out = Vec::with_capacity(TABLE.len());
    for (n, Situation(name, status, days, piece)) in TABLE.iter().enumerate() {
        let changed = now - Duration::days(*days);
        let listing = if *status == st::IN_PRODUCTION && *piece == Common {
            JARRAS
        } else {
            TIGELAS
        };
        let p = Purchase {
            id: saci_ids::Id::new(saci_ids::prefix::ORDER).to_string(),
            number: format!("49{:02}{:02}", batch % 100, n + 1),
            account_id: account.to_owned(),
            created_at: rfc3339(if *status == st::PENDING_PAYMENT {
                changed
            } else {
                changed - Duration::days(12)
            }),
            updated_at: rfc3339(changed),
            status: (*status).to_owned(),
            tracking_code: matches!(*status, st::SHIPPED | st::DELIVERED)
                .then(|| format!("QB{:07}{:02}BR", now.unix_timestamp() % 10_000_000, n + 1)),
            items: vec![PurchaseItem {
                listing_id: listing.into(),
                quantity: 1,
            }],
        };
        purchase(orders, &p, &address, |sale| {
            finish(sale, changed, *piece);
        })
        .await?;
        out.push(Example {
            situation: name,
            order_id: p.id,
            number: p.number,
        });
    }
    Ok(out)
}

/// O que a compra de exemplo comum não tem: a previsão de entrega, a
/// personalização e o início da produção.
fn finish(sale: &mut SaleRecord, changed: OffsetDateTime, piece: Piece) {
    if sale.status != st::PENDING_PAYMENT {
        sale.shipping.estimated_delivery = Some(rfc3339(changed + Duration::days(9)));
    }
    if piece != Common {
        for item in &mut sale.items {
            item.customization = Some(json!({
                "customization_id": saci_ids::Id::new("cus").to_string(),
                "options": [{ "name": "Cor do esmalte", "value": "Verde", "changed": true }],
                "instructions": [],
                "agreed_days": 15,
            }));
        }
    }
    if piece == CustomStarted {
        let storefront = sale.storefront_id.clone();
        sale.mark_production(&storefront, &rfc3339(changed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_situation_appears_once() {
        let mut names = situations();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TABLE.len());
    }
}
