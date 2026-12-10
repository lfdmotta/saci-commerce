//! `customers-api`: quem compra (proposta 5.2; contrato `saci-contracts/http/customers.yaml`).
//!
//! | Rota | Acesso |
//! | --- | --- |
//! | `GET /v1/customers/me` | `USER` |
//! | `PATCH /v1/customers/me` | `USER`; `USER+` quando muda o contato |
//! | `PUT /v1/customers/me/address` | `USER` (avisa no contato) |
//! | `GET /v1/customers/me/favorites` | `USER` |
//! | `PUT`/`DELETE /v1/customers/me/favorites/{listing_id}` | `USER` |
//! | `POST /v1/customers/newsletter-subscriptions` | `PUB-L` |
//!
//! Operações internas (função `customers-internal`), só para o `assistant`
//! (história 07): `favorite_ids` (só os ids, mais recentes primeiro) e
//! `personalization` (a Caipora pode usar o histórico de compras e os
//! favoritos; padrão ligado).
//!
//! Com o cofre de dados pessoais (D9, seção 9.3), o CPF, o nome de registro,
//! o contato e o endereço vivem no `saci-identity`. Este serviço guarda só o
//! nome preferido, a **referência** do endereço (`addr_`) e os favoritos, e
//! monta o perfil pedindo o resto ao cofre (chamadas internas a `identity`).
//!
//! Tabela `saci-<env>-customers`:
//!
//! | `pk` | `sk` | Documento |
//! | --- | --- | --- |
//! | `ACC#<conta>` | `PROFILE` | nome preferido, referência do endereço, personalização, criação |
//! | `ACC#<conta>` | `FAV#<anúncio>` | favorito, com a data |
//! | `NEWS#<digital do e-mail>` | `META` | inscrição nas novidades (dois passos) |

pub mod export;

use std::sync::Arc;

use saci_commerce_kit::auth;
use saci_commerce_kit::clock::Clock;
use saci_commerce_kit::cursor::{CursorSigner, hmac_sha256};
use saci_commerce_kit::events::{ConsumeError, Consumer, Event, data};
use saci_commerce_kit::http::{self, HttpResult, HttpService, Request, Response};
use saci_commerce_kit::internal::{self, InternalClient, InternalHandler, reply, unknown_op};
use saci_commerce_kit::limits;
use saci_commerce_kit::problem::{invalid, not_found};
use saci_commerce_kit::store::{DocumentStore, Item, StoreExt, WriteOp};
use saci_commerce_kit::types::{Page, ShippingAddress};
use saci_commerce_kit::{BoxFut, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Favoritos por página.
const PAGE: usize = 24;

/// Dependências do serviço.
#[derive(Debug, Clone)]
pub struct Customers {
    /// Tabela.
    pub store: Arc<dyn DocumentStore>,
    /// Chamadas a `identity` (cofre) e `catalog`.
    pub internal: Arc<dyn InternalClient>,
    /// Relógio.
    pub clock: Arc<dyn Clock>,
    /// Cursores (e a chave da digital do e-mail).
    pub cursors: CursorSigner,
    /// Chave da digital do e-mail das novidades.
    pub hash_key: Vec<u8>,
}

/// O que fica guardado da pessoa.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileRecord {
    /// Nome preferido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_name: Option<String>,
    /// Endereço de entrega no cofre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address_ref: Option<String>,
    /// A Caipora pode usar o histórico de compras e os favoritos (história 07).
    #[serde(default = "enabled")]
    pub personalization: bool,
    /// Criação.
    pub created_at: String,
}

const fn enabled() -> bool {
    true
}

impl Default for ProfileRecord {
    fn default() -> Self {
        Self {
            preferred_name: None,
            address_ref: None,
            personalization: true,
            created_at: String::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Patch {
    #[serde(default, deserialize_with = "double")]
    preferred_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "double")]
    email: Option<Option<String>>,
    #[serde(default, deserialize_with = "double")]
    phone: Option<Option<String>>,
    #[serde(default)]
    personalization: Option<bool>,
}

fn double<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

fn pk(account: &str) -> String {
    format!("ACC#{account}")
}

impl HttpService for Customers {
    fn handle(&self, req: Request) -> BoxFut<'_, Response> {
        Box::pin(async move {
            let id = req.request_id.clone();
            http::finish(self.route(&req).await, &id)
        })
    }
}

impl Customers {
    async fn route(&self, req: &Request) -> HttpResult {
        match (req.method.as_str(), req.segments().as_slice()) {
            ("GET", ["v1", "customers", "me"]) => self.me(req).await,
            ("PATCH", ["v1", "customers", "me"]) => self.patch(req).await,
            ("PUT", ["v1", "customers", "me", "address"]) => self.put_address(req).await,
            ("GET", ["v1", "customers", "me", "favorites"]) => self.favorites(req).await,
            ("PUT", ["v1", "customers", "me", "favorites", id]) => {
                self.favorite(req, id, true).await
            }
            ("DELETE", ["v1", "customers", "me", "favorites", id]) => {
                self.favorite(req, id, false).await
            }
            ("POST", ["v1", "customers", "newsletter-subscriptions"]) => self.newsletter(req).await,
            _ => Err(not_found()),
        }
    }

    /// O perfil guardado (criado na primeira leitura, se o evento ainda não chegou).
    async fn record(&self, account: &str) -> Result<ProfileRecord, Problem> {
        if let Some((r, _)) = self
            .store
            .load::<ProfileRecord>(&pk(account), "PROFILE")
            .await?
        {
            return Ok(r);
        }
        // O cofre pode já ter um endereço da conta (ex.: cadastro no fim da compra).
        let default: Value = internal::call(
            self.internal.as_ref(),
            "identity",
            "default_address",
            &json!({ "account_id": account }),
        )
        .await
        .unwrap_or_default();
        let record = ProfileRecord {
            created_at: self.clock.rfc3339(),
            address_ref: default["ref"].as_str().map(str::to_owned),
            ..ProfileRecord::default()
        };
        let _ = self
            .store
            .write(vec![WriteOp::create(Item::new(
                pk(account),
                "PROFILE",
                &record,
            )?)])
            .await;
        Ok(record)
    }

    async fn profile(&self, account: &str) -> Result<Value, Problem> {
        let record = self.record(account).await?;
        let mut identity: Value = internal::call(
            self.internal.as_ref(),
            "identity",
            "account_profile",
            &json!({ "account_id": account }),
        )
        .await?;
        let mut out = json!({
            "id": account,
            "identity_status": identity.get("identity_status").cloned().unwrap_or_else(|| json!("unverified")),
            "created_at": identity.get("created_at").cloned().unwrap_or_else(|| json!(record.created_at)),
        });
        // O CPF é opcional (#27): só vem quando a conta tem.
        for field in [
            "cpf_masked",
            "email",
            "email_verified",
            "phone",
            "phone_verified",
            "pending_contact",
        ] {
            if let Some(v) = identity
                .get_mut(field)
                .map(Value::take)
                .filter(|v| !v.is_null())
            {
                out[field] = v;
            }
        }
        if let Some(name) = identity.get("name").filter(|v| !v.is_null()) {
            out["official_name"] = name.clone();
        }
        out["personalization"] = json!(record.personalization);
        if let Some(p) = record
            .preferred_name
            .or_else(|| identity["preferred_name"].as_str().map(str::to_owned))
        {
            out["preferred_name"] = json!(p);
        }
        if let Some(reference) = record.address_ref {
            let opened: Value = internal::call(
                self.internal.as_ref(),
                "identity",
                "open_address",
                &json!({ "ref": reference, "purpose": "delivery", "account_id": account }),
            )
            .await?;
            out["address"] = opened["address"].clone();
        }
        Ok(out)
    }

    async fn me(&self, req: &Request) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        Ok(Response::ok(&self.profile(&account).await?))
    }

    async fn patch(&self, req: &Request) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        let patch: Patch = req.json()?;
        if patch.email.is_some() || patch.phone.is_some() {
            // S-12: trocar o contato exige senha recente; a troca só vale depois
            // de confirmada no destino novo, com aviso no antigo (no cofre).
            auth::recent_user(req, self.clock.epoch())?;
            if let Some(Some(email)) = &patch.email
                && (email.len() > 254
                    || !email.contains('@')
                    || email.split('@').nth(1).is_none_or(|d| !d.contains('.')))
            {
                return Err(invalid("email", "Confira o e-mail."));
            }
            // Só o formato (E.164, ou o brasileiro antigo sem DDI): o DDI na lista
            // aceita é conferido pelo cofre (`phone-country-not-supported`).
            if let Some(Some(phone)) = &patch.phone
                && saci_commerce_kit::text::normalize_phone(phone).is_none()
            {
                return Err(invalid("phone", "Confira o celular, com o DDD."));
            }
            // Só os campos que vieram: no cofre, `null` tira o contato e ausente
            // mantém. Mandar `"phone": null` quando só o e-mail mudou apagaria o
            // celular.
            let mut change = json!({ "account_id": account });
            if let Some(email) = &patch.email {
                change["email"] = json!(email);
            }
            if let Some(phone) = &patch.phone {
                change["phone"] = json!(phone);
            }
            let _: Value = internal::call(
                self.internal.as_ref(),
                "identity",
                "request_contact_change",
                &change,
            )
            .await?;
        }
        if patch.preferred_name.is_some() || patch.personalization.is_some() {
            let mut record = self.record(&account).await?;
            if let Some(name) = patch.preferred_name {
                let name = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
                if name.as_ref().is_some_and(|n| n.chars().count() > 60) {
                    return Err(invalid("preferred_name", "Use até 60 caracteres."));
                }
                record.preferred_name = name;
            }
            if let Some(on) = patch.personalization {
                record.personalization = on;
            }
            self.store
                .write(vec![WriteOp::put(Item::new(
                    pk(&account),
                    "PROFILE",
                    &record,
                )?)])
                .await?;
        }
        Ok(Response::ok(&self.profile(&account).await?))
    }

    async fn put_address(&self, req: &Request) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        let address: ShippingAddress = req.json()?;
        if let Err((field, message)) = address.validate() {
            return Err(invalid(field, message));
        }
        #[derive(Deserialize)]
        struct Ref {
            #[serde(rename = "ref")]
            reference: String,
        }
        let saved: Ref = internal::call(
            self.internal.as_ref(),
            "identity",
            "put_address",
            &json!({ "owner_account_id": account, "purpose": "delivery", "address": address }),
        )
        .await?;
        let mut record = self.record(&account).await?;
        record.address_ref = Some(saved.reference);
        self.store
            .write(vec![WriteOp::put(Item::new(
                pk(&account),
                "PROFILE",
                &record,
            )?)])
            .await?;
        // Aviso no contato cadastrado: endereço trocado é sinal comum de conta tomada.
        let _: Value = internal::call(
            self.internal.as_ref(),
            "identity",
            "notify",
            &json!({ "account_id": account, "template": "address-changed" }),
        )
        .await?;
        Ok(Response::ok(&address))
    }

    async fn favorites(&self, req: &Request) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        let scope = format!("{account}:favorites");
        let after = req
            .query("cursor")
            .map(|c| self.cursors.decode(&scope, c))
            .transpose()?;
        let page = self
            .store
            .query(
                saci_commerce_kit::store::Query::prefix(pk(&account), "FAV#")
                    .limit(PAGE)
                    .after(after),
            )
            .await?;
        let ids: Vec<String> = page
            .items
            .iter()
            .map(|i| i.sk.trim_start_matches("FAV#").to_owned())
            .collect();
        #[derive(Deserialize)]
        struct Listings {
            items: Vec<Value>,
        }
        let listings: Listings = if ids.is_empty() {
            Listings { items: Vec::new() }
        } else {
            internal::call(
                self.internal.as_ref(),
                "catalog",
                "public_listings",
                &json!({ "ids": ids }),
            )
            .await?
        };
        let next_cursor = page.last.map(|last| self.cursors.encode(&scope, &last));
        Ok(Response::ok(&Page {
            items: listings.items,
            next_cursor,
        }))
    }

    async fn favorite(&self, req: &Request, listing_id: &str, add: bool) -> HttpResult {
        let account = auth::user(req)?.to_owned();
        let sk = format!("FAV#{listing_id}");
        if !add {
            if self.store.get(&pk(&account), &sk).await?.is_none() {
                return Err(not_found());
            }
            self.store
                .write(vec![WriteOp::delete(pk(&account), sk)])
                .await?;
            return Ok(Response::no_content());
        }
        #[derive(Deserialize)]
        struct Listings {
            items: Vec<Value>,
        }
        let found: Listings = internal::call(
            self.internal.as_ref(),
            "catalog",
            "public_listings",
            &json!({ "ids": [listing_id] }),
        )
        .await?;
        if found.items.is_empty() {
            return Err(not_found());
        }
        self.store
            .write(vec![WriteOp::put(Item::new(
                pk(&account),
                sk,
                &json!({ "at": self.clock.rfc3339() }),
            )?)])
            .await?;
        Ok(Response::no_content())
    }

    async fn newsletter(&self, req: &Request) -> HttpResult {
        #[derive(Deserialize)]
        struct Body {
            email: String,
        }
        let body: Body = req.json()?;
        let email = body.email.trim().to_lowercase();
        if email.len() > 254
            || !email.contains('@')
            || email.split('@').nth(1).is_none_or(|d| !d.contains('.'))
        {
            return Err(invalid("email", "Confira o e-mail."));
        }
        let ip = req.source_ip.clone().unwrap_or_else(|| "?".into());
        limits::hit(
            self.store.as_ref(),
            &format!("{ip}:newsletter"),
            3_600,
            10,
            self.clock.epoch(),
            "rate-limited",
        )
        .await?;
        let digest = hex(&hmac_sha256(&self.hash_key, &[email.as_bytes()]));
        let key = format!("NEWS#{digest}");
        if self.store.get(&key, "META").await?.is_none() {
            let token = saci_ids::Id::new("nws").to_string();
            self.store
                .write(vec![WriteOp::create(Item::new(
                    key,
                    "META",
                    &json!({ "status": "pending", "token": token, "at": self.clock.rfc3339() }),
                )?)])
                .await
                .ok();
            // Dois passos: o e-mail de confirmação sai pelo cofre (o endereço não fica aqui).
            let _: Value = internal::call(
                self.internal.as_ref(),
                "identity",
                "send_to_address",
                &json!({ "email": email, "template": "newsletter-confirm", "token": token }),
            )
            .await?;
        }
        // Sempre igual: não revela se o e-mail já estava inscrito.
        Ok(Response::json(202, &json!({})))
    }
}

fn hex(bytes: &[u8]) -> String {
    hex::encode(bytes)
}

/// Máximo de favoritos em `favorite_ids`.
const FAVORITE_IDS: usize = 50;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountRef {
    account_id: String,
}

impl Customers {
    /// Os ids dos favoritos da conta, mais recentes primeiro (até 50).
    ///
    /// # Errors
    ///
    /// Falha do banco.
    pub async fn favorite_ids(&self, account: &str) -> Result<Vec<String>, Problem> {
        let mut favs: Vec<(String, String)> = self
            .store
            .query_all(pk(account), "FAV#".into())
            .await?
            .into_iter()
            .map(|i| {
                let at = i.doc["at"].as_str().unwrap_or_default().to_owned();
                (at, i.sk.trim_start_matches("FAV#").to_owned())
            })
            .collect();
        favs.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(favs
            .into_iter()
            .take(FAVORITE_IDS)
            .map(|(_, id)| id)
            .collect())
    }

    /// A conta deixa a Caipora usar o histórico? Sem perfil, sim (padrão).
    ///
    /// # Errors
    ///
    /// Falha do banco.
    pub async fn personalization(&self, account: &str) -> Result<bool, Problem> {
        Ok(self
            .store
            .load::<ProfileRecord>(&pk(account), "PROFILE")
            .await?
            .is_none_or(|(r, _)| r.personalization))
    }
}

impl InternalHandler for Customers {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            let account = || -> Result<String, Problem> {
                serde_json::from_value::<AccountRef>(body.clone())
                    .map(|a| a.account_id)
                    .map_err(|e| invalid("account_id", &format!("Pedido inválido: {e}")))
            };
            match op {
                "favorite_ids" => {
                    reply(&json!({ "listing_ids": self.favorite_ids(&account()?).await? }))
                }
                "personalization" => {
                    reply(&json!({ "enabled": self.personalization(&account()?).await? }))
                }
                _ => Err(unknown_op("customers", op)),
            }
        })
    }
}

/// Cria o perfil quando a conta é verificada (`identity.account.verified.v1`).
#[derive(Debug, Clone)]
pub struct ProfileCreator(pub Customers);

impl Consumer for ProfileCreator {
    fn name(&self) -> &'static str {
        "customers-profile"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &["identity.account.verified.v1"]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Verified {
                account_id: String,
            }
            let e: Verified = data(event)?;
            self.0
                .record(&e.account_id)
                .await
                .map(|_| ())
                .map_err(ConsumeError::from)
        })
    }
}

/// Exclusão de conta (história 40): na execução, saem o perfil (nome preferido
/// e referência do endereço) e os favoritos. O endereço em si é do cofre.
mod privacy {
    use saci_commerce_kit::privacy::{Counts, PrivacyParticipant, PrivacySubject};
    use saci_commerce_kit::store::{DocumentStore, StoreExt, WriteOp};
    use saci_commerce_kit::{BoxFut, Problem};

    use super::Customers;

    impl PrivacyParticipant for Customers {
        fn domain(&self) -> &'static str {
            "customers"
        }

        fn store(&self) -> &dyn DocumentStore {
            self.store.as_ref()
        }

        fn execute<'a>(&'a self, s: &'a PrivacySubject) -> BoxFut<'a, Result<Counts, Problem>> {
            Box::pin(async move {
                let mut counts = Counts::default();
                for item in self
                    .store
                    .query_all(format!("ACC#{}", s.account_id), String::new())
                    .await?
                {
                    self.store
                        .write(vec![WriteOp::delete(item.pk, item.sk)])
                        .await?;
                    counts.erased += 1;
                }
                Ok(counts)
            })
        }
    }
}

#[cfg(test)]
#[path = "personalization_tests.rs"]
mod personalization_tests;
