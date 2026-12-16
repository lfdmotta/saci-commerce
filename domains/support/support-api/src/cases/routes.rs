//! As rotas de quem comprou (S-9, S-14 e S-15).
//!
//! Prova de posse: a conta dona, ou o código de acompanhamento em
//! `X-Case-Claim`. Atendimento de outra pessoa, protocolo errado e código errado
//! recebem o mesmo 404. Só os erros contam para o limite por IP.

use std::sync::Arc;

use saci_commerce_kit::Problem;
use saci_commerce_kit::auth;
use saci_commerce_kit::clock::rfc3339;
use saci_commerce_kit::http::{HttpResult, Request, Response};
use saci_commerce_kit::idempotency::{self, StoreIdempotency};
use saci_commerce_kit::limits;
use saci_commerce_kit::problem::{invalid, not_found, problem};
use saci_commerce_kit::store::{Query, StoreExt, WriteOp};
use saci_commerce_kit::types::Page;
use serde::Deserialize;
use serde_json::{Value, json};

use super::draft::TimelineEvent;
use super::intake::{Owner, clean, visible_offers};
use super::messages::CaseMessage;
use super::record::{
    Author, CaseRecord, IndexEntry, META, Offer, SolutionType, Status, Trigger, protocol_pk,
};
use crate::Support;

/// Atendimentos por página.
const PAGE: usize = 20;
/// Códigos e protocolos errados por IP, por hora.
const WRONG_CLAIMS: u32 = 10;
const HOUR: u64 = 3_600;
const STATUSES: [&str; 7] = [
    "open",
    "proposed",
    "executing",
    "escalated",
    "in_service",
    "waiting_customer",
    "resolved",
];

fn as_pdf(req: &Request) -> Result<bool, Problem> {
    Ok(req.query_enum("format", &["json", "pdf"])? == Some("pdf"))
}

impl Support {
    /// As rotas de `/v1/support/me/cases` e `/v1/support/cases`.
    pub(crate) async fn case_routes(&self, req: &Request, rest: &[&str]) -> HttpResult {
        match (req.method.as_str(), rest) {
            ("GET", ["me", "cases"]) => self.my_cases(req).await,
            ("POST", ["cases", "lookup"]) => self.lookup(req).await,
            ("GET", ["cases", id]) => {
                let case = self.owned_case(req, id).await?;
                Ok(Response::ok(&self.view(&case, req.query("after")).await?))
            }
            ("POST", ["cases", id, "messages"]) => self.send(req, id).await,
            ("POST", ["cases", id, "human"]) => {
                self.act(req, id, |case| async move {
                    self.change(&case.id, |d| {
                        if d.case.status == Status::Resolved {
                            return Err(problem("case-closed"));
                        }
                        d.escalate(
                            Trigger::Customer,
                            Author::Customer,
                            "Pediu para falar com uma pessoa.",
                        )
                    })
                    .await
                })
                .await
            }
            ("POST", ["cases", id, "reopen"]) => {
                self.act(req, id, |case| async move { self.reopen(&case.id).await })
                    .await
            }
            ("POST", ["cases", id, "solutions", solution, "accept"]) => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Body {
                    version: u32,
                }
                let body: Body = req.json()?;
                if body.version == 0 {
                    return Err(invalid("version", "Versão inválida."));
                }
                self.act(req, id, |case| async move {
                    Box::pin(self.accept(&case.id, solution, body.version)).await
                })
                .await
            }
            ("GET", ["cases", id, "receipts", number]) => {
                let case = self.owned_case(req, id).await?;
                let number: u32 = number.parse().map_err(|_| not_found())?;
                self.receipt(&case, number, as_pdf(req)?).await
            }
            ("GET", ["cases", id, "history"]) => {
                let case = self.owned_case(req, id).await?;
                self.history(&case, as_pdf(req)?).await
            }
            _ => Err(not_found()),
        }
    }

    /// Uma ação do dono, uma vez por `Idempotency-Key`. Responde com a ficha.
    async fn act<F, Fut>(&self, req: &Request, id: &str, action: F) -> HttpResult
    where
        F: FnOnce(CaseRecord) -> Fut,
        Fut: Future<Output = Result<CaseRecord, Problem>>,
    {
        let case = self.owned_case(req, id).await?;
        let store = StoreIdempotency(Arc::clone(&self.store));
        let scope = format!("case:{id}");
        idempotency::run(&store, req, &scope, self.clock.epoch(), || async {
            let case = action(case).await?;
            Ok(Response::ok(&self.view(&case, None).await?))
        })
        .await
    }

    /// O limite de erros do IP já estourou?
    async fn check_wrong(&self, req: &Request) -> Result<String, Problem> {
        let scope = format!("case-claim:{}", req.source_ip.as_deref().unwrap_or("-"));
        limits::check(
            self.store.as_ref(),
            &scope,
            HOUR,
            WRONG_CLAIMS,
            self.clock.epoch(),
            "rate-limited",
        )
        .await?;
        Ok(scope)
    }

    async fn wrong(&self, scope: &str) -> Problem {
        // O contador cheio já é barrado na próxima tentativa.
        let _ = limits::hit(
            self.store.as_ref(),
            scope,
            HOUR,
            WRONG_CLAIMS,
            self.clock.epoch(),
            "rate-limited",
        )
        .await;
        not_found()
    }

    /// O atendimento, se quem pede é o dono.
    async fn owned_case(&self, req: &Request, id: &str) -> Result<CaseRecord, Problem> {
        let account = auth::optional_user(req).map(Owner::account);
        let claim = req.header("x-case-claim").map(Owner::claim);
        let scope = if claim.is_some() {
            Some(self.check_wrong(req).await?)
        } else {
            None
        };
        let case = match self.load_case(id).await {
            Ok((case, _)) => Some(case),
            Err(p) if p.code == "not-found" => None,
            Err(p) => return Err(p),
        };
        let mine = case.filter(|c| {
            [&account, &claim]
                .into_iter()
                .flatten()
                .any(|owner| owner.proves(c))
        });
        match (mine, scope) {
            (Some(case), _) => Ok(case),
            (None, Some(scope)) => Err(self.wrong(&scope).await),
            (None, None) => Err(not_found()),
        }
    }

    async fn lookup(&self, req: &Request) -> HttpResult {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Body {
            protocol: String,
        }
        let code = req
            .header("x-case-claim")
            .ok_or_else(|| invalid("x-case-claim", "Informe o código de acompanhamento."))?;
        let scope = self.check_wrong(req).await?;
        let body: Body = req.json()?;
        let protocol: String = body
            .protocol
            .chars()
            .filter(|c| !c.is_whitespace())
            .take(40)
            .collect();
        let found = self
            .store
            .load::<Value>(&protocol_pk(&protocol), META)
            .await?;
        let case = match found.as_ref().and_then(|(v, _)| v["case_id"].as_str()) {
            Some(id) => self.load_case(id).await.ok().map(|(c, _)| c),
            None => None,
        };
        match case.filter(|c| Owner::claim(code).proves(c)) {
            Some(case) => Ok(Response::ok(&self.view(&case, None).await?)),
            None => Err(self.wrong(&scope).await),
        }
    }

    async fn my_cases(&self, req: &Request) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        let order = req.query_text("order_id", 60)?;
        let status = req.query_enum("status", &STATUSES)?;
        let scope = format!(
            "{account}:cases:{}:{}",
            order.unwrap_or("*"),
            status.unwrap_or("*")
        );
        let mut after = req
            .query("cursor")
            .map(|c| self.cursors.decode(&scope, c))
            .transpose()?;
        let mut items: Vec<Value> = Vec::new();
        let mut last = None;
        'pages: loop {
            let page = self
                .store
                .query(
                    Query::prefix(format!("CACC#{account}"), "")
                        .limit(PAGE * 2)
                        .after(after)
                        .desc(),
                )
                .await?;
            for item in &page.items {
                let entry: IndexEntry = item.parse()?;
                if order.is_some_and(|o| entry.order_id.as_deref() != Some(o))
                    || status.is_some_and(|s| entry.status.as_str() != s)
                {
                    continue;
                }
                if items.len() == PAGE {
                    // Há mais um: a próxima página começa depois do último enviado.
                    break 'pages;
                }
                last = Some(item.sk.clone());
                items.push(entry.summary());
            }
            let Some(next) = page.last else {
                last = None;
                break;
            };
            after = Some(next);
        }
        let next_cursor = last.map(|sk| self.cursors.encode(&scope, &sk));
        Ok(Response::ok(&Page { items, next_cursor }))
    }

    async fn send(&self, req: &Request, id: &str) -> HttpResult {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Body {
            text: String,
        }
        let case = self.owned_case(req, id).await?;
        let body: Body = req.json()?;
        if body.text.chars().count() > 2_000 {
            return Err(invalid("text", "A mensagem tem de 1 a 2.000 caracteres."));
        }
        let text = clean(&body.text, 2_000)
            .ok_or_else(|| invalid("text", "A mensagem tem de 1 a 2.000 caracteres."))?;
        let store = StoreIdempotency(Arc::clone(&self.store));
        let scope = format!("case:{id}");
        idempotency::run(&store, req, &scope, self.clock.epoch(), || async {
            let message = CaseMessage {
                id: saci_ids::Id::new("msg").to_string(),
                author: Author::Customer,
                author_name: None,
                text,
                created_at: rfc3339(self.clock.now()),
                config_version: None,
                context_version: None,
                model: None,
            };
            self.change(&case.id, |d| {
                if d.case.status == Status::Resolved {
                    return Err(problem("case-closed"));
                }
                d.also(WriteOp::create(message.item(&d.case.id)?));
                if d.case.status == Status::WaitingCustomer {
                    d.go(Status::InService, Author::Customer, "Respondeu à equipe.")?;
                }
                Ok(())
            })
            .await?;
            Ok(Response::json(201, &message.public()))
        })
        .await
    }

    /// A ficha (`Case` do contrato). Nunca leva a conta, o resumo do código nem
    /// o prazo interno.
    pub(crate) async fn view(
        &self,
        case: &CaseRecord,
        after: Option<&str>,
    ) -> Result<Value, Problem> {
        let rules = self.rules_of(case);
        let timeline: Vec<TimelineEvent> = self.timeline(&case.id).await?;
        let messages: Vec<Value> = self
            .messages_of(&case.id, after)
            .await?
            .iter()
            .map(CaseMessage::public)
            .collect();
        let offers: Vec<Value> = visible_offers(case).iter().map(Offer::public).collect();
        let mut v = json!({
            "id": case.id, "protocol": case.protocol, "kind": case.kind, "status": case.status,
            "handled_by": case.handled_by, "items": case.items, "evidence": case.evidence,
            "steps": case.steps, "max_steps": rules.max_steps, "opened_at": case.opened_at,
            "updated_at": case.updated_at, "due_at": case.due_at, "solutions": offers,
            "receipts": case.receipts, "timeline": timeline, "messages": messages,
            "rules_version": case.rules_version,
        });
        for (key, value) in [
            ("order_id", &case.order_id),
            ("order_number", &case.order_number),
            ("sale_id", &case.sale_id),
            ("storefront_id", &case.storefront_id),
            ("storefront_name", &case.storefront_name),
            ("description", &case.description),
            ("resolved_at", &case.resolved_at),
            ("context_version", &case.context_version),
            ("conversation_id", &case.conversation_id),
        ] {
            if let Some(value) = value {
                v[key] = json!(value);
            }
        }
        if let Some(reason) = case.reason {
            v["reason"] = json!(reason);
        }
        if let Some(at) = case.resolved_at.as_deref() {
            let until = super::intake::epoch(at) + u64::from(rules.reopen_days) * 86_400;
            v["reopen_until"] = json!(saci_commerce_kit::clock::rfc3339_epoch(until));
        }
        if let Some(s) = &case.solution {
            let mut done = json!({
                "id": s.offer.id, "version": s.offer.version, "type": s.offer.kind,
                "title": s.offer.title, "accepted_at": s.accepted_at,
            });
            if let Some(amount) = &s.offer.amount {
                done["amount"] = json!(amount);
            }
            if let Some(at) = &s.completed_at {
                done["completed_at"] = json!(at);
            }
            v["solution"] = done;
            if s.offer.kind == SolutionType::ReturnRefund && s.executed {
                v["return"] = if s.completed_at.is_some() {
                    json!({ "status": "closed" })
                } else {
                    self.return_view(case).await
                };
            }
        }
        if let Some(human) = self.human_view(case).await? {
            v["human"] = human;
        }
        Ok(v)
    }

    /// A devolução como está no `orders`, com a etiqueta em endereço novo.
    async fn return_view(&self, case: &CaseRecord) -> Value {
        let mut out = json!({ "status": "awaiting_post" });
        if let Some(at) = &case.remind_post_at {
            out["post_by"] = json!(at);
        }
        let order = match self.order_of(case).await {
            Ok(order) => order,
            Err(p) => {
                tracing::warn!(case = %case.id, code = %p.code, "devolução sem resposta do orders");
                return out;
            }
        };
        let current = order
            .sales
            .into_iter()
            .filter(|s| Some(&s.sale_id) == case.sale_id.as_ref())
            .find_map(|s| s.current_return);
        if let Some(r) = current.filter(|r| r.status != "disputed") {
            out = json!({ "status": r.status });
            for (key, value) in [
                ("post_by", r.post_by),
                ("tracking_code", r.tracking_code),
                ("label_url", r.label_url),
            ] {
                if let Some(value) = value {
                    out[key] = json!(value);
                }
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "routes_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "security_tests.rs"]
mod security_tests;
