//! `orders-api`: pedidos e vendas (proposta 5.8, serviço `orders` da 3.1).
//!
//! - **Compras** de quem comprou (com conta ou com guest token), com os
//!   **pacotes por vitrine** (Apêndice B: uma compra de várias vitrines tem um
//!   pacote e um rastreio por vitrine).
//! - **Vendas** de cada vitrine: grupos e contagens do painel, "peça pronta"
//!   (libera etiqueta e endereço) e "postada" (rastreio).
//! - O ciclo avança por eventos: etiqueta comprada, entrega pela transportadora,
//!   repasse feito.
//! - **Pedidos de visitante** passam à conta que provar o contato usado neles
//!   ([`GuestOrderClaim`], #35).
//!
//! - **Atendimento** (história 09): pedidos para a Caipora ([`support_orders`]),
//!   cancelamento, devolução e estorno ([`returns`]), reposição
//!   ([`replacement`]), início da produção e lembrete de envio ([`production`]).
//!
//! Publica `orders.sale.{ready,shipped,delivered,cancelled,due_soon}.v1` e
//! `orders.return.{opened,closed}.v1`.

pub mod api;
pub mod customization;
pub mod customization_api;
pub mod examples;
pub mod export;
pub mod internal;
pub mod model;
pub mod privacy;
pub mod production;
pub mod replacement;
pub mod returns;
pub mod seed;
pub mod support_orders;

pub use api::Orders;
pub use internal::{GuestOrderClaim, SaleProgress};
pub use returns::ReturnProgress;
