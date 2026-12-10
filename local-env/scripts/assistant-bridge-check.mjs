#!/usr/bin/env node
// Confere a ponte com o saci-assistant-dev (história 07) sem precisar do
// saci-assistant: sobe um servidor falso na porta da ponte e o
// saci-commerce-dev apontado para ele.
//
//   cargo build -p saci-commerce-dev
//   node local-env/scripts/assistant-bridge-check.mjs
//
// Confere:
// 1. o SSE de /v1/assistant chega ao cliente em pedaços espaçados (sem buffer);
// 2. a conta conferida no commerce vai em x-saci-dev-account, e um
//    x-saci-dev-account forjado pelo cliente não passa;
// 3. POST /internal/{catalog,orders,customers} responde (search_internal vai à busca);
// 4. um evento de catálogo chega ao POST /dev/events do servidor falso;
// 5. eventos assistant.* entram pelo /dev/events do commerce.
import { spawn } from 'node:child_process';
import http from 'node:http';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const FAKE_PORT = Number(process.env.FAKE_PORT ?? 18791);
const DEV_PORT = Number(process.env.DEV_PORT ?? 18787);
const BASE = `http://localhost:${DEV_PORT}`;
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const exe = path.join(root, 'target', 'debug', process.platform === 'win32' ? 'saci-commerce-dev.exe' : 'saci-commerce-dev');

let failures = 0;
const check = (ok, label) => {
  console.log(`${ok ? 'ok  ' : 'FALHA'} ${label}`);
  if (!ok) failures += 1;
};

const received = { events: [], headers: null };
const fake = http.createServer(async (req, res) => {
  let body = '';
  for await (const chunk of req) body += chunk;
  if (req.url === '/dev/events') {
    received.events.push(JSON.parse(body).type);
    res.writeHead(202).end();
    return;
  }
  if (req.url.startsWith('/v1/assistant/')) {
    received.headers = req.headers;
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
    for (let i = 0; i < 5; i += 1) {
      res.write(`data: ${JSON.stringify({ type: 'text', delta: `p${i}` })}\n\n`);
      await new Promise((r) => setTimeout(r, 1000));
    }
    res.end(`data: ${JSON.stringify({ type: 'done', message_id: 'msg_1' })}\n\n`);
    return;
  }
  res.writeHead(404).end();
});
await new Promise((r) => fake.listen(FAKE_PORT, '127.0.0.1', r));

const dev = spawn(exe, [], {
  env: { ...process.env, SACI_DEV_PORT: String(DEV_PORT), SACI_DEV_ASSISTANT_URL: `http://127.0.0.1:${FAKE_PORT}`, RUST_LOG: 'warn' },
  stdio: ['ignore', 'ignore', 'inherit'],
});
const stop = () => { dev.kill(); fake.close(); };

try {
  for (let i = 0; i < 60; i += 1) {
    try { if ((await fetch(`${BASE}/v1/catalog/categories`)).ok) break; } catch { /* subindo */ }
    await new Promise((r) => setTimeout(r, 500));
  }

  // 2. Entrar como a Marina.
  const login = await fetch(`${BASE}/v1/identity/sessions`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-client': 'web' },
    body: JSON.stringify({ login: 'marina@exemplo.com.br', password: 'feira-de-exemplo', client: 'web' }),
  });
  const session = await login.json();
  const token = session.access_token;
  check(Boolean(token), 'entrada da Marina no sandbox');

  // 1. SSE espaçado.
  const started = Date.now();
  const res = await fetch(`${BASE}/v1/assistant/conversations/cnv_1/messages`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${token}`, 'x-saci-dev-account': 'acc_forjada' },
    body: JSON.stringify({ message: 'oi', client_message_id: 'c1' }),
  });
  check(res.headers.get('content-type') === 'text/event-stream', 'content-type text/event-stream');
  const times = [];
  const decoder = new TextDecoder();
  let text = '';
  for await (const chunk of res.body) {
    const s = decoder.decode(chunk);
    text += s;
    for (const _ of s.matchAll(/data: /g)) times.push(Date.now() - started);
  }
  check(times.length === 6, `6 eventos recebidos (${times.length})`);
  check(times[0] < 900, `primeiro evento antes do fim (${times[0]} ms)`);
  const gaps = times.slice(1, 5).map((t, i) => t - times[i]);
  check(gaps.every((g) => g > 600), `eventos espaçados (${gaps.join(', ')} ms)`);
  check(text.includes('"done"'), 'termina em done');
  const account = received.headers?.['x-saci-dev-account'];
  check(account && account !== 'acc_forjada', `conta conferida no commerce (${account})`);

  // 3. Operações internas para o assistant.
  const internal = async (target, op, payload) => {
    const r = await fetch(`${BASE}/internal/${target}`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ op, payload }) });
    return r.json();
  };
  const found = await internal('catalog', 'search_internal', { filters: { ready_to_ship: true }, limit: 50 });
  check(found.ok?.items?.length === 34, `search_internal pela ponte (${found.ok?.items?.length})`);
  const one = await internal('catalog', 'public_listings', { ids: [found.ok.items[0].id] });
  check(one.ok?.items?.[0]?.availability === 'ready_to_ship', 'public_listings com availability');
  const signals = await internal('orders', 'purchase_signals', { account_id: account, limit: 10 });
  check(Array.isArray(signals.ok?.items), `purchase_signals responde (${signals.ok?.items?.length} peças)`);
  // A compra cancelada da Marina (semente do orders) não conta.
  check(!signals.ok?.items?.some((s) => s.listing_id === 'lst_01M6A6FT0035M0BJNT7VBG2VHT'), 'compra cancelada fora dos sinais');
  const fav = await internal('customers', 'personalization', { account_id: account });
  check(fav.ok?.enabled === true, 'personalization responde');

  // 4. Evento de catálogo chega ao servidor falso: pausar uma peça da Helena.
  const helena = await (await fetch(`${BASE}/v1/identity/sessions`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-client': 'web' },
    body: JSON.stringify({ login: 'helena@barrovivo.exemplo', password: 'feira-de-exemplo', client: 'web' }),
  })).json();
  const mine = await (await fetch(`${BASE}/v1/catalog/me/listings`, { headers: { authorization: `Bearer ${helena.access_token}` } })).json();
  const id = mine.items?.find((l) => l.status === 'published')?.id;
  const paused = await fetch(`${BASE}/v1/catalog/me/listings/${id}/pause`, { method: 'POST', headers: { authorization: `Bearer ${helena.access_token}` } });
  for (let i = 0; i < 20 && !received.events.includes('catalog.listing.paused.v1'); i += 1) {
    await new Promise((r) => setTimeout(r, 250));
  }
  check(paused.ok && received.events.includes('catalog.listing.paused.v1'), `catalog.listing.paused.v1 entregue (${paused.status})`);

  // 5. assistant.* entra no barramento do commerce.
  const ev = await fetch(`${BASE}/dev/events`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      specversion: '1.0', id: 'evt_x', source: 'saci.assistant', type: 'assistant.handoff.requested.v1',
      time: new Date().toISOString(), subject: 'cnv_1', datacontenttype: 'application/json',
      data: { conversation_id: 'cnv_1', storefront_id: 'stf_1' },
    }),
  });
  check(ev.status === 202, `assistant.* aceito em /dev/events (${ev.status})`);
} catch (e) {
  check(false, `erro: ${e.message}`);
} finally {
  stop();
}
console.log(failures ? `\n${failures} falha(s)` : '\nPonte do assistant ok');
process.exit(failures ? 1 : 0);
