//! Participação dos domínios na **exportação de dados** (história 41).
//!
//! Passadas as 48 h de espera, o `privacy-orchestrator` (saci-identity)
//! publica `identity.privacy.export.v1` com as seções pedidas. Cada domínio
//! que responde por alguma delas implementa [`PrivacyExporter`]; o
//! [`ExportConsumer`] faz o resto:
//!
//! 1. ignora o evento se nenhuma seção é do domínio;
//! 2. deduplica pelo pedido (`EXPSTATE#<pedido>` / `<domínio>`);
//! 3. chama o exportador de cada seção, que lê os documentos da conta e os
//!    escreve no preparo (`staging/<pedido>/<domínio>/…`) pelo
//!    [`SectionWriter`] da `saci-export` (páginas de 1.000, arquivos copiados);
//! 4. publica `<domínio>.privacy.exported.v1` com as contagens, pelo *outbox*.
//!
//! A regra do formato (CA 07): o exportador entrega **o documento guardado**,
//! passado por [`saci_export::redact`] (só os campos internos saem). A exceção
//! é o documento com dado de outra pessoa, que usa [`saci_export::allow_only`]
//! (a venda vista pelo lojista, decisão R3).
//!
//! Os endereços citados (`address_ref`) não são abertos aqui: vão como
//! referências ([`ExportContext::address_refs`]) e o identity os abre no cofre.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use saci_export::sink::{Location, SectionWriter};
use saci_export::{
    BoxFut as ExportFut, ExportSink, FileResolver, ObjectRef, Section, SectionCount, SinkError,
    Source, StoredFile,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::clock::Clock;
use crate::events::{ConsumeError, Consumer, Event, data, event};
use crate::objects::ObjectStore;
use crate::problem::internal;
use crate::store::{DocumentStore, Item, StoreExt, WriteOp};
use crate::{BoxFut, Problem};

/// O evento que dispara a exportação.
pub const EXPORT_EVENTS: &[&str] = &["identity.privacy.export.v1"];

/// O que o pedido diz da conta.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExportSubject {
    /// Pedido (`prv_`).
    pub request_id: String,
    /// Conta.
    pub account_id: String,
    /// Papéis (`buyer`, `owner`, `member`).
    #[serde(default)]
    pub roles: Vec<String>,
    /// Vitrines de que a conta é responsável (só com seções de lojista).
    #[serde(default)]
    pub storefront_ids: Vec<String>,
    /// Seções pedidas.
    #[serde(default)]
    pub sections: Vec<Section>,
}

impl ExportSubject {
    /// A conta é responsável por alguma vitrine.
    #[must_use]
    pub fn is_owner(&self) -> bool {
        self.roles.iter().any(|r| r == "owner") && !self.storefront_ids.is_empty()
    }
}

/// Onde e como o exportador escreve.
#[derive(Debug)]
pub struct ExportContext<'a> {
    /// O pedido.
    pub subject: &'a ExportSubject,
    /// O destino.
    pub sink: &'a dyn ExportSink,
    /// O prefixo do domínio no pedido.
    pub loc: &'a Location,
    /// Como reconhecer os arquivos da Saci.
    pub resolvers: &'a [FileResolver],
}

impl<'a> ExportContext<'a> {
    /// Um escritor para um tipo de item da seção, com origem interna.
    #[must_use]
    pub fn writer(&self, section: Section, kind: &str, system: &str) -> SectionWriter<'a> {
        SectionWriter::new(
            self.sink,
            self.loc,
            self.resolvers,
            section,
            kind,
            Source::internal(system),
        )
    }

    /// Escreve as referências de endereço (`address_ref`) que o identity
    /// abre no cofre. Não entram nas contagens nem no zip.
    pub async fn address_refs(&self, section: Section, refs: &[String]) -> Result<(), Problem> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut w = SectionWriter::new(
            self.sink,
            self.loc,
            &[],
            section,
            "address_refs",
            Source::internal("saci-commerce"),
        );
        for r in refs {
            w.push(r.clone(), json!({ "address_ref": r }))
                .await
                .map_err(sink_problem)?;
        }
        w.finish().await.map_err(sink_problem)?;
        Ok(())
    }
}

/// Falha do destino como `Problem` (a mensagem volta para a fila).
#[must_use]
#[allow(clippy::needless_pass_by_value)] // usado como `map_err(sink_problem)`
pub fn sink_problem(e: SinkError) -> Problem {
    internal(&e)
}

/// O documento guardado, sem os campos internos (comuns e os do domínio).
#[must_use]
pub fn redacted(mut doc: Value, extra: &[&str]) -> Value {
    saci_export::redact(&mut doc, extra);
    doc
}

/// O que cada domínio faz na exportação.
pub trait PrivacyExporter: Send + Sync + fmt::Debug {
    /// Nome do domínio (`reviews`): vira `reviews.privacy.exported.v1`.
    fn domain(&self) -> &'static str;

    /// A tabela do domínio (estado por pedido e *outbox*).
    fn store(&self) -> &dyn DocumentStore;

    /// As seções pelas quais o domínio responde.
    fn sections(&self) -> &'static [Section];

    /// Escreve uma seção e devolve as contagens (uma por tipo de item).
    fn export<'a>(
        &'a self,
        ctx: &'a ExportContext<'a>,
        section: Section,
    ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>>;
}

/// O destino e o relógio da exportação (o mesmo para todos os domínios).
#[derive(Debug, Clone)]
pub struct ExportTarget {
    /// O bucket da exportação (na nuvem) ou a pasta compartilhada (local).
    pub sink: Arc<dyn ExportSink>,
    /// Como reconhecer os arquivos da Saci.
    pub resolvers: Vec<FileResolver>,
    /// Relógio.
    pub clock: Arc<dyn Clock>,
}

/// O consumidor de `identity.privacy.export.v1` de um domínio.
#[derive(Debug)]
pub struct ExportConsumer<E: PrivacyExporter> {
    /// O domínio.
    pub exporter: E,
    /// O destino.
    pub target: ExportTarget,
}

fn state_key(request: &str) -> String {
    format!("EXPSTATE#{request}")
}

impl<E: PrivacyExporter> ExportConsumer<E> {
    /// Trata o evento (público para os testes de cada domínio). Devolve as
    /// contagens por seção (vazio: nada a fazer).
    pub async fn on(&self, s: &ExportSubject) -> Result<Vec<SectionCount>, Problem> {
        let mine: Vec<Section> = s
            .sections
            .iter()
            .copied()
            .filter(|sec| self.exporter.sections().contains(sec))
            .collect();
        if mine.is_empty() {
            return Ok(Vec::new());
        }
        let domain = self.exporter.domain();
        if self
            .exporter
            .store()
            .get(&state_key(&s.request_id), domain)
            .await?
            .is_some()
        {
            return Ok(Vec::new());
        }
        let loc = Location {
            request_id: s.request_id.clone(),
            domain: domain.to_owned(),
            generated_at: self.target.clock.rfc3339(),
        };
        let ctx = ExportContext {
            subject: s,
            sink: self.target.sink.as_ref(),
            loc: &loc,
            resolvers: &self.target.resolvers,
        };
        let mut merged: BTreeMap<Section, SectionCount> = BTreeMap::new();
        for section in mine {
            merged.insert(section, SectionCount::empty(section));
            for c in self.exporter.export(&ctx, section).await? {
                let prev = merged
                    .remove(&c.section)
                    .unwrap_or_else(|| SectionCount::empty(c.section));
                merged.insert(c.section, prev.plus(&c));
            }
        }
        let counts: Vec<SectionCount> = merged.into_values().collect();
        let sections: Vec<Value> = counts
            .iter()
            .map(|c| {
                json!({
                    "section": c.section, "status": c.status,
                    "records": c.records, "files": c.files, "bytes": c.bytes,
                })
            })
            .collect();
        let exported = event(
            domain,
            &format!("{domain}.privacy.exported.v1"),
            &s.request_id,
            &json!({ "request_id": s.request_id, "sections": sections }),
        )?;
        self.exporter
            .store()
            .write(vec![
                WriteOp::put(Item::new(
                    state_key(&s.request_id),
                    domain,
                    &json!({ "status": "exported" }),
                )?),
                WriteOp::Publish(exported),
            ])
            .await?;
        tracing::info!(domain, request = %s.request_id, sections = counts.len(), "parte da exportação escrita");
        Ok(counts)
    }
}

impl<E: PrivacyExporter> Consumer for ExportConsumer<E> {
    fn name(&self) -> &'static str {
        self.exporter.domain()
    }

    fn accepts(&self) -> &'static [&'static str] {
        EXPORT_EVENTS
    }

    fn handle<'a>(&'a self, ev: &'a Event) -> BoxFut<'a, Result<(), ConsumeError>> {
        Box::pin(async move {
            let s: ExportSubject = data(ev)?;
            self.on(&s).await.map(|_| ()).map_err(ConsumeError::from)
        })
    }
}

/// Lê todos os itens de uma partição e os devolve como JSON (o documento
/// guardado), na ordem da chave.
pub async fn documents(
    store: &dyn DocumentStore,
    pk: String,
) -> Result<Vec<(String, Value)>, Problem> {
    Ok(store
        .query_all(pk, String::new())
        .await?
        .into_iter()
        .map(|i| (i.sk, i.doc))
        .collect())
}

/// Exporta uma partição inteira (`ACC#<conta>`, por exemplo): cada item sai
/// como guardado, sem os internos comuns e os de `extra`.
pub async fn export_partition(
    ctx: &ExportContext<'_>,
    store: &dyn DocumentStore,
    pk: String,
    section: Section,
    kind: &str,
    system: &str,
    extra: &[&str],
) -> Result<SectionCount, Problem> {
    let mut w = ctx.writer(section, kind, system);
    for (sk, doc) in documents(store, pk).await? {
        w.push(sk, redacted(doc, extra))
            .await
            .map_err(sink_problem)?;
    }
    w.finish().await.map_err(sink_problem)
}

/// Destino do servidor local: o preparo numa pasta (a mesma do identity), e
/// os arquivos lidos do armazenamento de objetos em memória do commerce
/// (`/dev/cdn`), que não fica em disco.
#[derive(Debug, Clone)]
pub struct DevExportSink {
    /// A pasta compartilhada.
    pub dir: saci_export::DirSink,
    /// O "bucket" do CDN local.
    pub objects: Arc<dyn ObjectStore>,
}

impl ExportSink for DevExportSink {
    fn put_object<'a>(
        &'a self,
        key: String,
        body: Vec<u8>,
        content_type: &'a str,
    ) -> ExportFut<'a, Result<(), SinkError>> {
        self.dir.put_object(key, body, content_type)
    }

    fn copy_file<'a>(
        &'a self,
        key: String,
        source: &'a ObjectRef,
    ) -> ExportFut<'a, Result<StoredFile, SinkError>> {
        Box::pin(async move {
            let obj = self
                .objects
                .get(&source.key)
                .await
                .map_err(|e| SinkError::Io(e.0))?
                .ok_or_else(|| SinkError::SourceMissing(source.key.clone()))?;
            let sha = {
                use sha2::Digest as _;
                hex::encode(sha2::Sha256::digest(&obj.bytes))
            };
            let bytes = obj.bytes.len() as u64;
            self.dir
                .put_object(key, obj.bytes, &obj.content_type)
                .await?;
            Ok(StoredFile {
                bytes,
                sha256: sha,
                content_type: obj.content_type,
            })
        })
    }
}

/// Roda um exportador num destino em memória (testes dos domínios). `owner`:
/// responsável pela vitrine `stf_01JC7Q`. Devolve o destino e as contagens.
pub async fn run_in_memory<E: PrivacyExporter>(
    exporter: E,
    account: &str,
    sections: Vec<Section>,
    owner: bool,
    resolvers: Vec<FileResolver>,
    sink: Arc<saci_export::MemorySink>,
) -> Result<Vec<SectionCount>, Problem> {
    let c = ExportConsumer {
        exporter,
        target: ExportTarget {
            sink,
            resolvers,
            clock: Arc::new(crate::clock::FixedClock::at(1_800_000_000)),
        },
    };
    c.on(&ExportSubject {
        request_id: "prv_teste".into(),
        account_id: account.into(),
        roles: if owner {
            vec!["buyer".into(), "owner".into()]
        } else {
            vec!["buyer".into()]
        },
        storefront_ids: if owner {
            vec!["stf_01JC7Q".into()]
        } else {
            Vec::new()
        },
        sections,
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::clock::FixedClock;
    use crate::store::{EventSink, MemoryStore};

    #[derive(Debug)]
    struct Fake {
        store: Arc<MemoryStore>,
        calls: Mutex<u32>,
    }

    impl PrivacyExporter for Fake {
        fn domain(&self) -> &'static str {
            "reviews"
        }
        fn store(&self) -> &dyn DocumentStore {
            self.store.as_ref()
        }
        fn sections(&self) -> &'static [Section] {
            &[Section::BuyerReviews]
        }
        fn export<'a>(
            &'a self,
            ctx: &'a ExportContext<'a>,
            section: Section,
        ) -> BoxFut<'a, Result<Vec<SectionCount>, Problem>> {
            Box::pin(async move {
                if let Ok(mut c) = self.calls.lock() {
                    *c += 1;
                }
                let mut w = ctx.writer(section, "avaliacoes", "teste");
                w.push("rev_1", redacted(json!({ "rating": 5, "pk": "x" }), &[]))
                    .await
                    .map_err(sink_problem)?;
                Ok(vec![w.finish().await.map_err(sink_problem)?])
            })
        }
    }

    #[derive(Debug, Default)]
    struct Sink(Mutex<Vec<Event>>);
    impl EventSink for Sink {
        fn publish(&self, events: Vec<Event>) {
            if let Ok(mut e) = self.0.lock() {
                e.extend(events);
            }
        }
    }

    #[tokio::test]
    async fn exports_once_and_only_its_sections() -> Result<(), String> {
        let store = Arc::new(MemoryStore::new());
        let events = Arc::new(Sink::default());
        store.set_sink(events.clone());
        let sink = Arc::new(saci_export::MemorySink::new());
        let c = ExportConsumer {
            exporter: Fake {
                store,
                calls: Mutex::new(0),
            },
            target: ExportTarget {
                sink: sink.clone(),
                resolvers: Vec::new(),
                clock: Arc::new(FixedClock::at(1_800_000_000)),
            },
        };
        let other = ExportSubject {
            request_id: "prv_1".into(),
            account_id: "acc_1".into(),
            sections: vec![Section::SellerListings],
            ..ExportSubject::default()
        };
        assert_eq!(
            c.on(&other).await.map_err(|p| p.code)?,
            [] as [saci_export::SectionCount; 0]
        );
        let s = ExportSubject {
            sections: vec![Section::BuyerReviews, Section::SellerListings],
            ..other
        };
        let counts = c.on(&s).await.map_err(|p| p.code)?;
        assert_eq!(counts.len(), 1);
        assert_eq!(counts[0].records, 1);
        // De novo: não exporta nem publica outra vez.
        assert_eq!(
            c.on(&s).await.map_err(|p| p.code)?,
            [] as [saci_export::SectionCount; 0]
        );
        assert_eq!(c.exporter.calls.lock().map_or(0, |c| *c), 1);
        let published = events.0.lock().map(|e| e.clone()).unwrap_or_default();
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].event_type, "reviews.privacy.exported.v1");
        assert_eq!(
            published[0].data["sections"][0]["section"],
            "consumidor/avaliacoes"
        );
        let env = &sink.envelopes()[0];
        assert!(env.items[0].data.get("pk").is_none(), "campo interno saiu");
        Ok(())
    }
}
