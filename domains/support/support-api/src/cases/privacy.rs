//! Exportação, exclusão de conta e guarda dos atendimentos.
//!
//! | Situação | O que acontece |
//! | --- | --- |
//! | Exportação | os atendimentos da conta, com linha do tempo, mensagens, comprovantes e fotos |
//! | Pedido de exclusão com atendimento aberto | bloqueado (`ticket-open`) |
//! | Exclusão, ligado a pedido | a conta, o código e a conversa saem; o resto fica pelo prazo do consumidor (5 anos) |
//! | Exclusão, sem pedido | tudo é apagado, com as fotos |
//!
//! Dúvida respondida pela Caipora não chega aqui: sem atendimento, não há registro.

use saci_commerce_kit::export::{ExportContext, redacted, sink_problem};
use saci_commerce_kit::privacy::Counts;
use saci_commerce_kit::problem::problem;
use saci_commerce_kit::store::{Expect, Item, StoreError, StoreExt, WriteOp};
use saci_commerce_kit::{Problem, internal};
use saci_export::{Section, SectionCount};
use serde_json::{Value, json};

use super::record::{CaseRecord, META, Status, case_pk};
use crate::Support;

/// Guarda de cada item do atendimento, em segundos, desde a última escrita.
///
/// São os 5 anos da categoria `consumer` (1.827 dias), mais 60 dias: o que foi
/// escrito na abertura não pode sair antes de contar 5 anos do encerramento.
pub(crate) const KEEP_SECS: u64 = (1_827 + 60) * 86_400;

/// O que não sai na exportação: chaves internas e prova de acesso.
const INTERNAL: &[&str] = &[
    "claim_hash",
    "internal_due_at",
    "alerted",
    "wake_at",
    "hold_pending",
    "registered",
];

/// Itens por transação ao apagar.
const ERASE_BATCH: usize = 50;
/// Tentativas contra outra escrita no mesmo registro.
const RETRIES: usize = 5;

impl Support {
    /// Os ids dos atendimentos da conta.
    async fn cases_of(&self, account: &str) -> Result<Vec<String>, Problem> {
        Ok(self
            .store
            .query_all(format!("CACC#{account}"), String::new())
            .await?
            .into_iter()
            .filter_map(|i| i.doc["id"].as_str().map(str::to_owned))
            .collect())
    }

    /// Quantos atendimentos da conta seguem abertos, e o protocolo do primeiro.
    pub(crate) async fn open_cases(&self, account: &str) -> Result<(u32, Option<String>), Problem> {
        let (mut open, mut first) = (0, None);
        for id in self.cases_of(account).await? {
            let (case, _) = self.load_case(&id).await?;
            if case.status != Status::Resolved {
                open += 1;
                first.get_or_insert(case.protocol);
            }
        }
        Ok((open, first))
    }

    /// Os atendimentos da conta, com tudo o que guardam.
    pub(crate) async fn export_cases(
        &self,
        ctx: &ExportContext<'_>,
    ) -> Result<SectionCount, Problem> {
        let mut w = ctx.writer(
            Section::BuyerSupport,
            "atendimentos",
            "saci-commerce/support",
        );
        for id in self.cases_of(&ctx.subject.account_id).await? {
            let (mut case, mut timeline, mut messages, mut receipts) =
                (Value::Null, Vec::new(), Vec::new(), Vec::new());
            for part in self.store.query_all(case_pk(&id), String::new()).await? {
                let doc = redacted(part.doc, INTERNAL);
                match part.sk.split('#').next() {
                    Some(META) => case = doc,
                    Some("EVT") => timeline.push(doc),
                    Some("MSG") => messages.push(doc),
                    Some("RCP") => receipts.push(doc),
                    _ => {}
                }
            }
            if case.is_null() {
                continue;
            }
            let uploads: Vec<String> = case["evidence"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|u| u.as_str().map(str::to_owned))
                .collect();
            let photos = self.photo_urls(&id, &uploads).await;
            w.push(
                id,
                json!({
                    "case": case,
                    "timeline": timeline,
                    "messages": messages,
                    "receipts": receipts,
                    "photos": photos,
                }),
            )
            .await
            .map_err(sink_problem)?;
        }
        w.finish().await.map_err(sink_problem)
    }

    /// Os endereços das fotos, para o exportador copiar. Foto já apagada não entra.
    async fn photo_urls(&self, case_id: &str, uploads: &[String]) -> Vec<Value> {
        let mut photos = Vec::with_capacity(uploads.len());
        for upload in uploads {
            let signed: Result<Value, Problem> = internal::call(
                self.internal.as_ref(),
                "media",
                "case_evidence_url",
                &json!({ "case_id": case_id, "upload_id": upload, "viewer": "exportacao" }),
            )
            .await;
            match signed {
                Ok(signed) => {
                    photos.push(json!({ "upload_id": upload, "url": signed["url"] }));
                }
                Err(p) => {
                    tracing::warn!(case = case_id, code = %p.code, "foto fora da exportação");
                }
            }
        }
        photos
    }

    /// A exclusão de conta nos atendimentos. Repetir não muda nada.
    pub(crate) async fn erase_cases(&self, account: &str) -> Result<Counts, Problem> {
        let mut counts = Counts::default();
        for id in self.cases_of(account).await? {
            if self.detach(&id).await? {
                counts.anonymized += 1;
            } else {
                self.erase(&id).await?;
                counts.erased += 1;
            }
        }
        Ok(counts)
    }

    /// Solta da pessoa o atendimento ligado a um pedido. `false` se não há pedido.
    async fn detach(&self, id: &str) -> Result<bool, Problem> {
        for _ in 0..RETRIES {
            let (mut case, version) = self.load_case(id).await?;
            if case.order_id.is_none() {
                return Ok(false);
            }
            let before = case.index_keys();
            case.account_id = None;
            case.claim_hash = None;
            case.conversation_id = None;
            let after = case.index_keys();
            let at = self.clock.epoch() + KEEP_SECS;
            let entry = case.index();
            let mut ops = vec![WriteOp::replace(
                Item::new(case_pk(id), META, &case)?.expiring(at),
                version,
            )];
            for key in before.iter().filter(|k| !after.contains(k)) {
                ops.push(WriteOp::delete(key.0.clone(), key.1.clone()));
            }
            for (pk, sk) in after {
                ops.push(WriteOp::put(Item::new(pk, sk, &entry)?.expiring(at)));
            }
            match self.store.write(ops).await {
                Ok(()) => return Ok(true),
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(problem("service-unavailable"))
    }

    /// Apaga o atendimento sem pedido e as fotos dele. O registro e o índice da
    /// conta saem por último: se parar no meio, a próxima tentativa o encontra.
    async fn erase(&self, id: &str) -> Result<(), Problem> {
        let (case, _): (CaseRecord, u64) = self.load_case(id).await?;
        let _: Value = internal::call(
            self.internal.as_ref(),
            "media",
            "discard_case_evidence",
            &json!({ "case_id": id }),
        )
        .await?;
        let parts: Vec<WriteOp> = self
            .store
            .query_all(case_pk(id), String::new())
            .await?
            .into_iter()
            .filter(|i| i.sk != META)
            .map(|i| WriteOp::delete(i.pk, i.sk))
            .collect();
        for batch in parts.chunks(ERASE_BATCH) {
            self.store.write(batch.to_vec()).await?;
        }
        let mut ops = vec![
            WriteOp::Delete {
                pk: case_pk(id),
                sk: META.into(),
                expect: Expect::Any,
            },
            WriteOp::delete(format!("CPROTO#{}", case.protocol), META),
        ];
        ops.extend(
            case.index_keys()
                .into_iter()
                .map(|(pk, sk)| WriteOp::delete(pk, sk)),
        );
        self.store.write(ops).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "privacy_tests.rs"]
mod tests;
