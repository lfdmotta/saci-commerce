//! Início da produção e lembrete de envio (história 09, S-19).
//!
//! A marca da vitrine é o único sinal de que a produção começou: uma peça
//! personalizada em produção não pode mais ser cancelada. Ela disputa a mesma
//! gravação condicional do cancelamento, então um dos dois vence.

use saci_commerce_kit::Problem;
use saci_commerce_kit::business_days::Calendar;
use saci_commerce_kit::clock::{parse_rfc3339, rfc3339_epoch};
use saci_commerce_kit::events;
use saci_commerce_kit::problem::{internal as internal_error, problem};
use saci_commerce_kit::store::{Item, StoreError, WriteOp};
use serde_json::json;

use crate::api::Orders;
use crate::model::{SaleRecord, sale_status as st};
use crate::returns::Change;

/// Vendas com lembrete de envio marcado.
const SHIP_DUE: &str = "SHIPDUE";
const DAY: u64 = 86_400;
/// Brasília está 3 horas atrás do UTC.
const BRASILIA: u64 = 3 * 3_600;

impl SaleRecord {
    /// Grava o início da produção, se ainda não há. `false`: já estava marcado.
    pub(crate) fn mark_production(&mut self, account: &str, at: &str) -> bool {
        if self.production_started_at.is_some() {
            return false;
        }
        self.production_started_at = Some(at.to_owned());
        self.production_started_by = Some(account.to_owned());
        true
    }
}

/// Quando lembrar: um dia útil antes do prazo, na mesma hora.
fn remind_at(ship_by: u64) -> Result<u64, Problem> {
    let calendar = Calendar::anbima().map_err(|e| internal_error(&e))?;
    let mut at = ship_by.saturating_sub(DAY);
    loop {
        let day = rfc3339_epoch(at.saturating_sub(BRASILIA));
        let date = saci_commerce_kit::clock::parse_date(day.get(..10).unwrap_or_default())
            .ok_or_else(|| internal_error(&"data do lembrete"))?;
        if calendar
            .is_business_day(date)
            .map_err(|e| internal_error(&e))?
        {
            return Ok(at);
        }
        at = at.saturating_sub(DAY);
    }
}

impl Orders {
    /// A vitrine marca o início da produção, com data e autor. Repetir não muda
    /// a data.
    ///
    /// # Errors
    /// `invalid-state` fora de `in_production`.
    pub async fn start_production(&self, id: &str, account: &str) -> Result<SaleRecord, Problem> {
        self.change_sale(id, |sale, at| {
            if sale.status != st::IN_PRODUCTION {
                return Err(problem("invalid-state"));
            }
            Ok(if sale.mark_production(account, at) {
                Change::Save(Vec::new())
            } else {
                Change::Keep
            })
        })
        .await
    }

    /// Marca o lembrete de envio da venda. Sem prazo, não faz nada.
    pub(crate) async fn schedule_ship_reminder(&self, sale: &SaleRecord) -> Result<(), Problem> {
        let Some(ship_by) = sale.deadline["ship_by"].as_str().and_then(parse_rfc3339) else {
            return Ok(());
        };
        self.store
            .write(vec![WriteOp::put(Item::new(
                SHIP_DUE,
                format!("{}#{}", rfc3339_epoch(remind_at(ship_by)?), sale.id),
                &json!({}),
            )?)])
            .await?;
        Ok(())
    }

    /// Publica `orders.sale.due_soon.v1`, uma vez, para as vendas que ainda não
    /// saíram. Devolve quantos lembretes saíram.
    ///
    /// # Errors
    /// Falha do armazenamento.
    pub async fn sweep_ship_reminders(&self) -> Result<usize, Problem> {
        let mut sent = 0;
        for (sk, id) in self.due(SHIP_DUE).await? {
            let mut ops = vec![WriteOp::delete(SHIP_DUE, sk)];
            let mut publishes = false;
            match self.sale(&id).await {
                Ok((sale, _))
                    if matches!(
                        sale.status.as_str(),
                        st::IN_PRODUCTION | st::AWAITING_SHIPMENT
                    ) =>
                {
                    ops.push(WriteOp::Publish(events::event(
                        "orders",
                        "orders.sale.due_soon.v1",
                        &sale.id,
                        &json!({
                            "sale_id": sale.id, "order_id": sale.order_id,
                            "storefront_id": sale.storefront_id, "ship_by": sale.deadline["ship_by"],
                        }),
                    )?));
                    publishes = true;
                }
                Ok(_) => {}
                Err(p) if p.code == "not-found" => {}
                Err(p) => return Err(p),
            }
            match self.store.write(ops).await {
                Ok(()) => sent += usize::from(publishes),
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::remind_at;
    use saci_commerce_kit::clock::{parse_rfc3339, rfc3339_epoch};

    #[test]
    fn lembra_um_dia_util_antes() {
        for (ship_by, at) in [
            // Quinta: lembra na quarta.
            ("2026-12-17T15:00:00Z", "2026-12-16T15:00:00"),
            // Segunda: lembra na sexta.
            ("2026-12-21T15:00:00Z", "2026-12-18T15:00:00"),
            // Depois do Natal (sexta), segunda lembra na quinta.
            ("2026-12-28T15:00:00Z", "2026-12-24T15:00:00"),
        ] {
            let got = parse_rfc3339(ship_by)
                .and_then(|e| remind_at(e).ok())
                .map(rfc3339_epoch)
                .unwrap_or_default();
            assert!(got.starts_with(at), "{ship_by}: {got}");
        }
    }
}
