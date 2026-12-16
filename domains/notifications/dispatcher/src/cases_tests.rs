//! Avisos do atendimento (tarefa 26).

use std::sync::Arc;

use saci_commerce_kit::events::event;
use saci_commerce_kit::internal::{InternalHandler, LocalInternal, reply};
use saci_commerce_kit::problem::not_found;
use saci_commerce_kit::{BoxFut, Problem};
use serde_json::{Value, json};

use super::{brl, texts};
use crate::customization_tests::{BUYER, CLERK, OWNER, Queue, STF, Sellers, dispatcher, who};
use crate::{Dispatcher, Push};

#[derive(Debug)]
struct Support(Value);

impl InternalHandler for Support {
    fn call<'a>(&'a self, op: &'a str, body: Value) -> BoxFut<'a, Result<Value, Problem>> {
        Box::pin(async move {
            if op != "case_parties" || body["case_id"] != "cas_01JF2K" {
                return Err(not_found());
            }
            reply(&self.0)
        })
    }
}

fn parties() -> Value {
    json!({ "case_id": "cas_01JF2K", "protocol": "20261215-48271936", "kind": "complaint",
        "reason": "not_as_described", "account_id": BUYER, "storefront_id": STF,
        "sale_number": "48301-1", "first_name": "Marina",
        "amount": { "amount": 13_800, "currency": "BRL" }, "photo_count": 1,
        "due_at": "2026-12-22T13:00:00Z" })
}

async fn run(kind: &str, data: &Value, parties: Value) -> Result<Vec<Push>, String> {
    let queue = Arc::new(Queue::default());
    let (inner, _) = dispatcher(queue.clone()).await?;
    let local = Arc::new(LocalInternal::new());
    local.register("sellers", Arc::new(Sellers));
    local.register("support", Arc::new(Support(parties)));
    let d = Dispatcher {
        internal: local,
        ..inner
    };
    let e = event("support", kind, "cas_01JF2K", data).map_err(|p| p.code)?;
    d.dispatch(&e).await.map_err(|p| p.code)?;
    Ok(queue.0.lock().map_err(|e| e.to_string())?.clone())
}

async fn updated(change: &str, parties: Value) -> Result<Vec<Push>, String> {
    let data = json!({ "case_id": "cas_01JF2K", "change": change });
    run("support.case.updated.v1", &data, parties).await
}

#[test]
fn textos_validos() {
    let t = texts();
    let all = t
        .resolved
        .values()
        .chain(t.updated.values())
        .chain([&t.complaint, &t.due_soon]);
    for s in all.flat_map(|t| [&t.title, &t.body]) {
        assert!(!s.contains('!'), "exclamação: {s}");
        assert!(s.chars().all(|c| (c as u32) < 0x2000), "símbolo: {s}");
        assert!(s.chars().count() <= 130, "longo demais: {s}");
    }
    for outcome in [
        "cancelled",
        "refunded",
        "partially_refunded",
        "replaced",
        "answered",
    ] {
        assert!(t.resolved.contains_key(outcome), "{outcome}");
    }
    for change in [
        "solution_ready",
        "execution_failed",
        "deadline_missed",
        "return_post_reminder",
    ] {
        assert!(t.updated.contains_key(change), "{change}");
    }
    for reason in [
        "changed_mind",
        "not_as_described",
        "defective",
        "not_received",
        "missing_item",
        "wrong_charge",
        "other",
    ] {
        assert!(t.reasons.contains_key(reason), "{reason}");
    }
}

#[test]
fn valores_por_extenso() {
    for (cents, text) in [
        (0, "R$ 0,00"),
        (5, "R$ 0,05"),
        (13_800, "R$ 138,00"),
        (100_000, "R$ 1.000,00"),
        (123_456_789, "R$ 1.234.567,89"),
    ] {
        assert_eq!(brl(cents), text);
    }
}

#[tokio::test]
async fn reclamacao_avisa_so_a_vitrine_com_motivo_valor_e_fotos() -> Result<(), String> {
    let p = updated("complaint_registered", parties()).await?;
    assert_eq!(who(&p), [OWNER, CLERK]);
    assert_eq!(p[0].title, "Reclamação na venda 48301-1");
    assert_eq!(
        p[0].body,
        "Marina: peça diferente do anúncio. Valor: R$ 138,00. 1 foto. Para contestar, fale com a equipe em até 5 dias úteis."
    );
    assert!(
        !p[0].body.contains("20261215"),
        "o protocolo é de quem comprou"
    );
    // Sem conta, valor nem foto: o aviso sai com o que existe.
    let mut bare = parties();
    for key in ["account_id", "first_name", "amount", "reason"] {
        bare.as_object_mut().ok_or("obj")?.remove(key);
    }
    bare["photo_count"] = json!(0);
    let p = updated("complaint_registered", bare).await?;
    assert_eq!(
        p[0].body,
        "Cliente: outro motivo. Para contestar, fale com a equipe em até 5 dias úteis."
    );
    Ok(())
}

#[tokio::test]
async fn mudancas_avisam_so_quem_abriu() -> Result<(), String> {
    for (change, title) in [
        ("solution_ready", "Há uma solução para você"),
        ("execution_failed", "Uma pessoa da equipe assumiu"),
        ("deadline_missed", "A sua resposta atrasou"),
        ("return_post_reminder", "Falta postar a devolução"),
    ] {
        let p = updated(change, parties()).await?;
        assert_eq!(who(&p), [BUYER], "{change}");
        assert_eq!(p[0].title, title);
        assert_eq!(p[0].link, "saci://perfil/atendimentos/cas_01JF2K");
    }
    let p = updated("execution_failed", parties()).await?;
    assert!(p[0].body.ends_with("até 22 de dezembro, às 10h."));
    Ok(())
}

#[tokio::test]
async fn encerramento_diz_o_desfecho() -> Result<(), String> {
    let data =
        json!({ "case_id": "cas_01JF2K", "kind": "complaint", "outcome": "partially_refunded" });
    let p = run("support.case.resolved.v1", &data, parties()).await?;
    assert_eq!(who(&p), [BUYER]);
    assert_eq!(p[0].title, "Reembolso parcial feito");
    assert!(p[0].body.contains("20261215-48271936"));
    Ok(())
}

#[tokio::test]
async fn sem_conta_ou_mudanca_nova_nao_gera_aviso_nem_erro() -> Result<(), String> {
    let mut guest = parties();
    guest.as_object_mut().ok_or("obj")?.remove("account_id");
    assert_eq!(updated("solution_ready", guest.clone()).await?, []);
    let data = json!({ "case_id": "cas_01JF2K", "kind": "withdrawal", "outcome": "refunded" });
    assert_eq!(run("support.case.resolved.v1", &data, guest).await?, []);
    assert_eq!(updated("novidade", parties()).await?, []);
    Ok(())
}

#[tokio::test]
async fn envio_perto_do_prazo_avisa_a_vitrine() -> Result<(), String> {
    let data = json!({ "sale_id": "sal_1", "order_id": "ord_1", "storefront_id": STF,
        "ship_by": "2026-12-16T20:59:00Z" });
    let p = run("orders.sale.due_soon.v1", &data, Value::Null).await?;
    assert_eq!(who(&p), [OWNER, CLERK]);
    assert_eq!(
        p[0].body,
        "Uma venda sua precisa ser postada até 16 de dezembro, às 17h59."
    );
    Ok(())
}
