# Ambiente local

Dois jeitos de rodar o `saci-commerce` na máquina, com **o mesmo código Rust** das Lambdas:

| | Servidor de desenvolvimento | LocalStack |
| --- | --- | --- |
| Para | Usar a **interface** contra o back-end real; desenvolver e depurar serviços | Conferir a **infraestrutura**: os mesmos stacks Terraform da nuvem, API Gateway, autorizador da plataforma, filas, streams |
| Precisa de | Rust | Docker, token do LocalStack, o ambiente local do `saci-boiuna` |
| Sobe em | segundos (`task dev`) | minutos (`task local:deploy`) |
| Dados | em memória, sementes a cada início | DynamoDB do LocalStack, sementes pela função `migrate` |
| Identidade e pagamentos | sandbox em processo (`/v1/identity`, `/v1/payments`) | sandbox nas funções (tabela `saci-local-sandbox`); tokens emitidos com `saci-devtools` |

O pedido "do seu jeito" (história 08) de ponta a ponta, com a Caipora e duas contas ao mesmo tempo: `saci-sume/ferramentas/ambiente-local/ambiente-local.md`, seção 10, e `subir-ambiente-local.ps1 -Caipora` (ou `-Caipora -SemChave`, sem o Gemini).

## Interface + back-end local (servidor de desenvolvimento)

```bash
# terminal 1: o back-end (http://localhost:8787)
task dev                                  # ou: cargo run -p saci-commerce-dev

# terminal 2: a interface (sem .env ela já aponta para http://localhost:8787)
cd ../saci-interface && npm run web       # http://localhost:8081
```

A interface simula na própria máquina, por padrão, o `finance` e o `assistant`; o resto vem deste servidor. Com o `saci-finance` no ar (abaixo), use `EXPO_PUBLIC_MOCKS=assistant` na interface. Para mudar isso, ou liberar as fotos das sementes, copie [`interface.env.example`](interface.env.example) para `saci-interface/.env`. O guia de tudo junto (identity, commerce, interface e LocalStack) está em `saci-sume/ambiente-local.md`.

O servidor faz o papel de toda a borda: CORS para o site do Expo, autenticação equivalente ao autorizador da plataforma (JWT ES256, papéis de vitrine lidos das concessões que o `sellers` grava, guest token do checkout), o `cdn.` e o `files.` (envio direto de imagens, fotos publicadas, etiquetas assinadas) e os layouts de `domains/content/layouts`.

### Com o saci-identity de verdade

Com o `saci-identity-dev` no ar (`task dev` no `saci-identity`, porta 8788), suba este servidor com `SACI_DEV_IDENTITY_URL=http://localhost:8788`: `/v1/identity/*` passa a ser repassado a ele (cadastro, sessões, MFA, pedidos do titular), os alvos internos `identity` (cofre) e `kyc` vão para `/internal/{alvo}` dele, e o `Authorization` é conferido com a chave pública das sessões dele. O resto (assistant e, sem as pontes abaixo, payments e finance) continua no sandbox. As contas de exemplo são as mesmas; o perfil passa a vir com e-mail e celular **mascarados**, como o cofre devolve. Detalhes em `saci-identity/local-env/README.md` e `src/identity_bridge.rs`.

### Com o saci-payments de verdade

Com o `saci-payments-dev` no ar (`task dev` no `saci-payments`, porta 8789), suba este servidor também com `SACI_DEV_PAYMENTS_URL=http://localhost:8789`: `/v1/payments/*` (`pay.`) passa a ser repassado a ele com a conta já conferida aqui (`x-saci-dev-account`, o papel do contexto do autorizador), o alvo interno `payments` (`charge`, `charge_status`) vai para `/internal/payments` dele, os eventos `payments.*` chegam ao barramento daqui por `POST /dev/events` e `checkout.order.abandoned.v1` vai para lá. O `client-config` passa a apontar a tokenização para o PSP simulado de lá (`http://localhost:8789/psp/sandbox/tokens`). Detalhes em `saci-payments/local-env/README.md` e `src/payments_bridge.rs`.

### Com o saci-finance de verdade

Com o `saci-finance-dev` no ar (`task dev` no `saci-finance`, porta 8790), suba este servidor também com `SACI_DEV_FINANCE_URL=http://localhost:8790`: `/v1/finance/*` passa a ser repassado a ele com a conta **e o papel na vitrine** conferidos aqui (`x-saci-dev-account`, `x-saci-dev-storefront`, `x-saci-dev-role`: o Financeiro é só da pessoa responsável), o alvo interno `finance` (`sale_payment`, os valores da venda no painel) vai para `/internal/finance` dele, os eventos que ele assina (`payments.*`, `orders.sale.delivered.v1`, `orders.return.opened.v1`, `orders.return.closed.v1`, `shipping.label.purchased.v1`) são entregues em `POST /dev/events` de lá, e `finance.payout.sent.v1` chega aqui (o `orders` marca as vendas como `invoiced`). O finance busca as vendas de cada pedido pago em `POST /internal/orders` daqui (`sales_for_finance`, só de `127.0.0.1`). Detalhes em `saci-finance/local-env/README.md` e `src/finance_bridge.rs`.

### Com o saci-assistant de verdade (a Caipora)

Com o `saci-assistant-dev` no ar (`task dev` no `saci-assistant`, porta 8791; história 07), suba este servidor também com `SACI_DEV_ASSISTANT_URL=http://localhost:8791`:

- `/v1/assistant/*` passa a ser repassado a ele **em fluxo**: cada evento do SSE chega à interface assim que sai de lá, sem esperar o fim da resposta. A conta conferida aqui vai em `x-saci-dev-account`; um `x-saci-dev-*` vindo do cliente é descartado.
- O alvo interno `assistant` (`handoff_details`, o repasse para a vitrine) continua no sandbox: a Caipora não implementa essa operação (ela encaminha ao atendimento por rota interna). Repassá-lo atrasava o barramento (P-48 da história 08).
- Ele chama aqui, só de `127.0.0.1`, `POST /internal/catalog` (`public_listings`, `listing_details` e `search_internal`, este atendido pela busca), `POST /internal/orders` (`purchase_signals`) e `POST /internal/customers` (`favorite_ids`, `personalization`).
- Os eventos que ele assina (`catalog.listing.*`, `catalog.stock.changed.v1`, `checkout.order.confirmed.v1`, `identity.privacy.execute.v1`) são entregues em `POST /dev/events` de lá, e os `assistant.*` dele entram aqui pelo mesmo caminho.

Na interface, tire `assistant` de `EXPO_PUBLIC_MOCKS` (ver `interface.env.example`). Para conferir a ponte sem o `saci-assistant` (servidor falso com SSE a 1 s por evento): `cargo build -p saci-commerce-dev && node local-env/scripts/assistant-bridge-check.mjs`. Detalhes em `saci-assistant/local-env/README.md` e `src/assistant_bridge.rs`.

### Contas de exemplo

Senha de todas: `feira-de-exemplo`. Código de verificação (confirmação do contato, troca de contato, recuperação de senha): `123456`. A entrada aceita o e-mail ou o celular (`+5585988887777`, a conta de quem compra); o CPF não serve para entrar. Uma conta nova (cadastro com nome, e-mail ou celular e senha, sem CPF) abre na hora. O CPF completo de cada conta **aparece no terminal quando o servidor sobe**: no repositório ficam só os 9 primeiros dígitos (`sandbox/demo-accounts.json`), para nenhum CPF válido ficar escrito no código (a varredura de CPF da plataforma reprovaria). São os mesmos CPFs dos mocks da interface.

| Conta | Começo do CPF | Papel |
| --- | --- | --- |
| Marina (quem compra) | `529.982.247` | Compras, endereço, cartão salvo |
| Helena (responsável) | `390.533.447` | Dona do **Ateliê Barro Vivo** (`/artesaos/barro-vivo`): painel, vendas, chamados, equipe |
| Joana (equipe) | `714.602.380` | Equipe do Barro Vivo com `anuncios` e `pedidos` |

### Sandbox de pagamento

| Cartão | Resultado |
| --- | --- |
| Final `0002` (ex.: `4000 0000 0000 0002`) | Recusado (402 `card-declined`) |
| Qualquer outro válido (ex.: `4111 1111 1111 1111`) | Aprovado |
| Pix | Pago automaticamente 20 s depois (a tela de Pix vê `paid` ao consultar); antes disso, `POST /dev/orders/{id}/pix/expire` vence o Pix |

### Outras simulações

| Rota (só no servidor de desenvolvimento) | Para |
| --- | --- |
| `POST /dev/assistant/handoffs` `{ "storefront_id", "first_name", "message" }` | A Caipora passar uma conversa para a vitrine (abre um chamado) |
| `POST /dev/carrier/sandbox` `{ "event_id", "tracking_code", "status": "delivered" }` | A transportadora avisar uma entrega (assinado pelo servidor) |
| `GET /dev/health` | Saúde |

### Personalização de compras (história 08)

Só de `127.0.0.1` (ou `::1`), mesmo com `SACI_DEV_BIND=0.0.0.0`. Detalhes em `src/simulations.rs`.

| Rota | Para |
| --- | --- |
| `POST /dev/orders/customizations/{id}/expire` | Vencer agora o prazo do pedido (72 h do artesão ou 120 h de quem pediu): fecha, apaga a imagem e avisa o outro lado |
| `POST /dev/orders/customizations/sweep` | Rodar agora a varredura de 15 minutos |
| `GET /dev/notifications?account=<id>` | Os últimos avisos (até 200) que sairiam para a conta, do mais novo ao mais antigo |
| `POST /dev/orders/{id}/pix/expire` | Vencer o Pix do pedido no sandbox (com `SACI_DEV_PAYMENTS_URL`, use a rota igual do `saci-payments-dev`) |
| `POST /dev/reset` | Apagar tudo e aplicar as sementes de novo; com `SACI_DEV_ASSISTANT_URL`, também o `POST /dev/reset` do `saci-assistant-dev` (conversas, rascunhos e imagens). A resposta diz `assistant`: `reset`, `failed` ou `off` |

- Cada conta ganha um **aparelho virtual** (as de exemplo ao subir; as novas no primeiro pedido com sessão): os avisos passam pelo enviador do sandbox, que só os registra, e aparecem em `GET /dev/notifications`.
- `SACI_DEV_TODAY=2026-12-24` faz `orders` e `checkout` começarem nesse dia, na hora atual: prazos em dias úteis (calendário da ANBIMA) perto de feriados. Com essa data, a postagem de 12 dias úteis de produção cai em 15/01/2027, sem contar o 25/12 e o 1º/01.
- Com `SACI_DEV_ASSISTANT_URL`, o `saci-assistant-dev` também chama o alvo `media` daqui (envio e conferência da imagem); as imagens saem por `/dev/files/customizations/…` com endereço assinado de 5 minutos.

Compra (#35): sem conta, o contato é confirmado antes de pagar (`POST /v1/identity/guest-contact-verifications` e `/{id}/confirm`, código `123456`); sem isso, `contact-verification-required`. Com `SACI_DEV_IDENTITY_URL`, o `saci-identity-dev` manda os eventos `identity.*` para o `POST /dev/events` daqui, e é assim que os pedidos de visitante chegam à conta.

KYC do sandbox (como o `kyc-gateway` do `saci-identity`, ADR 0010: a conferência responde na hora e a divergência só baixa a nota de fraude, lida em `fraud_score`): nascimento de menor de 18 anos → `underage` (a única recusa); conta sem CPF → `document-required`; nascimento em 1º de janeiro → nota com `birth_date` 0; CNPJ começando por `00` → `cnpj_active` 0, por `99` → `qsa_name` 0, por `88` → `address` 0, por `77` → `company_age` 0 (empresa aberta há menos de 30 dias).

### Atendimento a quem compra (história 09)

Ao subir (e no `POST /dev/reset`), a Marina ganha **um pedido de cada situação**, com números `4900NN` e datas contadas de agora: aguardando pagamento, pago, em produção, personalizado em produção, enviado, atrasado, entregue hoje, há 7 dias e há 8 dias, personalizado entregue e personalizado pago, com a produção por começar. Todos do Ateliê Barro Vivo, para a Helena ver o outro lado. Só de `127.0.0.1`. Detalhes em `src/support_simulations.rs`.

| Rota | Para |
| --- | --- |
| `GET /dev/support/examples` | Situação, id e número dos pedidos de exemplo |
| `POST /dev/support/examples?account=<id>` | Criar outra remessa (sem `account`, para a Marina) |
| `POST /dev/clock/advance` `{ "days", "hours", "minutes" }` | Adiantar o relógio de `orders`, `checkout` e `support` e rodar as varreduras: avisos de 50% e 80% do prazo, vencimento, lembrete de postagem, fim da etiqueta |
| `POST /dev/support/sweep` | Rodar as varreduras sem mexer no relógio |
| `POST /dev/support/service-hours` `{ "from", "to", "closed_dates", "closed_today" }` | Trocar o horário da equipe; sem corpo, volta ao de `domains/support/config/regras.yaml` |
| `POST /dev/orders/{id}/ship` e `/deliver` | Enviar ou entregar agora todas as vendas do pedido |
| `POST /dev/orders/{id}/return/posted` e `/received` | A transportadora recebe a devolução ou a entrega à vitrine (pelo webhook assinado) |
| `POST /dev/orders/{id}/return/expire` | Vencer o prazo de postagem: na primeira vez corre outro igual, na segunda a devolução se encerra |

- O relógio só anda para a frente, e só o de `orders`, `checkout` e `support`. Sessões, envio de imagens e o `saci-finance-dev` seguem a hora de verdade. `POST /dev/reset` não o volta: reinicie o servidor.
- O arquivo `regras.yaml` é relido quando muda, sem reiniciar.
- Um evento que um consumidor ainda não pode tratar volta à fila local até 5 vezes, como no SQS.
- Integração sem modelo, por critério de aceitação (prazos, aceite com o payments fora, 1.000 protocolos em paralelo, cancelar x enviar, regras recarregadas, repasse retido): `node local-env/scripts/atendimento-e2e.mjs`. Sobe os servidores em portas próprias (18787 a 18791); compile antes os dev do `saci-commerce`, do `saci-payments` e do `saci-finance`.
- A jornada inteira (compra, protocolo, aceite, postagem, estorno, repasse), com o `saci-payments-dev`, o `saci-finance-dev` e a Caipora: `node local-env/aceitacao/atendimento.mjs fake`, no `saci-assistant`.

### Teste ponta a ponta

```bash
task dev            # terminal 1
task dev:e2e        # terminal 2: 90 verificações pelos caminhos da interface
```

O roteiro (`scripts/dev-e2e.mjs`) cobre vitrine aberta, conta, compra com cartão, recusa, Pix, compra sem conta, painel, anúncio com foto pela esteira, vendas, etiqueta, entrega pela transportadora, equipe e chamados.

### Interface e contratos

A interface segue os contratos de `saci-contracts` e confere os tipos no `npm run typecheck` (`src/types/contractConformance.ts`). As divergências levantadas em `saci-contracts/docs/divergencias-da-interface.md` foram resolvidas na integração (#18): listas em `{ items }`, `next_cursor` ausente na última página, `If-Match` nas edições da vitrine e do anúncio, pacotes por vitrine nas compras e a confirmação da troca de contato.

Logotipo e capa enviados no servidor local saem em `http://localhost:8787/dev/cdn/...`. Fora da nuvem (ambiente `local` da interface), a origem do back-end local entra na lista de mídia confiável (S-22), então eles aparecem; na nuvem, só `https` em `cdn.saci.art.br`.

## LocalStack (a infraestrutura de verdade)

```bash
cd ../saci-boiuna && task local:up local:deploy && cd -   # plataforma: API Gateway, autorizador, barramento, buckets
task local:deploy                                          # compila os 10 domínios e aplica os stacks com envs/local.tfvars
task local:smoke                                           # rotas pelo API Gateway local, com o autorizador da plataforma
```

`local:deploy` aplica `infra/aws/stacks/shared` e, na ordem das dependências das migrações, `sellers → catalog → media → shipping → orders → checkout → customers → reviews → support → notifications`. As sementes rodam pela função `migrate` de cada domínio (`aws_lambda_invocation`).

Diferenças do LocalStack em relação à nuvem: sem VPC nem KMS (como o resto da plataforma no local), verificação de malware desligada (`malware_scan = "none"`: a notificação do S3 dispara a esteira), guest token assinado com a chave de desenvolvimento da plataforma (no SSM) em vez do KMS, e etiquetas com assinatura de desenvolvimento.

## Problemas comuns

| Sintoma | Causa provável |
| --- | --- |
| `failed to run custom build command for aws-lc-sys` (Windows) | Falta o NASM: use `AWS_LC_SYS_PREBUILT_NASM=1` (o `Taskfile.yml` já define) |
| `Uma política de Controle de Aplicativo bloqueou este arquivo` | O Controle Inteligente de Aplicativos do Windows bloqueou um executável recém-compilado; rode de novo ou libere a pasta `target/` |
| CORS recusado no site | A origem do Expo não está em `SACI_DEV_ORIGINS` (padrão: `localhost:8081` e `localhost:19006`) |
| `ParameterNotFound` no `local:deploy` | O ambiente local do `saci-boiuna` não foi aplicado |
