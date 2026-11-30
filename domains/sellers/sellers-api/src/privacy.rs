//! As vitrines na exclusão de conta (história 40).
//!
//! | Momento | Responsável pela vitrine (`owner`) | Pessoa da equipe (`member`) |
//! | --- | --- | --- |
//! | `closure_blockers` | Papéis, a vitrine e os efeitos (a vitrine sai do ar, a equipe perde o acesso, convites cancelados) | Papel `member`; a vitrine **não** entra (R10) |
//! | Confirmação (`requested`) | Vitrine `closing` (404 público), `sellers.storefront.closing.v1`, equipe suspensa (sem acesso) | Nada: a própria conta já está travada |
//! | Reativação (`cancelled`) | A vitrine volta ao que era, `sellers.storefront.reopened.v1`, a equipe volta | Nada |
//! | Execução (`execute`) | Vitrine `closed` (nome e `url_name` ficam reservados, CNPJ mascarado fica pelo prazo fiscal), identidade visual apagada, equipe e convites removidos com aviso a cada pessoa, conferências apagadas, `sellers.storefront.closed.v1` | Sai da equipe; os convites recebidos somem |
//!
//! A pessoa da equipe **não encerra nem restaura** a vitrine: só a própria
//! conta (R10).

use saci_commerce_kit::events;
use saci_commerce_kit::grants::Grant;
use saci_commerce_kit::privacy::{Counts, PrivacyParticipant, PrivacySubject};
use saci_commerce_kit::store::{DocumentStore, Item, StoreExt, WriteOp};
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use crate::api::Sellers;
use crate::model::{StorefrontRecord, keys};

/// Situações da vitrine na exclusão de conta.
pub const CLOSING: &str = "closing";
/// Encerrada de vez.
pub const CLOSED: &str = "closed";

fn storefront_event(kind: &str, storefront: &str) -> Result<events::Event, Problem> {
    events::event(
        "sellers",
        &format!("sellers.storefront.{kind}.v1"),
        storefront,
        &json!({ "storefront_id": storefront, "reason": "account_closure" }),
    )
}

impl Sellers {
    /// `closure_blockers`: papéis, vitrines e efeitos. O `sellers` não tem
    /// pendência própria (as vendas e o saldo são do `orders` e do `finance`).
    pub(crate) async fn closure_blockers(&self, account: &str) -> Result<Value, Problem> {
        let mut roles = vec!["buyer".to_owned()];
        let mut storefront_ids = Vec::new();
        let mut member_of = Vec::new();
        let mut effects = Vec::new();
        if let Some(m) = self.membership(account).await? {
            if m.role == "owner" {
                roles.push("owner".into());
                storefront_ids.push(m.storefront_id.clone());
                let members = self.members(&m.storefront_id).await?;
                let active = members
                    .iter()
                    .filter(|r| r.status == "active" && r.account_id.as_deref() != Some(account))
                    .count();
                let invited = members.iter().filter(|r| r.status == "invited").count();
                effects
                    .push(json!({ "code": "storefront-closes", "storefront_id": m.storefront_id }));
                if active > 0 {
                    effects.push(json!({ "code": "team-loses-access", "storefront_id": m.storefront_id, "count": active }));
                }
                if invited > 0 {
                    effects.push(json!({ "code": "invites-cancelled", "storefront_id": m.storefront_id, "count": invited }));
                }
            } else {
                roles.push("member".into());
                member_of.push(m.storefront_id);
            }
        }
        Ok(json!({
            "roles": roles, "storefront_ids": storefront_ids, "member_of": member_of,
            "effects": effects, "blockers": [],
        }))
    }

    async fn set_status(
        &self,
        id: &str,
        status: &str,
        mut extra: Vec<WriteOp>,
    ) -> Result<Option<StorefrontRecord>, Problem> {
        let Some((mut s, version)) = self
            .store
            .load::<StorefrontRecord>(&keys::storefront(id), keys::META)
            .await?
        else {
            return Ok(None);
        };
        if status == CLOSING {
            if s.status == CLOSING || s.status == CLOSED {
                return Ok(Some(s));
            }
            s.paused_from = Some(s.status.clone());
        } else if status == "reopen" {
            if s.status != CLOSING {
                return Ok(Some(s));
            }
            s.status = s.paused_from.take().unwrap_or_else(|| "published".into());
        }
        if status != "reopen" {
            s.status = status.to_owned();
        }
        s.updated_at = Some(self.clock.rfc3339());
        let mut ops = vec![WriteOp::replace(
            Item::new(keys::storefront(id), keys::META, &s)?,
            version,
        )];
        ops.append(&mut extra);
        self.store.write(ops).await?;
        Ok(Some(s))
    }

    /// Suspende (ou devolve) o acesso da equipe ativa no autorizador.
    async fn team_access(&self, storefront: &str, owner: &str, on: bool) -> Result<(), Problem> {
        for m in self.members(storefront).await? {
            let Some(account) = m.account_id.as_deref() else {
                continue;
            };
            if m.status != "active" || account == owner {
                continue;
            }
            if on {
                self.grants
                    .put(
                        account,
                        &Grant {
                            storefront_id: storefront.to_owned(),
                            role: "member".into(),
                            sections: m.permissions.clone(),
                        },
                    )
                    .await?;
            } else {
                self.grants.remove(account).await?;
            }
        }
        Ok(())
    }

    async fn close_storefront(&self, id: &str, owner: &str) -> Result<Counts, Problem> {
        let mut counts = Counts::default();
        let mut ops = Vec::new();
        for m in self.members(id).await? {
            ops.push(WriteOp::delete(
                keys::storefront(id),
                format!("MEMBER#{}", m.id),
            ));
            counts.erased += 1;
            if let Some(fp) = &m.cpf_fingerprint {
                ops.push(WriteOp::delete(keys::pending(fp), m.id.clone()));
            }
            if let Some(account) = m.account_id.as_deref().filter(|a| *a != owner) {
                ops.push(WriteOp::delete(keys::invitations(account), m.id.clone()));
                if m.status == "active" {
                    ops.push(WriteOp::delete(keys::account(account), keys::MEMBERSHIP));
                    // O aviso à pessoa sai pelo `notifications` (consumidor deste evento).
                    ops.push(WriteOp::Publish(events::event(
                        "sellers",
                        "sellers.team.member_changed.v1",
                        id,
                        &json!({ "storefront_id": id, "member_account_id": account, "change": "removed" }),
                    )?));
                    self.grants.remove(account).await?;
                }
            }
        }
        for check in self
            .store
            .query_all(keys::account(owner), "CHECK#".into())
            .await?
        {
            ops.push(WriteOp::delete(check.pk, check.sk));
            counts.erased += 1;
        }
        ops.push(WriteOp::delete(keys::account(owner), keys::MEMBERSHIP));
        ops.push(WriteOp::Publish(storefront_event("closed", id)?));
        // Nome, endereço e CNPJ mascarado ficam (vendas e notas pelo prazo fiscal);
        // a identidade visual e o endereço do ateliê saem.
        let Some((mut s, version)) = self
            .store
            .load::<StorefrontRecord>(&keys::storefront(id), keys::META)
            .await?
        else {
            return Ok(counts);
        };
        for field in [
            s.slogan.take().is_some(),
            s.logo_url.take().is_some(),
            s.hero_image_url.take().is_some(),
            s.palette.take().is_some(),
            s.business_address_ref.take().is_some(),
        ] {
            counts.erased += u64::from(field);
        }
        s.font_option_id = None;
        s.paused_from = None;
        s.status = CLOSED.into();
        s.updated_at = Some(self.clock.rfc3339());
        ops.insert(
            0,
            WriteOp::replace(Item::new(keys::storefront(id), keys::META, &s)?, version),
        );
        counts.retained += 1;
        self.store.write(ops).await?;
        self.grants.remove(owner).await?;
        Ok(counts)
    }

    async fn leave_team(&self, account: &str, storefront: &str) -> Result<Counts, Problem> {
        let mut counts = Counts::default();
        let mut ops = vec![WriteOp::delete(keys::account(account), keys::MEMBERSHIP)];
        for m in self.members(storefront).await? {
            if m.account_id.as_deref() == Some(account) {
                ops.push(WriteOp::delete(
                    keys::storefront(storefront),
                    format!("MEMBER#{}", m.id),
                ));
                ops.push(WriteOp::Publish(events::event(
                    "sellers",
                    "sellers.team.member_changed.v1",
                    storefront,
                    &json!({ "storefront_id": storefront, "member_account_id": account, "change": "removed" }),
                )?));
                counts.erased += 1;
            }
        }
        self.store.write(ops).await?;
        self.grants.remove(account).await?;
        Ok(counts)
    }

    /// Convites recebidos pela conta (de qualquer vitrine).
    async fn drop_invitations(&self, account: &str) -> Result<u64, Problem> {
        let mut erased = 0;
        for inv in self
            .store
            .query_all(keys::invitations(account), String::new())
            .await?
        {
            self.store
                .write(vec![WriteOp::delete(inv.pk, inv.sk)])
                .await?;
            erased += 1;
        }
        Ok(erased)
    }
}

impl PrivacyParticipant for Sellers {
    fn domain(&self) -> &'static str {
        "sellers"
    }

    fn store(&self) -> &dyn DocumentStore {
        self.store.as_ref()
    }

    fn suspend<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<(), Problem>> {
        Box::pin(async move {
            if !s.is_owner() {
                return Ok(());
            }
            for id in &s.storefront_ids {
                self.set_status(
                    id,
                    CLOSING,
                    vec![WriteOp::Publish(storefront_event("closing", id)?)],
                )
                .await?;
                self.team_access(id, &s.account_id, false).await?;
            }
            Ok(())
        })
    }

    fn restore<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<(), Problem>> {
        Box::pin(async move {
            if !s.is_owner() {
                return Ok(());
            }
            for id in &s.storefront_ids {
                self.set_status(
                    id,
                    "reopen",
                    vec![WriteOp::Publish(storefront_event("reopened", id)?)],
                )
                .await?;
                self.team_access(id, &s.account_id, true).await?;
            }
            Ok(())
        })
    }

    fn execute<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<Counts, Problem>> {
        Box::pin(async move {
            let mut counts = Counts::default();
            if s.is_owner() {
                for id in &s.storefront_ids {
                    counts = counts.plus(self.close_storefront(id, &s.account_id).await?);
                }
            } else if let Some(m) = self.membership(&s.account_id).await?
                && m.role == "member"
            {
                counts = counts.plus(self.leave_team(&s.account_id, &m.storefront_id).await?);
            }
            counts.erased += self.drop_invitations(&s.account_id).await?;
            Ok(counts)
        })
    }
}

#[cfg(test)]
#[path = "privacy_tests.rs"]
mod tests;
