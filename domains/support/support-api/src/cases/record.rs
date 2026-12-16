//! O registro do atendimento, os índices e as chaves (S-10).

use saci_commerce_kit::types::Money;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Enums do contrato: o mesmo nome no JSON, nos eventos e nas chaves.
macro_rules! names {
    ($(#[$meta:meta])* $name:ident { $($(#[$item:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$item])* #[serde(rename = $text)] $variant),+
        }

        impl $name {
            /// O nome no contrato.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }
    };
}

names! {
    /// O assunto do atendimento.
    Kind {
        /// Pedido de atendente sem pedido ligado.
        Question = "question",
        /// Antes do envio.
        Cancellation = "cancellation",
        /// Arrependimento.
        Withdrawal = "withdrawal",
        /// Defeito, divergência ou falta.
        Complaint = "complaint",
        /// Cobrança indevida.
        Billing = "billing",
    }
}

names! {
    /// O motivo.
    Reason {
        /// Desistência.
        ChangedMind = "changed_mind",
        /// Veio diferente do anúncio.
        NotAsDescribed = "not_as_described",
        /// Defeito ou quebra.
        Defective = "defective",
        /// Não chegou.
        NotReceived = "not_received",
        /// Faltou peça.
        MissingItem = "missing_item",
        /// Cobrança indevida.
        WrongCharge = "wrong_charge",
        /// Outro.
        Other = "other",
    }
}

names! {
    /// A situação (S-11).
    Status {
        /// Com a Caipora.
        Open = "open",
        /// Solução oferecida.
        Proposed = "proposed",
        /// Solução aceita, em andamento.
        Executing = "executing",
        /// À espera da equipe.
        Escalated = "escalated",
        /// Uma pessoa atende.
        InService = "in_service",
        /// Falta resposta de quem comprou.
        WaitingCustomer = "waiting_customer",
        /// Encerrado.
        Resolved = "resolved",
    }
}

names! {
    /// Quem fez uma mudança.
    Author {
        /// A Caipora.
        Caipora = "caipora",
        /// Quem comprou.
        Customer = "customer",
        /// A equipe.
        Team = "team",
        /// O servidor.
        System = "system",
    }
}

names! {
    /// O tipo de solução (S-6).
    SolutionType {
        /// Cancela a venda e estorna.
        Cancellation = "cancellation",
        /// Devolve a peça e recebe de volta.
        ReturnRefund = "return_refund",
        /// Fica com a peça e recebe parte.
        PartialRefund = "partial_refund",
        /// Estorno sem devolução.
        Refund = "refund",
        /// A vitrine manda outra.
        Replacement = "replacement",
    }
}

names! {
    /// Por que o atendimento foi para a equipe (S-13).
    Trigger {
        /// A pessoa pediu.
        Customer = "customer",
        /// Passou da alçada.
        AboveLimit = "above_limit",
        /// A regra manda a equipe decidir.
        TeamDecides = "team_decides",
        /// A execução falhou.
        ExecutionFailed = "execution_failed",
        /// O modelo falhou duas vezes seguidas.
        ModelFailure = "model_failure",
        /// Cinco etapas sem desfecho.
        MaxSteps = "max_steps",
        /// "Não resolveu".
        NotResolved = "not_resolved",
        /// A Caipora pediu.
        Assistant = "assistant",
    }
}

impl Trigger {
    /// Só uma pessoa decide: a Caipora não oferece mais nada neste atendimento.
    /// Nos outros casos, quem espera ainda pode se resolver com a Caipora (S-14).
    #[must_use]
    pub const fn needs_team(self) -> bool {
        matches!(
            self,
            Self::AboveLimit | Self::TeamDecides | Self::ExecutionFailed | Self::NotResolved
        )
    }
}

names! {
    /// O que um comprovante registra (S-8).
    ReceiptKind {
        /// Cancelamento.
        Cancellation = "cancellation",
        /// Arrependimento.
        Withdrawal = "withdrawal",
        /// Reclamação.
        Complaint = "complaint",
        /// Cobrança indevida.
        Billing = "billing",
        /// Aceite de uma solução.
        Solution = "solution",
    }
}

/// Uma peça do atendimento.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseItem {
    /// Anúncio.
    pub listing_id: String,
    /// Nome da peça na venda.
    pub title: String,
    /// Quantidade.
    pub quantity: u32,
}

/// Uma solução oferecida, com o que a execução precisa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// Id (`sol_`).
    pub id: String,
    /// Muda quando o valor ou as condições mudam.
    pub version: u32,
    /// Tipo.
    #[serde(rename = "type")]
    pub kind: SolutionType,
    /// Título do cartão.
    pub title: String,
    /// Texto do cartão.
    pub description: String,
    /// Valor, quando há.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<Money>,
    /// Meio do estorno.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refund_method: Option<String>,
    /// Prazo, por extenso.
    pub deadline_text: String,
    /// Por que vale.
    pub reason: String,
    /// Regras usadas.
    pub rules_version: String,
    /// Cobrança em dobro: o estorno vai direto ao `payments`, fora do valor da venda.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub duplicate_charge: bool,
}

impl Offer {
    /// Dinheiro de volta com a peça ficando com quem comprou: tem limite por
    /// conta. A cobrança em dobro não conta.
    #[must_use]
    pub const fn money_without_return(&self) -> bool {
        matches!(
            self.kind,
            SolutionType::PartialRefund | SolutionType::Refund
        ) && !self.duplicate_charge
    }

    /// O cartão do contrato.
    #[must_use]
    pub fn public(&self) -> Value {
        let mut v = json!({
            "id": self.id, "version": self.version, "type": self.kind, "title": self.title,
            "description": self.description, "deadline_text": self.deadline_text, "reason": self.reason,
        });
        if let Some(amount) = &self.amount {
            v["amount"] = json!(amount);
        }
        if let Some(method) = &self.refund_method {
            v["refund_method"] = json!(method);
        }
        v
    }

    /// Os mesmos valores e condições (id e versão à parte).
    #[must_use]
    pub fn same_terms(&self, other: &Self) -> bool {
        let strip = |o: &Self| Self {
            id: String::new(),
            version: 0,
            ..o.clone()
        };
        strip(self) == strip(other)
    }
}

/// A solução aceita e o andamento dela.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    /// O cartão, com o texto exato que a pessoa viu.
    #[serde(flatten)]
    pub offer: Offer,
    /// Quando aceitou.
    pub accepted_at: String,
    /// Quando a operação terminou.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// A mesma em toda repetição (`res_`).
    pub resolution_id: String,
    /// O `orders` já fez a parte dele (na devolução, falta a remessa).
    #[serde(default)]
    pub executed: bool,
    /// Tentativas que falharam.
    #[serde(default)]
    pub attempts: u32,
    /// A varredura não tenta antes disto (segundos desde a época).
    #[serde(default)]
    pub retry_at: u64,
}

/// A espera pela equipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Human {
    /// `queue` (equipe no horário) ou `priority`.
    pub mode: String,
    /// O prazo, montado pelo servidor.
    pub message: String,
    /// Quando pediu.
    pub requested_at: String,
    /// Quando a equipe volta (só `priority`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns_at: Option<String>,
    /// O que levou à equipe.
    pub trigger: Trigger,
}

/// Referência a um comprovante.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptRef {
    /// 1, 2...
    pub number: u32,
    /// O que registra.
    pub kind: ReceiptKind,
    /// Emissão.
    pub issued_at: String,
}

/// O atendimento guardado (`CASE#<id>` / `META`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseRecord {
    /// Id (`cas_`).
    pub id: String,
    /// Protocolo.
    pub protocol: String,
    /// Conta de quem pediu. Nunca sai na API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Pedido do acesso de visitante que provou a posse na abertura.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_order_id: Option<String>,
    /// Resumo (hash) do código de acompanhamento. O código nunca é guardado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_hash: Option<String>,
    /// Assunto.
    pub kind: Kind,
    /// Motivo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    /// Situação.
    pub status: Status,
    /// `caipora` ou `team`.
    pub handled_by: String,
    /// Pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// Número do pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_number: Option<String>,
    /// Venda. Ausente quando vale para o pedido inteiro.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sale_id: Option<String>,
    /// Número da venda, para o aviso à vitrine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sale_number: Option<String>,
    /// Vitrine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storefront_id: Option<String>,
    /// Nome da vitrine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storefront_name: Option<String>,
    /// Peças.
    #[serde(default)]
    pub items: Vec<CaseItem>,
    /// Relato, mascarado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Fotos (`upl_`).
    #[serde(default)]
    pub evidence: Vec<String>,
    /// A pessoa não consegue enviar foto.
    #[serde(default)]
    pub photo_unavailable: bool,
    /// Resumo para a equipe, mascarado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Etapas (S-17). Nunca diminui.
    #[serde(default)]
    pub steps: u32,
    /// Abertura.
    pub opened_at: String,
    /// Última mudança.
    pub updated_at: String,
    /// De quando o prazo conta: a abertura ou a última reabertura.
    pub counting_from: String,
    /// Prazo máximo da resposta.
    pub due_at: String,
    /// Prazo interno da equipe. Nunca sai na API.
    pub internal_due_at: String,
    /// Marcas do prazo já avisadas (percentuais; 100 é o vencimento).
    #[serde(default)]
    pub alerted: Vec<u8>,
    /// Encerramento.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    /// Últimas soluções calculadas. Só aparecem em `proposed`.
    #[serde(default)]
    pub offers: Vec<Offer>,
    /// A solução aceita.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution: Option<Accepted>,
    /// Pedido de atendente em aberto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<Human>,
    /// Comprovantes emitidos.
    #[serde(default)]
    pub receipts: Vec<ReceiptRef>,
    /// O que a última reclamação registrada dizia, para não repetir comprovante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered: Option<String>,
    /// Falta reter o repasse (a devolução sem remessa no `orders`).
    #[serde(default)]
    pub hold_pending: bool,
    /// Até quando postar, para o lembrete. Sai quando o lembrete vai.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind_post_at: Option<String>,
    /// Quando a varredura deve olhar de novo (segundos desde a época).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<u64>,
    /// Quantos eventos a linha do tempo tem.
    #[serde(default)]
    pub events: u32,
    /// A última mensagem lida da conversa.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    /// Regras da abertura.
    pub rules_version: String,
    /// Configuração da Caipora na última decisão.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_version: Option<String>,
    /// Diretivas da Caipora na abertura.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_version: Option<String>,
    /// Conversa atual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

impl CaseRecord {
    /// Estorno sem devolução da peça: conta para o limite por conta (S-5).
    #[must_use]
    pub fn money_without_return(&self) -> Option<&str> {
        self.solution
            .as_ref()
            .filter(|s| s.offer.money_without_return())
            .map(|s| s.accepted_at.as_str())
    }

    /// A pessoa espera uma resposta da Saci (o prazo corre).
    #[must_use]
    pub const fn waiting_answer(&self) -> bool {
        matches!(
            self.status,
            Status::Open | Status::Escalated | Status::InService
        )
    }

    /// A fila em que a varredura e o Painel acham o atendimento. Quem pediu uma
    /// pessoa fica na da equipe até o fim, mesmo se seguir com a Caipora.
    #[must_use]
    pub fn queue(&self) -> Option<&'static str> {
        match self.status {
            Status::Resolved => None,
            Status::Executing if self.human.is_none() => Some(queue::EXECUTING),
            Status::Escalated | Status::InService => Some(queue::TEAM),
            _ if self.human.is_some() => Some(queue::TEAM),
            _ => Some(queue::CAIPORA),
        }
    }

    /// As chaves de índice deste registro.
    #[must_use]
    pub fn index_keys(&self) -> Vec<(String, String)> {
        let sk = format!("{}#{}", self.opened_at, self.id);
        let month = self.opened_at.get(..7).unwrap_or_default();
        let mut keys = vec![(format!("CMONTH#{month}"), sk.clone())];
        for (prefix, id) in [
            ("CACC", &self.account_id),
            ("CSTF", &self.storefront_id),
            ("CORD", &self.order_id),
        ] {
            if let Some(id) = id {
                keys.push((format!("{prefix}#{id}"), sk.clone()));
            }
        }
        if let Some(queue) = self.queue() {
            keys.push((queue_pk(queue), format!("{}#{}", self.due_at, self.id)));
        }
        keys
    }

    /// O documento dos índices: o resumo do contrato e o que a varredura filtra.
    #[must_use]
    pub fn index(&self) -> IndexEntry {
        IndexEntry {
            id: self.id.clone(),
            protocol: self.protocol.clone(),
            kind: self.kind,
            reason: self.reason,
            status: self.status,
            order_id: self.order_id.clone(),
            order_number: self.order_number.clone(),
            storefront_id: self.storefront_id.clone(),
            storefront_name: self.storefront_name.clone(),
            title: self.items.first().map(|i| i.title.clone()),
            opened_at: self.opened_at.clone(),
            updated_at: self.updated_at.clone(),
            due_at: self.due_at.clone(),
            human_at: self.human.as_ref().map(|h| h.requested_at.clone()),
            money_at: self.money_without_return().map(str::to_owned),
            sale_id: self.sale_id.clone(),
            solution: self.solution.as_ref().map(|s| s.offer.kind),
            wake_at: self.wake_at,
        }
    }
}

/// O que cada índice guarda.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    /// Atendimento.
    pub id: String,
    /// Protocolo.
    pub protocol: String,
    /// Assunto.
    pub kind: Kind,
    /// Motivo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    /// Situação.
    pub status: Status,
    /// Pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// Número do pedido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_number: Option<String>,
    /// Vitrine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storefront_id: Option<String>,
    /// Nome da vitrine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storefront_name: Option<String>,
    /// A primeira peça.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Abertura.
    pub opened_at: String,
    /// Última mudança.
    pub updated_at: String,
    /// Prazo.
    pub due_at: String,
    /// Quando pediu uma pessoa (posição na fila).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_at: Option<String>,
    /// Quando aceitou um estorno sem devolução (limite por conta).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money_at: Option<String>,
    /// A venda, para achar o que já foi resolvido nela.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sale_id: Option<String>,
    /// A solução aceita.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution: Option<SolutionType>,
    /// Quando a varredura deve olhar de novo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<u64>,
}

impl IndexEntry {
    /// O `CaseSummary` do contrato.
    #[must_use]
    pub fn summary(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            for k in [
                "human_at",
                "money_at",
                "sale_id",
                "solution",
                "storefront_id",
                "wake_at",
            ] {
                o.remove(k);
            }
        }
        v
    }
}

/// Nomes das filas.
pub mod queue {
    /// À espera da equipe.
    pub const TEAM: &str = "equipe";
    /// Com a Caipora.
    pub const CAIPORA: &str = "caipora";
    /// Solução aceita, em andamento.
    pub const EXECUTING: &str = "execucao";
    /// Todas.
    pub const ALL: [&str; 3] = [TEAM, CAIPORA, EXECUTING];
}

/// Ordenação do registro.
pub const META: &str = "META";

/// Partição do atendimento.
#[must_use]
pub fn case_pk(id: &str) -> String {
    format!("CASE#{id}")
}

/// Partição do protocolo.
#[must_use]
pub fn protocol_pk(protocol: &str) -> String {
    format!("CPROTO#{protocol}")
}

/// Partição de uma fila.
#[must_use]
pub fn queue_pk(name: &str) -> String {
    format!("CQUEUE#{name}")
}
