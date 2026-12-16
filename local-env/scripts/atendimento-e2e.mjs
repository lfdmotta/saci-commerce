#!/usr/bin/env node
// Integração do atendimento a quem compra (história 09, tarefa 47), pelos
// servidores locais e sem modelo: o script faz o papel da Caipora e chama
// `POST /internal/support`, como ela. O dinheiro é o do saci-payments-dev e do
// saci-finance-dev.
//
//   cargo build -p saci-commerce-dev     # e o mesmo no saci-payments e no saci-finance
//   node local-env/scripts/atendimento-e2e.mjs
//
// Sobe os servidores em portas próprias (SACI_E2E_PORT, padrão 18787, e as
// quatro seguintes) e os derruba no fim. São dois commerces: um com o payments e
// o finance de verdade, para as compras; outro com o sandbox, para os pedidos de
// exemplo, que o payments não conhece. Entre o commerce e o payments fica um
// repassador que o script desliga, para o estorno encontrar o payments fora do
// ar. No fim, um quadro mostra cada critério de aceitação coberto.
import { spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const CODE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
const PORT = Number(process.env.SACI_E2E_PORT ?? 18787);
const [MONEY, PROXY, PAY, FINANCE, SANDBOX] = [0, 1, 2, 3, 4].map((n) => `http://127.0.0.1:${PORT + n}`);
/** O commerce em uso: `MONEY` ou `SANDBOX`. */
let BASE = MONEY;
const TIGELAS = 'lst_01M6A6FT00T7A3XNBF6AV1RE3Q';
const CANECA = 'lst_01M6A6FT00CANECA0BV0000001';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const uuid = () => crypto.randomUUID();

// --- conferências -----------------------------------------------------------

/** CA em curso e o que cada um já conferiu. */
let current = '';
const report = new Map();

function check(name, cond, detail) {
  const line = report.get(current);
  line[cond ? 'ok' : 'failed'] += 1;
  if (cond) return console.log(`  ok    ${name}`);
  console.log(`  FALHA ${name}`, detail === undefined ? '' : JSON.stringify(detail).slice(0, 700));
}

async function section(ca, title, base, run) {
  current = ca;
  await use(base);
  if (!report.has(ca)) report.set(ca, { title, ok: 0, failed: 0 });
  console.log(`\n== ${ca}. ${title}`);
  try {
    await run();
  } catch (e) {
    check('roteiro completo', false, e.message);
  }
}

// --- servidores -------------------------------------------------------------

const children = [];
const exe = process.platform === 'win32' ? '.exe' : '';

async function start(repo, port, url, env, name = repo) {
  const logs = path.join(CODE, 'saci-commerce/local-env/.data');
  fs.mkdirSync(logs, { recursive: true });
  const out = fs.openSync(path.join(logs, `e2e-${name}.log`), 'w');
  const child = spawn(path.join(CODE, repo, 'target/debug', `${repo}-dev${exe}`), [], {
    cwd: path.join(CODE, repo),
    env: { ...process.env, SACI_DEV_PORT: String(port), ...env },
    stdio: ['ignore', out, out],
  });
  children.push(child);
  for (let n = 0; n < 150; n += 1) {
    if (child.exitCode !== null) throw new Error(`${repo} saiu: porta ${port} ocupada?`);
    try { if ((await fetch(url)).ok) return; } catch { /* ainda subindo */ }
    await sleep(200);
  }
  throw new Error(`${repo} não respondeu em ${url}`);
}

/** O payments visto pelo commerce: com `down`, responde 503 sem repassar. */
const payments = { down: false, refunds: 0 };
const proxy = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', async () => {
    const body = Buffer.concat(chunks);
    if (body.includes('"op":"refund"')) payments.refunds += 1;
    if (payments.down) return res.writeHead(503, { 'content-type': 'application/json', 'content-length': 2 }).end('{}');
    try {
      const headers = Object.fromEntries(Object.entries(req.headers).filter(([k]) => !['host', 'connection', 'content-length', 'transfer-encoding'].includes(k)));
      const r = await fetch(PAY + req.url, { method: req.method, headers, body: body.length ? body : undefined });
      const bytes = Buffer.from(await r.arrayBuffer());
      res.writeHead(r.status, { 'content-type': r.headers.get('content-type') ?? 'application/json', 'content-length': bytes.length }).end(bytes);
    } catch {
      res.writeHead(502).end();
    }
  });
});

async function up() {
  await new Promise((ok, fail) => proxy.once('error', fail).listen(PORT + 1, '127.0.0.1', ok));
  const events = `${MONEY}/dev/events`;
  await start('saci-payments', PORT + 2, `${PAY}/v1/payments/client-config`, { SACI_DEV_PUBLIC_URL: PAY, SACI_DEV_EVENTS_URL: events, SACI_DEV_PIX_AUTO_PAY_SECS: '1' });
  await start('saci-finance', PORT + 3, `${FINANCE}/dev/health`, { SACI_DEV_COMMERCE_URL: MONEY, SACI_DEV_PAYMENTS_URL: PAY, SACI_DEV_EVENTS_URL: events, SACI_DEV_PAYOUT_EVERY_SECS: '0' });
  await start('saci-commerce', PORT, `${MONEY}/v1/catalog/categories`, { SACI_DEV_PUBLIC_URL: MONEY, SACI_DEV_PAYMENTS_URL: PROXY, SACI_DEV_FINANCE_URL: FINANCE });
  await start('saci-commerce', PORT + 4, `${SANDBOX}/v1/catalog/categories`, { SACI_DEV_PUBLIC_URL: SANDBOX }, 'commerce-sandbox');
}

function down() {
  for (const child of children) child.kill();
  proxy.close();
}

// --- chamadas ---------------------------------------------------------------

async function call(method, url, { body, token, claim, idem, accept = 'application/json' } = {}) {
  const res = await fetch(url.startsWith('http') ? url : BASE + url, {
    method,
    headers: {
      Accept: accept, 'X-Client': 'web/0.1.0',
      ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
      ...(claim ? { 'X-Case-Claim': claim } : {}),
      ...(idem ? { 'Idempotency-Key': idem } : {}),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const bytes = Buffer.from(await res.arrayBuffer());
  let json;
  try { json = JSON.parse(bytes.toString()); } catch { /* PDF ou vazio */ }
  return { status: res.status, json, bytes };
}

/** Operação interna: o corpo, ou `{ error }` com o código da recusa. */
async function op(target, name, payload) {
  const r = await call('POST', `/internal/${target}`, { body: { op: name, payload } });
  return r.json?.ok ?? { error: r.json?.error?.code ?? r.status };
}
const dev = (url, body) => call('POST', `/dev/${url}`, { body: body ?? {} });

async function until(what, load, ok, ms = 20000) {
  const limit = Date.now() + ms;
  let last;
  do {
    last = await load();
    if (ok(last)) return last;
    await sleep(150);
  } while (Date.now() < limit);
  throw new Error(`${what}: ${JSON.stringify(last)?.slice(0, 500)}`);
}

const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
/** Id como o da plataforma: 10 letras da hora e 16 sorteadas. */
function newId(prefix) {
  const now = Date.now();
  const time = Array.from({ length: 10 }, (_, i) => ALPHABET[Math.floor(now / 32 ** (9 - i)) % 32]);
  return `${prefix}_${time.join('')}${[...crypto.randomBytes(16)].map((b) => ALPHABET[b % 32]).join('')}`;
}
const VERSIONS = { config_version: 'e2e', context_version: 'e2e' };

let buyer;
let other;

async function login(who) {
  const r = await call('POST', '/v1/identity/sessions', { body: { login: who, password: 'feira-de-exemplo', client: 'web' } });
  return { token: r.json.access_token, id: r.json.account?.id ?? r.json.account_id };
}

/** Passa a usar um dos commerces, com as contas dele. */
async function use(base) {
  BASE = base;
  buyer = await login('marina@exemplo.com.br');
  other = await login('helena@barrovivo.exemplo');
  if (!buyer.id) throw new Error('sem a conta da Marina');
  await dev('support/service-hours', { from: '00:00', to: '23:59' });
}

/** Um atendimento, pelo caminho da Caipora. */
class Case {
  constructor(opened, owner) { this.owner = owner; this.take(opened); }

  static async open(kind, order) {
    const owner = { account_id: buyer.id };
    const opened = await op('support', 'open_case', { case_id: newId('cas'), conversation_id: newId('cnv'), owner, kind, ...(order ? { order_id: order } : {}), ...VERSIONS });
    if (opened.error) throw new Error(`open_case: ${opened.error}`);
    return new Case(opened, owner);
  }

  take(answer) {
    this.card = answer.case ?? answer;
    this.id = this.card.case_id ?? this.card.id ?? this.id;
    this.solutions = answer.solutions ?? [];
    this.last = answer;
    return answer;
  }

  async evaluate(report) {
    return this.take(await op('support', 'evaluate', { case_id: this.id, owner: this.owner, report, steps: 1, ...VERSIONS }));
  }

  offer(type) {
    const found = this.solutions.find((s) => s.type === type);
    if (!found) throw new Error(`sem ${type}: ${JSON.stringify(this.last).slice(0, 400)}`);
    return found;
  }

  accept(offer, { idem = uuid(), token = buyer.token, version = offer.version } = {}) {
    return call('POST', `/v1/support/cases/${this.id}/solutions/${offer.id}/accept`, { token, idem, body: { version } });
  }

  async view(token = buyer.token) { return (await call('GET', `/v1/support/cases/${this.id}`, { token })).json; }

  resolved() { return until('atendimento encerrado', () => this.view(), (c) => c?.status === 'resolved'); }

  /** Uma foto de evidência de verdade, pelo envio assinado do `media`. */
  async photo() {
    const bytes = fs.readFileSync(path.join(CODE, 'saci-assistant/local-env/fixtures/imagens-personalizacao/fotografia-sem-transparencia.jpg'));
    const sent = await op('media', 'create_case_upload', { case_id: this.id, content_type: 'image/jpeg', content_length: bytes.length, checksum_sha256: crypto.createHash('sha256').update(bytes).digest('base64') });
    if (sent.error) return sent;
    await fetch(sent.upload_url, { method: 'PUT', headers: sent.upload_headers, body: bytes });
    const end = await until('foto conferida', () => op('media', 'case_upload_status', { case_id: this.id, upload_id: sent.upload_id }), (r) => ['ready', 'rejected', 'failed'].includes(r.status));
    return { ...end, upload_id: sent.upload_id };
  }
}

/** Os pedidos de exemplo recém-criados, por situação. */
async function examples() {
  const r = await call('POST', `/dev/support/examples?account=${buyer.id}`);
  return Object.fromEntries(r.json.items.map((e) => [e.situation, e.order_id]));
}

/** Compra com cartão pelo checkout. */
async function buy(listing) {
  const piece = (await call('GET', `/v1/catalog/listings/${listing}`)).json;
  const quote = await call('POST', '/v1/shipping/quotes', { body: { postal_code: '60175047', storefronts: [{ artisan_id: piece.artisan.id, items: [{ listing_id: listing, quantity: 1 }] }] } });
  const cfg = (await call('GET', '/v1/payments/client-config')).json;
  const card = (await call('POST', `${cfg.tokenize_url}?appId=${encodeURIComponent(cfg.public_key)}`, { body: { type: 'card', card: { number: '4111111111111111', holder_name: 'MARINA', exp_month: 12, exp_year: 2030, cvv: '123' } } })).json;
  const r = await call('POST', '/v1/checkout', {
    token: buyer.token, idem: uuid(),
    body: {
      items: [{ listing_id: listing, quantity: 1 }],
      shipping_address: { kind: 'brasil', recipient: 'Marina', postal_code: '60175047', street: 'Rua A', number: '10', city: 'Fortaleza', state: 'CE' },
      payment: { method: 'credito', card_token: card.id },
      expected_total: { amount: piece.price.amount + quote.json.items[0].price.amount, currency: 'BRL' },
    },
  });
  if (r.status !== 201 || r.json.order.status !== 'paid') throw new Error(`compra: ${r.status} ${r.bytes}`);
  const order = r.json.order;
  const sales = await op('orders', 'sales_for_finance', { order_id: order.id });
  const sale = (sales.sales ?? sales.items)[0].sale_id;
  const money = async () => (await call('GET', `${FINANCE}/dev/sales/${sale}`)).json;
  await until('venda no finance', money, (s) => s?.sale_id);
  return { ...order, sale, money };
}

const offered = (c) => c.solutions.map((s) => s.type);
const status = async (order) => (await call('GET', `/v1/orders/me/purchases/${order}`, { token: buyer.token })).json;

// --- critérios --------------------------------------------------------------

async function withdrawal() {
  const ex = await examples();
  for (const [name, ok] of [['entregue-hoje', true], ['entregue-ha-7-dias', true], ['entregue-ha-8-dias', false], ['personalizado-entregue', true]]) {
    const c = await Case.open('withdrawal', ex[name]);
    const out = await c.evaluate({ kind: 'withdrawal', order_id: ex[name] });
    check(`${name}: ${ok ? 'devolução oferecida, sem motivo nem foto' : 'fora do prazo, com a explicação'}`, ok
      ? offered(c).includes('return_refund') && out.missing.length === 0
      : !offered(c).includes('return_refund') && out.explanation?.code === 'withdrawal_expired', out);
  }
}

async function complaint() {
  const order = await buy(CANECA);
  await dev(`orders/${order.id}/ship`);
  await dev(`orders/${order.id}/deliver`);
  const c = await Case.open('complaint', order.id);
  let out = await c.evaluate({ kind: 'complaint', order_id: order.id });
  check('o servidor diz o que falta no relato', out.missing?.length > 0 && c.solutions.length === 0, out);
  const photo = await c.photo();
  check('foto de evidência aceita', photo.status === 'ready', photo);
  const told = { kind: 'complaint', reason: 'not_as_described', order_id: order.id, items: [{ listing_id: CANECA, quantity: 1 }], description: 'A caneca chegou azul, e no anúncio ela é verde.', upload_ids: [photo.upload_id] };
  out = await c.evaluate(told);
  check('devolução e abatimento dentro da alçada', ['partial_refund', 'return_refund'].every((t) => offered(c).includes(t)), out);
  const partial = c.offer('partial_refund');
  check('abatimento de até 30% da peça e R$ 100,00', partial.amount.amount > 0 && partial.amount.amount <= Math.min(10000, order.subtotal.amount * 0.3), partial);
  const r = await c.accept(partial);
  check('abatimento aceito', r.status === 200, r.json);
  const sale = await until('abatimento no finance', order.money, (s) => s.refunded === partial.amount.amount && !s.return_open);
  check('só a parte combinada volta', sale.refunded === partial.amount.amount, sale);
  await c.resolved();

  const ex = await examples();
  const late = await Case.open('complaint', ex.atrasado);
  await late.evaluate({ kind: 'complaint', reason: 'not_received', order_id: ex.atrasado });
  check('não chegou e venceu o prazo: solução sem foto', late.solutions.length > 0, late.last);
  const alone = await Case.open('complaint', ex['entregue-hoje']);
  const team = await alone.evaluate({ ...told, order_id: ex['entregue-hoje'], items: [{ listing_id: TIGELAS, quantity: 1 }], upload_ids: undefined, photo_unavailable: true });
  check('sem como mandar foto: a equipe decide', alone.solutions.length === 0 && team.case?.status === 'escalated', team);
}

async function acceptOnce() {
  const order = await buy(TIGELAS);
  const c = await Case.open('cancellation', order.id);
  await c.evaluate({ kind: 'cancellation', order_id: order.id });
  const offer = c.offer('cancellation');
  const stale = await c.accept(offer, { version: offer.version + 1 });
  check('versão que a pessoa não viu é recusada', stale.status === 409, stale.json);
  const before = payments.refunds;
  payments.down = true;
  const idem = uuid();
  const first = await c.accept(offer, { idem });
  check('com o payments fora, o aceite vale', first.status < 300, first.json);
  const again = await c.accept(offer, { idem });
  check('repetir o pedido devolve o mesmo resultado', again.status === first.status, [first.status, again.status, again.json]);
  const second = await c.accept(offer);
  check('outro toque devolve o aceite que já existe', second.status === 200 && second.json.protocol === first.json.protocol, second.json);
  await dev('support/sweep');
  check('o dinheiro ainda não voltou, e o pedido foi tentado', (await order.money()).refunded === 0 && payments.refunds > before);
  payments.down = false;
  await until('estorno na volta do payments', async () => { await dev('clock/advance', { minutes: 10 }); return order.money(); }, (s) => s.refunded === order.total.amount, 30000);
  await c.resolved();
  await dev('clock/advance', { minutes: 30 });
  await sleep(500);
  check('estornado uma vez só, no valor inteiro', (await order.money()).refunded === order.total.amount, await order.money());
}

async function protocols() {
  const made = await Promise.all(Array.from({ length: 1000 }, () => Case.open('complaint')));
  const unique = new Set(made.map((c) => c.card.protocol));
  check('1.000 aberturas em paralelo, 1.000 protocolos distintos', unique.size === 1000, unique.size);
  check('todos no formato AAAAMMDD-NNNNNNNN', [...unique].every((p) => /^\d{8}-\d{8}$/.test(p)));
}

async function receipts() {
  const ex = await examples();
  const c = await Case.open('cancellation', ex.pago);
  await c.evaluate({ kind: 'cancellation', order_id: ex.pago });
  const r = await c.accept(c.offer('cancellation'));
  check('comprovante já na resposta do aceite', r.status === 200 && JSON.stringify(r.json).includes('receipt'), r.json);
  const view = await c.view();
  check('cancelamento com protocolo, e o comprovante na ficha', view.receipts.length >= 1 && view.protocol === c.card.protocol, view.receipts);
  const n = view.receipts[0].number ?? 1;
  const one = await call('GET', `/v1/support/cases/${c.id}/receipts/${n}`, { token: buyer.token });
  const two = await call('GET', `/v1/support/cases/${c.id}/receipts/${n}`, { token: buyer.token });
  check('o comprovante não muda', one.status === 200 && one.bytes.equals(two.bytes), one.json);
  const pdf = await call('GET', `/v1/support/cases/${c.id}/receipts/${n}?format=pdf`, { token: buyer.token, accept: 'application/pdf' });
  check('em PDF', pdf.bytes.subarray(0, 5).toString() === '%PDF-', pdf.status);
}

async function lookup() {
  const c = await Case.open('complaint', (await examples())['entregue-hoje']);
  const list = await call('GET', '/v1/support/me/cases', { token: buyer.token });
  check('na lista da conta', list.json.items.some((i) => i.protocol === c.card.protocol), list.json.items[0]);
  const view = await c.view();
  check('com a ficha e a linha do tempo', view.timeline?.length >= 1, view);
  const foreign = await call('GET', `/v1/support/cases/${c.id}`, { token: other.token });
  check('outra conta não abre', foreign.status === 404, foreign.json);
  const guest = await op('support', 'request_human', { case_id: newId('cas'), conversation_id: newId('cnv'), owner: {}, trigger: 'customer', steps: 1, ...VERSIONS });
  const card = guest.case ?? guest;
  const claim = guest.claim_code ?? card.claim_code;
  const found = await call('POST', '/v1/support/cases/lookup', { body: { protocol: card.protocol }, claim });
  check('sem conta: protocolo e código juntos abrem', found.status === 200 && found.json.protocol === card.protocol, found.json ?? guest);
  const wrong = await call('POST', '/v1/support/cases/lookup', { body: { protocol: card.protocol }, claim: 'AAAA-BBBB-CCCC' });
  const missing = await call('POST', '/v1/support/cases/lookup', { body: { protocol: '20200101-00000000' }, claim: 'AAAA-BBBB-CCCC' });
  check('código errado e protocolo que não existe: a mesma resposta', wrong.status === 404 && missing.status === 404 && wrong.json.code === missing.json.code && wrong.json.message === missing.json.message, [wrong.json, missing.json]);
}

async function record() {
  const ex = await examples();
  const id = ex['entregue-hoje'];
  const c = await Case.open('complaint', id);
  await c.evaluate({ kind: 'complaint', reason: 'defective', order_id: id, items: [{ listing_id: TIGELAS, quantity: 1 }], description: 'Chegou quebrada. Meu CPF é 123.456.789-00 e o fone (85) 98765-1234.', photo_unavailable: true });
  const sent = await call('POST', `/v1/support/cases/${c.id}/messages`, { token: buyer.token, idem: uuid(), body: { text: 'Meu e-mail é ana@exemplo.com e o cartão 4111 1111 1111 1111.' } });
  const view = await c.view();
  const text = JSON.stringify(view);
  check('protocolo, datas, assunto, motivo, pedido e prazo preenchidos', [view.protocol, view.created_at ?? view.opened_at, view.kind, view.due_at].every(Boolean) && text.includes('defective') && text.includes(id), view);
  check('relato e mensagem sem CPF, telefone, e-mail nem cartão', sent.status < 300 && !/123\.456|98765|ana@|4111/.test(text), [sent.status, view]);
}

async function transitions() {
  const ex = await examples();
  const c = await Case.open('cancellation', ex.pago);
  await c.evaluate({ kind: 'cancellation', order_id: ex.pago });
  const offer = c.offer('cancellation');
  const foreign = await c.accept(offer, { token: other.token });
  check('aceite de quem não é dono não passa', foreign.status === 404, foreign.json);
  await c.accept(offer);
  await c.resolved();
  const late = await c.accept(offer, { version: offer.version + 1 });
  check('outro aceite depois de encerrado: 409', late.status === 409 && late.json.code === 'case-closed', late.json);
  const closed = await op('support', 'evaluate', { case_id: c.id, owner: c.owner, report: { kind: 'cancellation', order_id: ex.pago }, steps: 1, ...VERSIONS });
  check('avaliar depois de encerrado é recusado', Boolean(closed.error), closed);
  const view = await c.view();
  check('cada mudança na linha do tempo, com autor e data', view.timeline.length >= 3 && view.timeline.every((e) => (e.author ?? e.actor) && (e.at ?? e.created_at)), view.timeline);
  const back = await call('POST', `/v1/support/cases/${c.id}/reopen`, { token: buyer.token, idem: uuid(), body: { reason: 'O dinheiro ainda não apareceu.' } });
  check('"não resolveu" reabre para a equipe', back.status < 300 && (await c.view()).status === 'escalated', [back.status, back.json]);
}

async function cancellation() {
  const ex = await examples();
  for (const [name, ok, why] of [
    ['aguardando-pagamento', true], ['pago', true], ['em-producao', true], ['personalizado-pago', true],
    ['personalizado-em-producao', false, 'produção'], ['enviado', false, 'já foi enviado'],
  ]) {
    const c = await Case.open('cancellation', ex[name]);
    const out = await c.evaluate({ kind: 'cancellation', order_id: ex[name] });
    if (!ok) {
      check(`${name}: recusa explicada`, !c.solutions.length && out.explanation?.text.includes(why), out);
      continue;
    }
    const r = await c.accept(c.offer('cancellation'));
    const order = await until('pedido cancelado', () => status(ex[name]), (o) => o.status === 'cancelled');
    check(`${name}: cancelado na hora`, r.status === 200 && order.status === 'cancelled', r.json);
  }
  // A vitrine envia e a pessoa cancela no mesmo instante: só um vence.
  const wins = { cancelled: 0, shipped: 0 };
  for (let round = 0; round < 10; round += 1) {
    const { pago } = await examples();
    const c = await Case.open('cancellation', pago);
    await c.evaluate({ kind: 'cancellation', order_id: pago });
    const offer = c.offer('cancellation');
    const race = [() => dev(`orders/${pago}/ship`), () => c.accept(offer)];
    if (round % 2) race.reverse();
    await Promise.all(race.map((go) => go()));
    const view = await until('fim da corrida', () => c.view(), (v) => v.status !== 'executing');
    const order = await status(pago);
    if (order.status in wins) wins[order.status] += 1;
    if ((order.status === 'cancelled') !== (view.status === 'resolved')) check('corrida coerente', false, [order.status, view.status]);
  }
  check(`cancelar x enviar, 10 vezes: sempre um só vence (${wins.cancelled} x ${wins.shipped})`, wins.cancelled + wins.shipped === 10, wins);
}

async function rules() {
  const file = path.join(CODE, 'saci-commerce/domains/support/config/regras.yaml');
  const original = fs.readFileSync(file, 'utf8');
  const line = 'common: { legal_max: 7d, internal: 3d }';
  if (!original.includes(line)) throw new Error('regras.yaml mudou: ajuste o roteiro');
  const { 'entregue-hoje': order } = await examples();
  const dueDays = async () => {
    const v = await (await Case.open('complaint', order)).view();
    return Math.round((new Date(v.due_at) - new Date(v.created_at ?? v.opened_at)) / 86_400_000);
  };
  check('prazo do arquivo de regras: 7 dias', (await dueDays()) === 7);
  try {
    fs.writeFileSync(file, original.replace(line, 'common: { legal_max: 5d, internal: 2d }'));
    check('regra mudada no arquivo vale sem reiniciar', (await until('regra nova', dueDays, (d) => d === 5)) === 5);
    fs.writeFileSync(file, original.replace(line, 'common: { legal_max: 30d, internal: 3d }'));
    await sleep(2500);
    check('arquivo acima do teto legal é recusado, e vale o anterior', (await dueDays()) === 5);
  } finally {
    fs.writeFileSync(file, original);
  }
  await until('regra original', dueDays, (d) => d === 7);
}

async function deadlines() {
  const order = await buy(TIGELAS);
  await dev(`orders/${order.id}/ship`);
  await dev(`orders/${order.id}/deliver`);
  const c = await Case.open('complaint', order.id);
  await c.evaluate({ kind: 'complaint', reason: 'defective', order_id: order.id, items: [{ listing_id: TIGELAS, quantity: 1 }], description: 'Chegou quebrada.', photo_unavailable: true });
  const held = await until('repasse retido', order.money, (s) => s.payout_status === 'held');
  check('repasse da vitrine retido enquanto a equipe decide', held.return_open, held);
  await call('POST', `${FINANCE}/dev/orders/${order.id}/deliver?days_ago=8`);
  await call('POST', `${FINANCE}/dev/payouts/run`);
  const still = await order.money();
  check('a varredura de repasses não paga venda com reclamação', still.payout_status === 'held', still);
  const v = await (await Case.open('billing', order.id)).view();
  check('cobrança indevida em 48 horas', Math.round((new Date(v.due_at) - new Date(v.created_at ?? v.opened_at)) / 3_600_000) === 48, v);
  const log = path.join(CODE, 'saci-commerce/local-env/.data/e2e-saci-commerce.log');
  const alerts = [];
  for (const days of [4, 2, 2]) {
    await dev('clock/advance', { days });
    alerts.push(fs.readFileSync(log, 'utf8').split('\n').filter((l) => l.includes(c.id) || l.includes(c.card.protocol)).length);
  }
  check('avisos à equipe com 50%, 80% e no vencimento', alerts[0] >= 1 && alerts[1] > alerts[0] && alerts[2] > alerts[1], alerts);
}

async function main() {
  await up();
  await section('CA-4', 'Arrependimento em 0, 7 e 8 dias', SANDBOX, withdrawal);
  await section('CA-5', 'Defeito, divergência e reembolso parcial', MONEY, complaint);
  await section('CA-6', 'Aceite: uma vez, e com o payments fora do ar', MONEY, acceptOnce);
  await section('CA-7', 'Protocolo único', SANDBOX, protocols);
  await section('CA-8', 'Comprovante na hora', SANDBOX, receipts);
  await section('CA-9', 'Consulta com e sem conta', SANDBOX, lookup);
  await section('CA-10', 'Registro preenchido e mascarado', SANDBOX, record);
  await section('CA-11', 'Transições e histórico', SANDBOX, transitions);
  await section('CA-19', 'Cancelamento', SANDBOX, cancellation);
  await section('CA-20', 'Regras em arquivo', SANDBOX, rules);
  // Por último: adianta o relógio oito dias.
  await section('CA-18', 'Prazos, avisos e repasse retido', MONEY, deadlines);
}

let fatal;
try {
  await main();
} catch (e) {
  fatal = e;
  console.log('\n  FALHA', e.message);
} finally {
  down();
}
console.log('\n| Critério | O quê | Conferências | Falhas |\n| --- | --- | --- | --- |');
for (const [ca, l] of report) console.log(`| ${ca} | ${l.title} | ${l.ok + l.failed} | ${l.failed} |`);
const failed = [...report.values()].reduce((n, l) => n + l.failed, fatal ? 1 : 0);
console.log(failed ? `\n${failed} falha(s)` : '\nTudo certo.');
process.exit(failed ? 1 : 0);
