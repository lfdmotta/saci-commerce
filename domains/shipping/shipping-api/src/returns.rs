//! Etiqueta de volta e invalidação da de ida (história 09, S-4 e S-19; contrato
//! `saci-contracts/internal/shipping.yaml`). Só o `orders` chama.
//!
//! - `create_return_label`: uma etiqueta por devolução, com prazo para postar.
//!   Quem paga vem decidido no pedido (Q-4); aqui só é guardado.
//! - `void_label`: a etiqueta de uma venda cancelada deixa de valer. Sem
//!   etiqueta ainda, fica a marca, e a compra atrasada não acontece.
//!
//! | `pk` | `sk` | Documento |
//! | --- | --- | --- |
//! | `RETL#<devolução>` | `META` | [`ReturnLabelRecord`] |
//! | `TRACK#<código>` | `META` | venda **e devolução**: o webhook separa a volta da ida |

use saci_commerce_kit::Problem;
use saci_commerce_kit::clock::rfc3339_epoch;
use saci_commerce_kit::problem::{invalid, problem, unavailable};
use saci_commerce_kit::store::{Expect, Item, StoreError, StoreExt, WriteOp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::carrier::ReturnLabelRequest;
use crate::{LABEL_URL_SECS, LabelRecord, Shipping};

/// Pedido de etiqueta de volta.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReturnLabel {
    /// Devolução (`ret_`).
    pub return_id: String,
    /// Venda.
    pub sale_id: String,
    /// Vitrine que recebe.
    pub storefront_id: String,
    /// Número legível da venda.
    pub sale_number: String,
    /// Nome da vitrine.
    pub recipient_name: String,
    /// `saci` ou `artisan`.
    pub paid_by: String,
    /// Dias corridos para postar.
    pub valid_days: u32,
}

/// Etiqueta de volta guardada.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReturnLabelRecord {
    /// Venda.
    pub sale_id: String,
    /// Vitrine.
    pub storefront_id: String,
    /// PDF no balde de `files.`.
    pub key: String,
    /// Rastreio.
    pub tracking_code: String,
    /// Até quando pode ser postada.
    pub expires_at: String,
    /// Quem paga.
    pub paid_by: String,
}

/// Pedido de invalidação.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoidLabel {
    /// Venda.
    pub sale_id: String,
    /// Resolução (guardada para a auditoria).
    pub resolution_id: String,
}

fn return_pk(return_id: &str) -> String {
    format!("RETL#{return_id}")
}

impl Shipping {
    /// Emite a etiqueta de volta, ou devolve a já emitida com um endereço novo.
    pub async fn create_return_label(&self, r: &CreateReturnLabel) -> Result<Value, Problem> {
        if !matches!(r.paid_by.as_str(), "saci" | "artisan") {
            return Err(invalid("paid_by", "A etiqueta é da Saci ou do artesão."));
        }
        if !(1..=60).contains(&r.valid_days) {
            return Err(invalid("valid_days", "De 1 a 60 dias."));
        }
        let pk = return_pk(&r.return_id);
        if let Some((found, _)) = self.store.load::<ReturnLabelRecord>(&pk, "META").await? {
            return self.return_label_view(&r.return_id, &found);
        }
        let expires_at = rfc3339_epoch(self.clock.epoch() + u64::from(r.valid_days) * 86_400);
        let label = self
            .carrier
            .buy_return_label(&ReturnLabelRequest {
                return_id: r.return_id.clone(),
                sale_number: r.sale_number.clone(),
                recipient_name: r.recipient_name.clone(),
                post_by: expires_at.chars().take(10).collect(),
            })
            .await
            .map_err(|e| unavailable(&e))?;
        let tracking_code = label
            .tracking_code
            .ok_or_else(|| unavailable(&"etiqueta de volta sem rastreio"))?;
        let record = ReturnLabelRecord {
            sale_id: r.sale_id.clone(),
            storefront_id: r.storefront_id.clone(),
            key: format!("labels/returns/{}.pdf", r.return_id),
            tracking_code,
            expires_at,
            paid_by: r.paid_by.clone(),
        };
        self.files
            .put(&record.key, label.pdf, "application/pdf")
            .await?;
        let track = json!({
            "sale_id": r.sale_id, "storefront_id": r.storefront_id, "return_id": r.return_id,
        });
        let written = self
            .store
            .write(vec![
                WriteOp::create(Item::new(pk.clone(), "META", &record)?),
                WriteOp::put(Item::new(
                    format!("TRACK#{}", record.tracking_code),
                    "META",
                    &track,
                )?),
            ])
            .await;
        match written {
            Ok(()) => self.return_label_view(&r.return_id, &record),
            // Dois pedidos ao mesmo tempo: vale a etiqueta que entrou primeiro.
            Err(StoreError::Conflict) => {
                let (found, _) = self
                    .store
                    .load::<ReturnLabelRecord>(&pk, "META")
                    .await?
                    .ok_or_else(|| problem("service-unavailable"))?;
                self.return_label_view(&r.return_id, &found)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn return_label_view(
        &self,
        return_id: &str,
        record: &ReturnLabelRecord,
    ) -> Result<Value, Problem> {
        let url = self
            .signer
            .sign(&record.key, self.clock.epoch() + LABEL_URL_SECS)?;
        Ok(json!({
            "return_id": return_id,
            "tracking_code": record.tracking_code,
            "url": url,
            "expires_at": record.expires_at,
            "paid_by": record.paid_by,
        }))
    }

    /// Invalida a etiqueta de ida. `true` se havia etiqueta.
    pub async fn void_label(&self, r: &VoidLabel) -> Result<bool, Problem> {
        let pk = format!("LABEL#{}", r.sale_id);
        for _ in 0..5 {
            let (record, expect, version) =
                match self.store.load::<LabelRecord>(&pk, "META").await? {
                    Some((label, _)) if label.posted => return Err(problem("invalid-state")),
                    Some((label, _)) if label.voided_by.is_some() => {
                        return Ok(!label.key.is_empty());
                    }
                    Some((label, version)) => (label, Expect::Version(version), version + 1),
                    None => (LabelRecord::default(), Expect::Absent, 1),
                };
            let had = !record.key.is_empty();
            let voided = LabelRecord {
                voided_by: Some(r.resolution_id.clone()),
                ..record
            };
            let item = Item::new(pk.clone(), "META", &voided)?.with_version(version);
            match self.store.write(vec![WriteOp::Put { item, expect }]).await {
                Ok(()) => return Ok(had),
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    /// A peça saiu: a etiqueta de ida não pode mais ser invalidada.
    pub(crate) async fn mark_posted(&self, sale_id: &str) -> Result<(), Problem> {
        let pk = format!("LABEL#{sale_id}");
        if let Some((mut label, version)) = self.store.load::<LabelRecord>(&pk, "META").await?
            && !label.posted
        {
            label.posted = true;
            self.store
                .write(vec![WriteOp::replace(
                    Item::new(pk, "META", &label)?,
                    version,
                )])
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "returns_tests.rs"]
mod tests;
