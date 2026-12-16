//! O atendimento de quem compra: o mini-CRM da história 09.
//!
//! Separado do chamado da vitrine (`tkt_`): a vitrine nunca lê um atendimento.
//! A Caipora conversa, e **o código decide**: solução, valor, prazo e alçada saem
//! das regras versionadas ([`crate::rules`]), e o aceite só vale pela rota do
//! botão.
//!
//! | Módulo | Para |
//! | --- | --- |
//! | [`record`] | O registro, os índices e as chaves |
//! | `draft` | Situações, linha do tempo e a transação única |
//! | `eligibility` | Função pura: relato, venda e regras → soluções |
//! | [`intake`] | Abertura, avaliação, escalada e contexto (`assistant`) |
//! | [`execution`] | Aceite, execução, devolução encerrada e reabertura |
//! | [`receipts`] | Comprovantes e histórico, em JSON ou PDF |
//! | [`messages`] | As mensagens da conversa |
//! | `routes` | As rotas de quem comprou |
//! | `privacy` | Exportação, exclusão de conta e guarda de 5 anos |
//! | [`sweep`] | Prazos, alertas e retomadas |
//!
//! Na mesma tabela dos chamados:
//!
//! | `pk` | `sk` | Documento |
//! | --- | --- | --- |
//! | `CASE#<id>` | `META` | [`record::CaseRecord`] |
//! | `CASE#<id>` | `MSG#<data>#<id>` | [`messages::CaseMessage`], mascarada |
//! | `CASE#<id>` | `EVT#<data>#<seq>-<id>` | linha do tempo, só inclusão |
//! | `CASE#<id>` | `RCP#<n>` | [`receipts::Receipt`], só inclusão |
//! | `CPROTO#<protocolo>` | `META` | atendimento de um protocolo |
//! | `CACC#<conta>`, `CSTF#<vitrine>`, `CORD#<pedido>`, `CMONTH#<aaaa-mm>` | `<data>#<id>` | [`record::IndexEntry`] |
//! | `CMONEY#<resumo de quem comprou>` | `META` | trava do limite de estornos sem devolução |
//! | `CQUEUE#<fila>` | `<prazo>#<id>` | [`record::IndexEntry`] dos que ainda andam |

mod draft;
mod eligibility;
pub mod execution;
pub mod intake;
pub mod messages;
pub(crate) mod privacy;
pub mod receipts;
pub mod record;
mod routes;
pub mod sweep;
#[cfg(test)]
mod testing;

pub use draft::TimelineEvent;
pub use sweep::SWEEP_SECS;
