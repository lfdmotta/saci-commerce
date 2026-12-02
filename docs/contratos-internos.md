# Contratos internos

As chamadas **síncronas** entre domínios (seção 3.2: "só onde a resposta é necessária na hora"). Não passam pelo API Gateway: são invocações diretas da função `saci-<env>-<domínio>-internal`, autorizadas por IAM ([ADR 0004](adr/0004-chamadas-internas-por-invocacao.md)).

No fio: `{"op": "<operação>", "payload": {...}}` → `{"ok": {...}}` ou `{"error": <Problem RFC 9457>}`. A recusa volta para quem chamou a API com o mesmo `code`.

## Oferecidas por este repositório

| Alvo | Operação | Entrada | Saída | Quem chama |
| --- | --- | --- | --- | --- |
| `catalog` | `checkout_items` | `{ items: [{ listing_id, quantity }] }` | `{ items: [{ listing_id, available, title, storefront_id, storefront_name, region, unit_price, stock, production_days, cover_url, ships_abroad }] }` | checkout, shipping |
| `catalog` | `reserve` | `{ order_id, items, ttl_secs }` | `{}` ou 409 `item-unavailable` | checkout |
| `catalog` | `commit`, `release` | `{ order_id }` | `{}` (idempotentes) | checkout |
| `catalog` | `public_listings` | `{ ids }` (até 48) | `{ items: [Listing] }` | customers |
| `catalog` | `active_listings` | `{ storefront_id }` | `{ count }` | sellers |
| `search` | `reindex_storefront` | `{ storefront_id }` | `{}` | catalog |
| `search` | `rebuild` | `{}` | `{ storefronts }` | catalog (`migrate`) |
| `sellers` | `storefront_profile` | `{ storefront_id }` | `{ storefront_id, brand_name, url_name, slogan, city, state, theme }` | catalog |
| `sellers` | `storefront_by_url` | `{ url_name }` | `{ storefront_id, brand_name, url_name }` | reviews |
| `sellers` | `storefront_summary` | `{ storefront_id }` | `{ storefront_id, brand_name, url_name, owner_account_id, logo_url }` | orders, notifications |
| `sellers` | `storefront_members` | `{ storefront_id }` | `{ accounts: [{ account_id, role, permissions }] }` | notifications |
| `shipping` | `postal_code` | `{ postal_code }` | `PostalCodeInfo` ou 404 | sellers |
| `shipping` | `quote` | `ShippingQuoteRequest` | `{ items: [ShippingQuote] }` | checkout |
| `media` | `uploads_for_listing` | `{ storefront_id, upload_ids }` | `{ items: [{ upload_id, status, public_url, width, height }] }` (`missing` se não é da vitrine) | catalog, sellers |
| `orders` | `create_order` | `{ order_id, account_id?, payment_method, address_ref, destination, buyer: { first_name, city, state }, lines, shipping }` | `{ order }` | checkout |
| `orders` | `mark_paid`, `cancel` | `{ order_id }` | `{ order }` | checkout |
| `orders` | `order_status` | `{ order_id }` | `{ order, status, account_id }` | checkout |
| `orders` | `listing_has_open_orders` | `{ listing_id }` | `{ open }` | catalog |
| `orders` | `storefront_to_do` | `{ storefront_id }` | `{ count }` | sellers |
| `orders` | `sale_for_review` | `{ sale_id, account_id }` | `{ storefront_id, delivered, city, state }` ou 404 | reviews |
| `orders` | `sale_summary` | `{ sale_id }` | `{ storefront_id, status, number, tracking_code }` | shipping |
| `orders` | `sale_for_label` | `{ sale_id }` | `{ storefront_id, number, service, sender, recipient, postal_code }` (só em `awaiting_shipment`) | shipping |
| `orders` | `sale_parties`, `order_parties` | `{ sale_id }` / `{ order_id }` | conta e vitrine | notifications |
| `orders` | `sales_for_finance` | `{ order_id }` ou `{ sale_id }` | `{ items: [{ sale_id, order_id, number, storefront_id, placed_at, status, items_total, quantity, shipping: { service, price, delivered_at? }, destination_state? }] }` | finance |
| `support` | `open_tickets` | `{ storefront_id }` | `{ count }` | sellers |

## Esperadas de outros repositórios

Hoje atendidas pelo **sandbox** (`crates/sandbox`, só fora de produção). Quando cada repositório existir, a função dele responde no mesmo formato e o stack aponta `external_functions` para ela.

### `saci-identity` (alvo `identity`: cofre de dados pessoais, D9)

| Operação | Entrada | Saída | Regra |
| --- | --- | --- | --- |
| `account_profile` | `{ account_id }` | `{ id, name?, preferred_name?, document_type, document_masked, cpf_masked, identity_status, email?, phone?, pending_contact?, created_at }` | Só o mascarado sai do cofre |
| `lookup_cpf` | `{ cpf }` | `{ fingerprint, account_id? }` | Digital por HMAC com chave do cofre |
| `cpf_fingerprint_of` | `{ account_id }` | `{ fingerprint? }` (`null` na conta sem CPF) | Para casar convites pendentes; sem CPF, o `sellers` espera o `identity.account.document_added.v1` |
| `put_address` | `{ owner_account_id, purpose: delivery\|business, address }` | `{ ref }` (`addr_…`) | Endereço cifrado no cofre |
| `open_address` | `{ ref, purpose: sale\|label\|business\|delivery, … }` | `{ address }` | Regra por quem pede (tabela da seção 9.3) |
| `default_address` | `{ account_id }` | `{ ref? }` | Endereço já conhecido da conta |
| `put_guest_buyer` | `{ order_id, cpf?, name, email?, phone?, verification_id }` | `{}` ou `422 contact-verification-required` | Compra sem conta: nada disso fica no checkout. **Antes de qualquer cobrança**, o cofre confere que o contato preferido (e-mail; sem ele, celular) foi confirmado (#35). O CPF é opcional ("CPF na nota fiscal?") e não vincula nada |
| `confirm_guest_order` | `{ order_id }` | `{}` | Chamado pelo `checkout` depois de criar o pedido e antes de cobrar: o pedido entra no índice do contato confirmado |
| `request_contact_change` | `{ account_id, email?, phone? }` | `{}` ou `contact-required` | Confirmação no destino novo, aviso no antigo (S-12) |
| `notify`, `send_to_address` | `{ account_id \| email, template, token? }` | `{}` | E-mail e SMS saem pelo cofre |

### `saci-identity` (alvo `kyc`: `kyc-gateway`)

| Operação | Entrada | Saída |
| --- | --- | --- |
| `check_identity` | `{ account_id, birth_date }` | `{ result: ok\|underage, status: pending }`; `422 document-required` (conta sem CPF) |
| `check_business` | `{ account_id, cnpj, address?: { postal_code, street?, city, state } }` | `{ result: ok, status: pending, cnpj_masked }` |
| `fraud_score` | `{ account_id }` | `{ status: none\|pending\|done, score?, identity?, business? }`: `score` é a nota total (a média de todas as dimensões); `identity` e `business` trazem a nota de cada dimensão (`cpf_active`, `birth_date`, `name`; `cnpj_active`, `qsa_name`, `address`, `company_age`) |

A consulta à Receita é assíncrona (`saci-identity`, ADR 0010): as conferências respondem na hora, e a divergência baixa a nota de fraude da conta (0 a 100) em vez de recusar. O `sellers` só recusa menor de idade. O endereço do ateliê vem do CEP informado em `POST /v1/sellers/onboarding/business` (`postal_code`), completado pelo `shipping`.

### `saci-payments` (alvo `payments`)

O repositório já existe: o contrato formal está em `saci-contracts/internal/payments.yaml` (com `refund`, `payout`, `payout_status` e `payment_records` além das duas abaixo), e no servidor de desenvolvimento a ponte `SACI_DEV_PAYMENTS_URL` troca o sandbox pelo `saci-payments-dev`. Na nuvem, falta apontar `external_functions.payments` para a função `saci-<env>-payments-internal` (saída `internal_function_arn` do stack do domínio de lá). `charge` também pode responder `paid`, que o checkout já trata.


| Operação | Entrada | Saída |
| --- | --- | --- |
| `charge` | `{ order_id, account_id?, method, amount, card_token?, saved_card_id?, save_card, splits: [{ storefront_id, amount }] }` | `{ charge_id, status: authorized\|declined\|pending, pix?: { code, expires_at }, next_action? }` (idempotente por `order_id`) |
| `charge_status` | `{ order_id }` | `{ status: authorized\|pending\|paid\|expired\|failed, charge_id }` |

E os eventos `payments.{charge.authorized,charge.failed,pix.paid,pix.expired}.v1`, que o `checkout` consome.

### `saci-finance` (alvo `finance`)

O repositório já existe: o contrato formal está em `saci-contracts/internal/finance.yaml` (com as operações do painel interno além da abaixo), e no servidor de desenvolvimento a ponte `SACI_DEV_FINANCE_URL` troca o sandbox pelo `saci-finance-dev`. Na nuvem, falta apontar `external_functions.finance` para a função `saci-<env>-finance-internal` (saída `internal_function_arn` do stack de lá) e pôr o papel do `orders` em `internal_principals` de lá. O finance chama `sales_for_finance` daqui.

| Operação | Entrada | Saída |
| --- | --- | --- |
| `sale_payment` | `{ sale_id, storefront_id, items_total, status }` | `{ fee, net, payout_date? }` (S-10: só para a pessoa responsável) |

E o evento `finance.payout.sent.v1` (`orders` marca as vendas como `invoiced`).

### `saci-assistant` (alvo `assistant`)

| Operação | Entrada | Saída |
| --- | --- | --- |
| `handoff_details` | `{ conversation_id }` | `{ subject, summary, customer: { first_name, city?, state? }, order_number?, messages: [{ id, author, author_name?, text, created_at }] }` |

E o evento `assistant.handoff.requested.v1` (`support` abre o chamado).

## Rotas HTTP que o sandbox atende para o teste local

O servidor de desenvolvimento também responde, com o sandbox, as rotas de `/v1/identity` (cadastro com código, entrada, refresh rotativo com cookie `HttpOnly` no site, reautenticação, saída, recuperação de senha) e de `/v1/payments` (`client-config`, preferências, cartões, tokenização em `/dev/psp/tokens`), nos formatos de `saci-contracts/http/identity.yaml` e da seção 5.9, para a interface poder rodar inteira contra o back-end local.

## Pedidos de visitante (#35)

O `orders` consome `identity.account.guest_orders_claimed.v1` `{ account_id, order_ids }` (consumidor `GuestOrderClaim`, na função `progress`): grava a conta no pedido **e em cada venda dele** (avaliações e suporte conferem a conta na venda) e cria o item do histórico com a data da compra. Repetir não faz nada; pedido de outra conta nunca muda de dono; conflito de gravação volta para a fila. O `checkout` também recusa, com `contact-verification-required`, a compra de conta sem nenhum contato confirmado. **TODO:** mandar o número do pedido por e-mail quando houver envio.

## Exclusão de conta (história 40)

Contratos em `saci-contracts` (ADR 0008 de lá): `internal/identity.yaml` (o protocolo de pendências), `internal/sellers.yaml`, `internal/orders.yaml` e `internal/support.yaml`.

**Oferecidas ao `privacy-orchestrator` (saci-identity)**, pela função `internal` de cada domínio, com o papel do orquestrador em `identity_privacy_callers` (em prod, da Identity-Prod):

| Domínio | Operação | Devolve |
| --- | --- | --- |
| `sellers` | `closure_blockers` `{ account_id }` | `{ roles, storefront_ids, member_of, effects, blockers }`: a pessoa da equipe não responde pela vitrine (R10) |
| `orders` | `closure_blockers` `{ account_id, storefront_ids? }` | `purchase-in-progress`, `purchase-return-open`, `sale-in-progress`, `sale-return-open` |
| `support` | `closure_blockers` | `ticket-open` (de quem compra e das vitrines informadas) |
| `support` | `open_antifraud_ticket` `{ request_id, account_id, decide_by }` | `{ ticket_id, queue: antifraud }`, idempotente pelo pedido |
| `support` | `antifraud_queue` | A fila aberta, para o Painel de Controle (pendência P3) |

**Eventos consumidos** (função `privacy` de cada domínio, `saci_commerce_kit::privacy::PrivacyConsumer`):

| Evento | O domínio... |
| --- | --- |
| `identity.privacy.requested.v1` | suspende o que é visível, sem apagar (vitrine `closing`, equipe sem acesso, marketing parado) |
| `identity.privacy.cancelled.v1` | desfaz (a conta foi reativada) |
| `identity.privacy.execute.v1` | cumpre a trilha e publica `<domínio>.privacy.fulfilled.v1` com as contagens |

O `catalog` também consome `sellers.storefront.{closing,reopened,closed}.v1` (função `closure`).

**Esperadas do cofre**: `retain_addresses` (o `orders` marca os endereços de pedidos com nota fiscal para a guarda legal).

| Domínio | Na execução |
| --- | --- |
| `sellers` | Vitrine `closed` (nome e `url_name` reservados, CNPJ mascarado), identidade visual e endereço do ateliê apagados, equipe e convites removidos (com `sellers.team.member_changed.v1`), conferências apagadas |
| `catalog` | Anúncios `withdrawn` e sem fotos; perfil do diretório apagado |
| `orders` | Índice `ACC#` e primeiro nome nas vendas apagados; pedidos e vendas ficam |
| `support` | Chamados com venda: "Cliente excluído"; sem venda: apagados |
| `reviews` | Avaliação publicada como "Um usuário" (D1), sem cidade, UF e ligação com conta e venda |
| `customers` | Perfil e favoritos apagados |
| `notifications` | Aparelhos, tokens de push e preferências apagados |
| `media`, `shipping`, `checkout` | Só confirmam: não têm índice por conta (pendência P20 para os envios da vitrine) |

## Exportação de dados (história 41)

| Domínio | Seção | O que escreve no preparo |
| --- | --- | --- |
| `orders` | `consumidor/pedidos` | `pedidos` (o pedido e as vendas como guardados), `notas_fiscais` (hoje `partial`, sem emissor), `address_refs` |
| `orders` | `lojista/financeiro` | `vendas`, pela lista `SELLER_SALE_FIELDS` (nada de quem comprou) |
| `reviews` | `consumidor/avaliacoes` | `avaliacoes`, com fotos e vídeos como arquivos |
| `support` | `consumidor/atendimento` | `chamados`, com o resumo da Caipora e as mensagens |
| `customers` | `consumidor/dados-pessoais` | `perfil` (a partição `ACC#<conta>` inteira) |
| `notifications` | `consumidor/dados-pessoais` | `avisos` (preferências e aparelhos, sem o token de push) |
| `sellers` | `lojista/vitrine` | `vitrine`, `equipe` (reduzida), `conferencias` (tipo e data), `address_refs` (o ateliê) |
| `catalog` | `lojista/anuncios` | `anuncios` (todas as situações), `perfil_do_diretorio` |

Cada domínio consome `identity.privacy.export.v1` na função `privacy` e responde `<domínio>.privacy.exported.v1` (só contagens). Decisões no [ADR 0009](adr/0009-exportacao-de-dados.md).
