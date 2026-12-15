//! Ponte opcional com o servidor de desenvolvimento do `saci-assistant`, a
//! Caipora (`SACI_DEV_ASSISTANT_URL=http://localhost:8791`, história 07).
//!
//! Sem a variável, nada muda: `/v1/assistant` não responde (a interface usa o
//! mock) e o alvo interno `assistant` é o sandbox. Com ela:
//!
//! | O quê | Como |
//! | --- | --- |
//! | `/v1/assistant/*` | Repassado ao `saci-assistant-dev` **em fluxo**: cada pedaço do SSE segue para o cliente assim que chega, sem esperar o fim. A conta conferida aqui vai em `x-saci-dev-account`, e o pedido de um acesso de visitante conferido, em `x-saci-dev-guest-order` |
//! | Alvo interno `assistant` | `case_messages` (as mensagens de um atendimento, história 09) vai para lá; `handoff_details` continua no sandbox: a Caipora não implementa a operação (P-48 da história 08) |
//! | `catalog` (`public_listings`, `listing_details`, `search_internal`), `orders` (`purchase_signals`, `create_customization`, `support_orders`), `customers` (`favorite_ids`, `personalization`), `media` (envio e conferência da imagem de personalização, história 08, e das fotos do atendimento, história 09), `support` (`open_case`, `evaluate`, `request_human`, `case_context`) | O assistant chama `POST /internal/{alvo}` daqui (só de `127.0.0.1`) |
//! | Eventos que o assistant assina | [`AssistantEvents`] entrega em `POST /dev/events` de lá |
//! | `assistant.*` | O assistant os entrega em `POST /dev/events` daqui |

use std::convert::Infallible;

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use saci_commerce_kit::events::{ConsumeError, Consumer, Event};
use saci_commerce_kit::http::Request;
use saci_commerce_kit::internal::InternalHandler;
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::Value;
use tokio::net::TcpStream;

use crate::identity_bridge::Bridge;

/// Corpo de resposta do servidor: inteiro (`Full`) ou em fluxo (repasse).
pub(crate) type Body = BoxBody<Bytes, hyper::Error>;

/// Corpo inteiro.
pub(crate) fn full(bytes: Vec<u8>) -> Body {
    Full::new(Bytes::from(bytes))
        .map_err(|never: Infallible| match never {})
        .boxed()
}

/// A ponte: o endereço de lá e a ponte genérica (alvo interno e eventos).
#[derive(Debug, Clone)]
pub(crate) struct AssistantBridge {
    host: String,
    /// Chamadas internas e eventos.
    pub bridge: Bridge,
}

/// Lê `SACI_DEV_ASSISTANT_URL`. Ausente: sem ponte.
pub(crate) fn from_env() -> Result<Option<AssistantBridge>, String> {
    let Some(bridge) = Bridge::from_var("SACI_DEV_ASSISTANT_URL", true)? else {
        return Ok(None);
    };
    Ok(Some(AssistantBridge {
        host: bridge.host().to_owned(),
        bridge,
    }))
}

/// Os alvos internos que o `saci-assistant-dev` pode chamar aqui.
#[must_use]
pub(crate) fn serves(target: &str) -> bool {
    matches!(
        target,
        "catalog" | "orders" | "customers" | "media" | "support"
    )
}

/// `search_internal` é do catálogo no contrato, mas mora na função da busca
/// (alvo `search`, que tem a projeção).
#[must_use]
pub(crate) fn internal_target<'a>(target: &'a str, op: &str) -> &'a str {
    if target == "catalog" && op == "search_internal" {
        "search"
    } else {
        target
    }
}

impl AssistantBridge {
    /// Repassa o pedido (já autenticado aqui) e devolve a resposta **sem
    /// bufferizar o corpo**: o `Incoming` de lá vira o corpo daqui.
    pub(crate) async fn forward(&self, req: &Request) -> Result<hyper::Response<Body>, String> {
        let stream = TcpStream::connect(&*self.bridge.addrs()?).await.map_err(|e| {
            format!(
                "saci-assistant-dev não responde em {}: {e} (suba-o antes: `task dev` no saci-assistant)",
                self.host
            )
        })?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                tracing::debug!(error = %e, "conexão com o saci-assistant-dev encerrada");
            }
        });
        let target = if req.query.is_empty() {
            req.path.clone()
        } else {
            format!(
                "{}?{}",
                req.path,
                req.query
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("&")
            )
        };
        let mut builder = hyper::Request::builder()
            .method(req.method.as_str())
            .uri(target)
            .header("host", &self.host);
        for (k, v) in &req.headers {
            // Nunca repassa o que diria quem é a conta: isso é conferido aqui.
            if !matches!(
                k.as_str(),
                "host" | "connection" | "content-length" | "transfer-encoding"
            ) && !k.starts_with("x-saci-dev-")
            {
                builder = builder.header(k, v);
            }
        }
        if let Some(account) = req.auth.as_ref().and_then(|a| a.account_id.as_deref()) {
            builder = builder.header("x-saci-dev-account", account);
        }
        if let Some(order) = req.auth.as_ref().and_then(|a| a.order_id.as_deref()) {
            builder = builder.header("x-saci-dev-guest-order", order);
        }
        let upstream = builder
            .body(Full::new(Bytes::from(req.body.clone())))
            .map_err(|e| e.to_string())?;
        let response = sender
            .send_request(upstream)
            .await
            .map_err(|e| e.to_string())?;
        Ok(response.map(BodyExt::boxed))
    }
}

/// O alvo interno `assistant` com a ponte ligada: o que a Caipora de verdade
/// atende vai para ela; o resto fica no sandbox.
#[derive(Debug)]
pub(crate) struct AssistantTarget {
    /// A Caipora.
    pub caipora: std::sync::Arc<dyn InternalHandler>,
    /// O sandbox.
    pub sandbox: std::sync::Arc<dyn InternalHandler>,
}

impl InternalHandler for AssistantTarget {
    fn call<'a>(&'a self, op: &'a str, payload: Value) -> BoxFut<'a, Result<Value, Problem>> {
        if op == "case_messages" {
            self.caipora.call(op, payload)
        } else {
            self.sandbox.call(op, payload)
        }
    }
}

/// Leva ao `saci-assistant-dev` os eventos que ele assina na nuvem.
#[derive(Debug, Clone)]
pub(crate) struct AssistantEvents(pub Bridge);

impl Consumer for AssistantEvents {
    fn name(&self) -> &'static str {
        "dev-assistant-bridge"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &[
            "catalog.listing.published.v1",
            "catalog.listing.updated.v1",
            "catalog.listing.paused.v1",
            "catalog.listing.withdrawn.v1",
            "catalog.stock.changed.v1",
            "checkout.order.confirmed.v1",
            // Exclusão de conta (história 40).
            "identity.privacy.execute.v1",
        ]
    }

    fn handle<'a>(&'a self, event: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            let body =
                serde_json::to_vec(event).map_err(|e| ConsumeError::Malformed(e.to_string()))?;
            match self.0.post_json("/dev/events", &body).await {
                Ok(status) if status < 300 => Ok(()),
                Ok(status) => Err(ConsumeError::Retry(format!(
                    "saci-assistant-dev respondeu {status}"
                ))),
                Err(e) => Err(ConsumeError::Retry(e)),
            }
        })
    }
}
