# ADR 0009: Exportação de dados pelo documento guardado, com a venda de lojista por lista

- **Situação:** proposta (aguarda revisão)
- **Data:** 2026-11-30
- **Base:** história e proposta 41 (`saci-sume`); ADR 0009 do `saci-contracts`; ADR 0012 do `saci-identity`; biblioteca `saci-export` do `saci-boiuna`

## Contexto

Na exportação de dados, passadas as 48 h de espera, o `privacy-orchestrator` publica `identity.privacy.export.v1` com as seções pedidas. Os domínios daqui guardam a maior parte dos dados (pedidos, avaliações, chamados, perfil, avisos, vitrine, anúncios) e precisam escrever a parte deles no bucket da exportação, na conta Identity, sem que um campo novo exija mudar a exportação (CA 07) e sem entregar ao lojista dados de quem comprou (decisão R3).

## Decisão

- **Um exportador por domínio** (`PrivacyExporter`, em `crates/kit/src/export.rs`) e um consumidor genérico (`ExportConsumer`) na função `privacy` que já existia: ignora as seções que não são do domínio, deduplica pelo pedido (`EXPSTATE#<pedido>`), escreve pelo `SectionWriter` da `saci-export` e publica `<domínio>.privacy.exported.v1` pelo outbox.
- **O documento guardado sai inteiro**, menos os campos internos (`redact`). A exceção é a **venda vista pelo lojista**: `SELLER_SALE_FIELDS` (`orders`) é a lista do que pode sair; um campo novo na venda fica de fora até a revisão de privacidade. O teste `seller_sale_snapshot` falha quando a lista exportada muda.
- **Os endereços não são abertos aqui**: o domínio escreve as referências (`address_refs`), e o identity as abre no cofre.
- **As fotos e os vídeos** citados (`https://cdn…/media/…`, `s3://` de `files.`) são copiados do CDN para o preparo pela própria função (`CopyObject`, sem passar pela memória).
- **Notas fiscais**: a porta `InvoiceSource` (`orders`) só tem o adaptador "indisponível" (`NoInvoices`); a seção sai `partial` com a nota (decisão R6).
- **Quem participa**: `orders` (pedidos e vendas), `reviews`, `support`, `customers`, `notifications`, `sellers`, `catalog`. O `shipping` não participa: ele não tem índice por conta, e o rastreio das compras já vai com a venda. O `checkout` e o `media` também não: sagas e envios são passageiros.

## Consequências

- A função `privacy` de cada domínio ganha `EXPORTS_BUCKET`, `EXPORTS_KMS_KEY`, `CDN_BUCKET` e `FILES_BUCKET`, a permissão de escrever só em `staging/*/<domínio>/*`, de cifrar com a chave do bucket e de ler o CDN (variável `privacy_exports` do módulo `domain`), e 15 minutos de tempo.
- O exportador lê todas as páginas numa invocação (não se reenfileira com cursor). Uma vitrine muito grande pode passar dos 15 minutos: a medição é a tarefa 52 do plano.
- No ambiente local, o preparo vai para a pasta compartilhada com o identity (`SACI_DEV_EXPORTS_DIR`), as fotos são lidas do CDN em memória (`DevExportSink`), e os `exported` são repassados ao identity (`ExportedForward`, com `SACI_DEV_IDENTITY_URL`).
