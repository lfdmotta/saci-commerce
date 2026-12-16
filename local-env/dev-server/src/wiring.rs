//! Monta todos os serviços com os adaptadores em memória, como as Lambdas os
//! montam com os adaptadores da AWS (`domains/<domínio>/lambda`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use saci_carrier_webhooks::CarrierWebhooks;
use saci_catalog_api::Catalog;
use saci_checkout_saga::{CancelledOrders, Checkout, PaymentEvents};
use saci_commerce_kit::clock::{Clock, SystemClock};
use saci_commerce_kit::cursor::CursorSigner;
use saci_commerce_kit::events::{Consumer, Event, deliver};
use saci_commerce_kit::grants::MemoryGrants;
use saci_commerce_kit::http::HttpService;
use saci_commerce_kit::internal::LocalInternal;
use saci_commerce_kit::jwt::Es256Key;
use saci_commerce_kit::objects::{DevUploadSigner, DevUrlSigner, MemoryObjects};
use saci_commerce_kit::privacy::PrivacyConsumer;
use saci_commerce_kit::store::{DocumentStore, EventSink, MemoryStore};
use saci_commerce_sandbox::Sandbox;
use saci_commerce_sandbox::identity::IdentityHttp;
use saci_commerce_sandbox::payments::PaymentsHttp;
use saci_customers_api::{Customers, ProfileCreator};
use saci_media_api::Media;
use saci_media_decoder::Limits;
use saci_media_decoder::worker::WorkerCommand;
use saci_media_pipeline::Pipeline;
use saci_media_pipeline::customization::Decoder;
use saci_notifications_api::Notifications;
use saci_notifications_dispatcher::{Dispatcher, InlineQueue};
use saci_orders_api::{GuestOrderClaim, Orders, ReturnProgress, SaleProgress};
use saci_reviews_api::Reviews;
use saci_search_indexer::{Indexer, Search, SearchInternal};
use saci_sellers_api::{Sellers, WorkspaceProjector};
use saci_shipping_api::carrier::{TableCarrier, TableDirectory};
use saci_shipping_api::{LabelBuyer, Shipping};
use saci_support_api::cases::execution::ClosedReturns;
use saci_support_api::cases::messages::CaseConversations;
use saci_support_api::rules::RuleStore;
use saci_support_api::{Handoffs, Support};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::simulations::{DevClock, Notices};

/// Emissor e audiência das sessões do sandbox (os mesmos do ambiente local da plataforma).
pub(crate) const USER_ISSUER: &str = "https://auth.local.saci";
/// Audiência das sessões.
pub(crate) const USER_AUDIENCE: &str = "saci-local";
/// Emissor do guest token.
pub(crate) const GUEST_ISSUER: &str = "https://checkout.local.saci";
/// Audiência do guest token.
pub(crate) const GUEST_AUDIENCE: &str = "saci-api";

/// As regras do atendimento, lidas do disco.
const RULES_FILE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../domains/support/config/regras.yaml"
);

/// O texto atual do arquivo de regras.
pub(crate) fn rules_text() -> Result<String, String> {
    std::fs::read_to_string(RULES_FILE).map_err(|e| e.to_string())
}

/// Quantas vezes um evento volta à fila local antes de ser abandonado.
const REDELIVERIES: u32 = 5;
/// Espera da primeira volta à fila; cresce a cada uma.
const REDELIVERY_WAIT: Duration = Duration::from_millis(500);

/// Barramento em processo: as escritas publicam aqui, um trabalhador entrega.
#[derive(Debug, Clone)]
pub(crate) struct Bus(UnboundedSender<Event>);

impl EventSink for Bus {
    fn publish(&self, events: Vec<Event>) {
        for e in events {
            tracing::info!(event = %e.event_type, subject = e.subject.as_deref().unwrap_or(""), "evento");
            let _ = self.0.send(e);
        }
    }
}

/// Tudo o que o servidor atende.
#[derive(Debug)]
pub(crate) struct App {
    /// Rotas HTTP por prefixo.
    pub catalog: Arc<dyn HttpService>,
    /// Busca.
    pub search: Arc<dyn HttpService>,
    /// Vitrines.
    pub sellers: Arc<dyn HttpService>,
    /// Clientes.
    pub customers: Arc<dyn HttpService>,
    /// Avaliações.
    pub reviews: Arc<dyn HttpService>,
    /// Frete.
    pub shipping: Arc<dyn HttpService>,
    /// Webhooks da transportadora.
    pub carrier_hooks: Arc<dyn HttpService>,
    /// Mídia.
    pub media: Arc<dyn HttpService>,
    /// Compra.
    pub checkout: Arc<dyn HttpService>,
    /// Pedidos.
    pub orders: Arc<dyn HttpService>,
    /// Atendimento.
    pub support: Arc<dyn HttpService>,
    /// Notificações.
    pub notifications: Arc<dyn HttpService>,
    /// `/v1/identity`: sandbox ou o `saci-identity-dev` (ponte).
    pub identity: Arc<dyn HttpService>,
    /// `/v1/payments`: sandbox ou o `saci-payments-dev` (ponte).
    pub payments: Arc<dyn HttpService>,
    /// Ponte com o `saci-payments-dev`, quando ligada (`SACI_DEV_PAYMENTS_URL`).
    pub payments_bridge: Option<crate::identity_bridge::Bridge>,
    /// Com o `saci-identity-dev` (`SACI_DEV_IDENTITY_URL`): os eventos
    /// `identity.*` dele entram pelo `POST /dev/events`.
    pub identity_events: bool,
    /// `/v1/finance`: o `saci-finance-dev` (ponte, `SACI_DEV_FINANCE_URL`); sem ela, nada.
    pub finance: Option<Arc<dyn HttpService>>,
    /// A Caipora de verdade (`SACI_DEV_ASSISTANT_URL`): `/v1/assistant` em fluxo.
    pub assistant: Option<crate::assistant_bridge::AssistantBridge>,
    /// Chamadas internas em processo (o finance chama `orders` por `/internal/orders`).
    pub internal: Arc<LocalInternal>,
    /// Esteira de imagens.
    pub pipeline: Pipeline,
    /// Quarentena e CDN e `files.` em memória.
    pub quarantine: Arc<MemoryObjects>,
    /// CDN.
    pub cdn: Arc<MemoryObjects>,
    /// `files.`.
    pub files: Arc<MemoryObjects>,
    /// Imagens de personalização (o balde privado do `media`).
    pub customizations: Arc<MemoryObjects>,
    /// Assinatura das URLs de desenvolvimento.
    pub dev_signer: DevUrlSigner,
    /// Papéis de vitrine (o autorizador lê daqui).
    pub grants: Arc<MemoryGrants>,
    /// Chave pública que confere as sessões (a do sandbox ou a do saci-identity-dev).
    pub session_public_key: Vec<u8>,
    /// Chave do guest token.
    pub guest_key: Arc<Es256Key>,
    /// Sandbox (repasse da Caipora simulado).
    pub sandbox: Sandbox,
    /// Barramento.
    pub bus: Bus,
    /// Relógio.
    pub clock: Arc<dyn Clock>,
    /// Segredo de teste da transportadora.
    pub carrier_secret: Vec<u8>,
    /// `orders`, para as simulações de prazo (`simulations.rs`).
    pub orders_api: Orders,
    /// `support`, para as simulações do atendimento (`support_simulations.rs`).
    pub support_api: Support,
    /// Os últimos pedidos de exemplo (`GET /dev/support/examples`).
    pub examples: Mutex<Vec<saci_orders_api::examples::Example>>,
    /// Remessa dos pedidos de exemplo, para os números não se repetirem.
    pub example_batch: std::sync::atomic::AtomicU32,
    /// Os avisos que sairiam (`GET /dev/notifications`).
    pub notices: Notices,
    /// Aparelhos das contas (o aparelho virtual de cada conta).
    pub notifications_store: Arc<MemoryStore>,
    /// O relógio de `orders` e `checkout` (`SACI_DEV_TODAY`).
    pub dev_clock: Arc<DevClock>,
    /// Tudo o que o `POST /dev/reset` apaga.
    pub memory_stores: Vec<Arc<MemoryStore>>,
    /// Arquivos que o `POST /dev/reset` apaga.
    pub memory_objects: Vec<Arc<MemoryObjects>>,
    /// As sementes, que o `POST /dev/reset` aplica de novo.
    pub seeds: Seeds,
}

/// Os armazenamentos em memória criados, para o `POST /dev/reset` apagar.
type Registry = Mutex<Vec<Arc<MemoryStore>>>;

fn store(bus: &Bus, registry: &Registry) -> Arc<MemoryStore> {
    registered(MemoryStore::new(), bus, registry)
}

fn registered(s: MemoryStore, bus: &Bus, registry: &Registry) -> Arc<MemoryStore> {
    let s = Arc::new(s);
    s.set_sink(Arc::new(bus.clone()));
    if let Ok(mut r) = registry.lock() {
        r.push(Arc::clone(&s));
    }
    s
}

fn random_key() -> Vec<u8> {
    saci_ids::Id::new("key").as_str().as_bytes().to_vec()
}

/// Monta o aplicativo e devolve também o trabalhador do barramento.
pub(crate) fn build(public_url: &str) -> Result<(App, Worker), String> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    // SACI_DEV_TODAY: a data de partida de orders e checkout (prazos em dias úteis).
    let dev_clock = Arc::new(DevClock::from_env()?);
    let orders_clock: Arc<dyn Clock> = dev_clock.clone();
    let (tx, rx) = unbounded_channel();
    let bus = Bus(tx);
    let registry: Registry = Mutex::new(Vec::new());
    let local = Arc::new(LocalInternal::new());
    let internal: Arc<LocalInternal> = Arc::clone(&local);
    let cursors = CursorSigner::new(&random_key());
    let grants = Arc::new(MemoryGrants::new());
    let session_key = Arc::new(
        Es256Key::generate("local-user")
            .map_err(|e| e.to_string())?
            .0,
    );
    let guest_key = Arc::new(
        Es256Key::generate("local-guest")
            .map_err(|e| e.to_string())?
            .0,
    );
    let dev_signer = DevUrlSigner::new(&format!("{public_url}/dev"), &random_key());

    let sandbox = Sandbox::new(
        store(&bus, &registry),
        Arc::clone(&clock),
        Arc::clone(&session_key),
        USER_ISSUER,
        USER_AUDIENCE,
        public_url,
    )?;
    sandbox.register(&local);
    // Com SACI_DEV_IDENTITY_URL, identity e kyc são o saci-identity de verdade.
    let identity_bridge = crate::identity_bridge::Bridge::from_env()?;
    if let Some(bridge) = &identity_bridge {
        bridge.register(&local);
    }
    // Com SACI_DEV_PAYMENTS_URL, o alvo interno payments é o saci-payments de verdade.
    let payments_bridge = crate::payments_bridge::from_env()?;
    if let Some(bridge) = &payments_bridge {
        bridge.register_targets(&local, &["payments"]);
    }
    // Com SACI_DEV_FINANCE_URL, o alvo interno finance é o saci-finance de verdade.
    let finance_bridge = crate::finance_bridge::from_env()?;
    if let Some(bridge) = &finance_bridge {
        bridge.register_targets(&local, &["finance"]);
    }
    // Com SACI_DEV_ASSISTANT_URL, a Caipora de verdade atende /v1/assistant e
    // chama os alvos internos daqui. Do alvo interno `assistant`, só
    // `case_messages` (história 09) vai para ela: a Caipora não implementa
    // `handoff_details` (ela encaminha ao atendimento por rota interna, decisão
    // D4 da história 07), e repassá-lo fazia o support-handoffs tentar de novo
    // e atrasar o barramento (P-48 da história 08).
    let assistant_bridge = crate::assistant_bridge::from_env()?;
    if let Some(a) = &assistant_bridge {
        local.register(
            "assistant",
            Arc::new(crate::assistant_bridge::AssistantTarget {
                caipora: a.bridge.target("assistant"),
                sandbox: Arc::new(saci_commerce_sandbox::others::Assistant(sandbox.clone())),
            }),
        );
    }
    let session_public_key = match &identity_bridge {
        Some(bridge) => bridge.session_public_key()?,
        None => session_key.public_key(),
    };

    let catalog_store = store(&bus, &registry);
    let catalog = Catalog {
        store: catalog_store.clone(),
        clock: Arc::clone(&clock),
        internal: internal.clone(),
        cursors: cursors.clone(),
    };
    let indexer = Indexer {
        catalog: catalog_store,
        search: store(&bus, &registry),
        clock: Arc::clone(&clock),
    };
    let search = Arc::new(Search::new(
        Arc::clone(&indexer.search),
        Arc::clone(&clock),
        cursors.clone(),
        Duration::ZERO,
    ));
    let sellers = Sellers {
        store: store(&bus, &registry),
        grants: grants.clone(),
        internal: internal.clone(),
        clock: Arc::clone(&clock),
        cdn_base_url: format!("{public_url}/dev/cdn"),
    };
    let customers = Customers {
        store: store(&bus, &registry),
        internal: internal.clone(),
        clock: Arc::clone(&clock),
        cursors: cursors.clone(),
        hash_key: random_key(),
    };
    let reviews = Reviews {
        store: store(&bus, &registry),
        internal: internal.clone(),
        clock: Arc::clone(&clock),
        cursors: cursors.clone(),
    };
    let files = Arc::new(MemoryObjects::new());
    let shipping_store = store(&bus, &registry);
    let shipping = Shipping {
        store: shipping_store.clone(),
        internal: internal.clone(),
        clock: Arc::clone(&clock),
        directory: Arc::new(TableDirectory),
        carrier: Arc::new(TableCarrier),
        files: files.clone(),
        signer: Arc::new(dev_signer.clone().with_prefix("files")),
    };
    let carrier_secret = b"segredo-de-teste-da-transportadora".to_vec();
    let carrier_hooks = CarrierWebhooks {
        store: shipping_store,
        clock: Arc::clone(&clock),
        secrets: vec![("sandbox".into(), carrier_secret.clone())],
    };
    let customizations = Arc::new(MemoryObjects::new());
    let media = Media {
        store: store(&bus, &registry),
        signer: Arc::new(DevUploadSigner(dev_signer.clone().with_prefix("uploads"))),
        clock: Arc::clone(&clock),
        private: customizations.clone(),
        files: Arc::new(dev_signer.clone().with_prefix("files")),
    };
    let quarantine = Arc::new(MemoryObjects::new());
    let cdn = Arc::new(MemoryObjects::new());
    let pipeline = Pipeline {
        media: media.clone(),
        quarantine: quarantine.clone(),
        cdn: cdn.clone(),
        cdn_base_url: format!("{public_url}/dev/cdn"),
        decoder: Decoder {
            command: WorkerCommand::current_exe().map_err(|e| e.to_string())?,
            limits: Limits::default(),
        },
    };
    let orders = Orders {
        store: registered(
            MemoryStore::new().with_clock(orders_clock.clone()),
            &bus,
            &registry,
        ),
        internal: internal.clone(),
        clock: orders_clock.clone(),
        cursors: cursors.clone(),
    };
    let checkout = Checkout {
        store: registered(
            MemoryStore::new().with_clock(orders_clock.clone()),
            &bus,
            &registry,
        ),
        internal: internal.clone(),
        clock: orders_clock.clone(),
        guest_signer: guest_key.clone(),
        guest_issuer: GUEST_ISSUER.into(),
        guest_audience: GUEST_AUDIENCE.into(),
        guest_ttl_secs: 86_400,
    };
    // O atendimento anda no relógio dos pedidos: os prazos contam da entrega.
    // As regras são lidas do disco e relidas quando o arquivo muda.
    let rules_file = std::path::Path::new(RULES_FILE);
    let support = Support {
        store: registered(
            MemoryStore::new().with_clock(orders_clock.clone()),
            &bus,
            &registry,
        ),
        internal: internal.clone(),
        clock: orders_clock.clone(),
        cursors: cursors.clone(),
        rules: Arc::new(RuleStore::watching(rules_file).map_err(|e| e.to_string())?),
    };
    let notifications_store = store(&bus, &registry);
    let notices = Notices::default();
    let notifications = Notifications {
        store: notifications_store.clone(),
        clock: Arc::clone(&clock),
        hash_key: random_key(),
    };
    let dispatcher = Dispatcher {
        notifications: notifications.clone(),
        internal: internal.clone(),
        queue: Arc::new(InlineQueue {
            sender: Arc::new(notices.clone()),
            notifications: notifications.clone(),
        }),
    };

    local.register("catalog", Arc::new(catalog.clone()));
    local.register(
        "search",
        Arc::new(SearchInternal {
            indexer: indexer.clone(),
            search: Arc::clone(&search),
        }),
    );
    local.register("sellers", Arc::new(sellers.clone()));
    local.register("shipping", Arc::new(shipping.clone()));
    local.register("media", Arc::new(media.clone()));
    local.register("orders", Arc::new(orders.clone()));
    local.register("support", Arc::new(support.clone()));
    local.register("customers", Arc::new(customers.clone()));

    let mut consumers: Vec<Arc<dyn Consumer>> = vec![
        Arc::new(saci_catalog_api::consumer::ArtisanSync(catalog.clone())),
        Arc::new(indexer.clone()),
        Arc::new(WorkspaceProjector(sellers.clone())),
        Arc::new(ProfileCreator(customers.clone())),
        Arc::new(LabelBuyer(shipping.clone())),
        Arc::new(saci_media_api::customization::DeliveredCustomizations(
            media.clone(),
        )),
        Arc::new(SaleProgress(orders.clone())),
        Arc::new(ReturnProgress(orders.clone())),
        Arc::new(GuestOrderClaim(orders.clone())),
        Arc::new(PaymentEvents(checkout.clone())),
        Arc::new(CancelledOrders(checkout.clone())),
        Arc::new(Handoffs(support.clone())),
        Arc::new(CaseConversations(support.clone())),
        Arc::new(ClosedReturns(support.clone())),
        Arc::new(dispatcher),
        // Exclusão de conta (história 40): cada domínio cumpre a sua parte.
        Arc::new(saci_catalog_api::closure::StorefrontClosure(
            catalog.clone(),
        )),
        Arc::new(PrivacyConsumer(sellers.clone())),
        Arc::new(PrivacyConsumer(catalog.clone())),
        Arc::new(PrivacyConsumer(orders.clone())),
        Arc::new(PrivacyConsumer(support.clone())),
        Arc::new(PrivacyConsumer(reviews.clone())),
        Arc::new(PrivacyConsumer(customers.clone())),
        Arc::new(PrivacyConsumer(notifications.clone())),
        Arc::new(PrivacyConsumer(media.clone())),
        Arc::new(PrivacyConsumer(shipping.clone())),
        Arc::new(PrivacyConsumer(checkout.clone())),
    ];
    // Exportação de dados (história 41): o preparo na pasta compartilhada com o
    // servidor do identity (SACI_DEV_EXPORTS_DIR), as fotos lidas do CDN local.
    let exports_dir = std::env::var("SACI_DEV_EXPORTS_DIR")
        .ok()
        .filter(|d| !d.is_empty())
        .map_or_else(
            || std::env::temp_dir().join("saci-dev-exports"),
            std::path::PathBuf::from,
        );
    let export_target = saci_commerce_kit::export::ExportTarget {
        sink: Arc::new(saci_commerce_kit::export::DevExportSink {
            dir: saci_export::DirSink::new(&exports_dir, exports_dir.join("_origem")),
            objects: cdn.clone(),
        }),
        resolvers: vec![saci_export::FileResolver::url(
            &format!("{public_url}/dev/cdn/"),
            "cdn",
            "",
        )],
        clock: Arc::clone(&clock),
    };
    macro_rules! exporter {
        ($e:expr) => {
            Arc::new(saci_commerce_kit::export::ExportConsumer {
                exporter: $e.clone(),
                target: export_target.clone(),
            }) as Arc<dyn Consumer>
        };
    }
    if let Some(bridge) = &identity_bridge {
        consumers.push(Arc::new(crate::identity_bridge::ExportedForward(
            bridge.clone(),
        )));
    }
    consumers.extend([
        exporter!(orders),
        exporter!(reviews),
        exporter!(support),
        exporter!(customers),
        exporter!(notifications),
        exporter!(sellers),
        exporter!(catalog),
    ]);
    if let Some(bridge) = &payments_bridge {
        consumers.push(Arc::new(crate::payments_bridge::PaymentsEvents(
            bridge.clone(),
        )));
    }
    if let Some(bridge) = &finance_bridge {
        consumers.push(Arc::new(crate::finance_bridge::FinanceEvents(
            bridge.clone(),
        )));
    }
    if let Some(a) = &assistant_bridge {
        consumers.push(Arc::new(crate::assistant_bridge::AssistantEvents(
            a.bridge.clone(),
        )));
    }
    let worker = Worker {
        rx: Mutex::new(Some(rx)),
        consumers,
        dedup: registered(MemoryStore::new(), &bus, &registry),
        clock: Arc::clone(&clock),
        redelivery: bus.0.clone(),
        seeds: None,
    };

    let memory_objects = vec![
        quarantine.clone(),
        cdn.clone(),
        files.clone(),
        customizations.clone(),
    ];
    let app = App {
        catalog: Arc::new(catalog.clone()),
        search,
        sellers: Arc::new(sellers.clone()),
        customers: Arc::new(customers),
        reviews: Arc::new(reviews.clone()),
        shipping: Arc::new(shipping),
        carrier_hooks: Arc::new(carrier_hooks),
        media: Arc::new(media),
        checkout: Arc::new(checkout),
        orders: Arc::new(orders.clone()),
        support: Arc::new(support.clone()),
        notifications: Arc::new(notifications),
        identity_events: identity_bridge.is_some(),
        identity: match identity_bridge {
            Some(bridge) => Arc::new(bridge),
            None => Arc::new(IdentityHttp(sandbox.clone())),
        },
        session_public_key,
        payments: match &payments_bridge {
            Some(bridge) => Arc::new(bridge.clone()),
            None => Arc::new(PaymentsHttp(sandbox.clone())),
        },
        payments_bridge,
        finance: finance_bridge.map(|b| Arc::new(b) as Arc<dyn HttpService>),
        assistant: assistant_bridge,
        internal: Arc::clone(&local),
        pipeline,
        quarantine,
        cdn,
        files,
        customizations,
        dev_signer,
        grants,
        guest_key,
        sandbox: sandbox.clone(),
        bus,
        clock,
        carrier_secret,
        orders_api: orders.clone(),
        support_api: support.clone(),
        examples: Mutex::default(),
        example_batch: std::sync::atomic::AtomicU32::default(),
        notices,
        notifications_store,
        dev_clock,
        memory_stores: registry.lock().map(|r| r.clone()).unwrap_or_default(),
        memory_objects,
        seeds: Seeds {
            sandbox: sandbox.clone(),
            catalog: catalog.clone(),
            indexer: indexer.clone(),
            sellers: sellers.clone(),
            reviews: reviews.clone(),
            orders: orders.clone(),
            support: support.clone(),
        },
    };
    let seeds = Seeds {
        sandbox,
        catalog,
        indexer,
        sellers,
        reviews,
        orders,
        support,
    };
    Ok((
        app,
        Worker {
            seeds: Some(seeds),
            ..worker
        },
    ))
}

/// O que as sementes precisam.
#[derive(Debug, Clone)]
pub(crate) struct Seeds {
    sandbox: Sandbox,
    catalog: Catalog,
    indexer: Indexer,
    sellers: Sellers,
    reviews: Reviews,
    orders: Orders,
    support: Support,
}

impl Seeds {
    /// Aplica as migrações de todos os serviços, na ordem de dependência.
    pub(crate) async fn run(&self) -> Result<(), String> {
        let e = |p: saci_commerce_kit::Problem| {
            format!("{} {}: {}", p.status, p.code, p.message.unwrap_or_default())
        };
        self.sandbox.seed_accounts().await.map_err(e)?;
        saci_sellers_api::seed::migrate(&self.sellers, true)
            .await
            .map_err(e)?;
        saci_catalog_api::seed::migrate(&self.catalog, true)
            .await
            .map_err(e)?;
        for id in saci_sellers_api::seed::launch_storefront_ids() {
            self.catalog.refresh_artisan(&id).await.map_err(e)?;
        }
        let projected = self.indexer.rebuild().await.map_err(e)?;
        saci_reviews_api::migrate(&self.reviews, true)
            .await
            .map_err(e)?;
        saci_orders_api::seed::migrate(&self.orders, true)
            .await
            .map_err(e)?;
        saci_support_api::migrate(&self.support, true)
            .await
            .map_err(e)?;
        tracing::info!(vitrines = projected, "sementes aplicadas");
        Ok(())
    }
}

/// Entrega os eventos aos consumidores, em ordem, com deduplicação.
#[derive(Debug)]
pub(crate) struct Worker {
    rx: Mutex<Option<UnboundedReceiver<Event>>>,
    consumers: Vec<Arc<dyn Consumer>>,
    dedup: Arc<MemoryStore>,
    clock: Arc<dyn Clock>,
    /// Por onde volta o evento que um consumidor ainda não pôde tratar.
    redelivery: UnboundedSender<Event>,
    /// Sementes a aplicar antes de atender.
    pub seeds: Option<Seeds>,
}

impl Worker {
    /// Roda até o canal fechar. Falha passageira tenta de novo 3 vezes; depois o
    /// evento volta à fila, como no SQS, até [`REDELIVERIES`] vezes: um aviso
    /// pode depender de outro que ainda está atrás dele. Quem já o tratou não o
    /// recebe de novo (deduplicação).
    pub(crate) async fn run(self) {
        let Some(mut rx) = self.rx.lock().ok().and_then(|mut r| r.take()) else {
            return;
        };
        let mut returned: HashMap<String, u32> = HashMap::new();
        while let Some(event) = rx.recv().await {
            let mut failed = false;
            for consumer in &self.consumers {
                failed |= !self.hand_over(consumer.as_ref(), &event).await;
            }
            if !failed {
                returned.remove(&event.id);
                continue;
            }
            let times = returned.entry(event.id.clone()).or_default();
            *times += 1;
            if *times > REDELIVERIES {
                returned.remove(&event.id);
                tracing::error!(event = %event.event_type, "evento abandonado (na nuvem, iria à DLQ)");
                continue;
            }
            let (queue, wait) = (self.redelivery.clone(), REDELIVERY_WAIT * *times);
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let _ = queue.send(event);
            });
        }
    }

    /// Entrega a um consumidor; `false` quando nem a terceira tentativa deu certo.
    async fn hand_over(&self, consumer: &dyn Consumer, event: &Event) -> bool {
        for attempt in 0..3 {
            let dedup: &dyn DocumentStore = self.dedup.as_ref();
            match deliver(dedup, consumer, event, self.clock.epoch()).await {
                Ok(()) => return true,
                Err(err) => {
                    tracing::warn!(consumer = consumer.name(), attempt, error = %err, "consumidor falhou");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
        false
    }
}
