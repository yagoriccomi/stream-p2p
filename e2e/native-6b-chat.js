// E2E slice 6b (chat e moderação): the native app (headless child, the same stdin/stdout the window
// uses: room.rs) owns the session; a headless web peer joins. Both sides must see the result of:
// chat both ways, rename both ways, pausar, pedir a vez (15b), passar a vez, and the host's mute / remove / ban.
//
//   node e2e/native-6b-chat.js
// Results: e2e/bench/results/s6b-chat.json. Exit 1 when a step fails.
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import puppeteer from 'puppeteer-core';

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, '$1')), '..');
const BIN = path.join(ROOT, 'native/target/release/native.exe');
// Free port from the OS (as e2e/native-1a.js). ponytail: tiny close-to-listen race.
const PORT = await new Promise((r) => { const s = net.createServer().listen(0, () => { const p = s.address().port; s.close(() => r(p)); }); });
const BASE = `http://localhost:${PORT}`;
const BROWSER = process.env.CHROME_PATH ?? [
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
].find(existsSync);
if (!existsSync(BIN)) throw new Error(`falta ${BIN}: rode cd native && cargo build --release`);
if (!BROWSER) throw new Error('Edge/Chrome não encontrado; defina CHROME_PATH');

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const until = async (what, fn, ms = 15_000) => {
  const t0 = Date.now();
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() - t0 > ms) throw new Error(`timeout: ${what}`);
    await sleep(100);
  }
};

const steps = [];
const result = { at: new Date().toISOString(), browser: path.basename(BROWSER), steps };
const step = async (name, fn) => {
  const t0 = Date.now();
  try {
    await fn();
    steps.push({ name, ok: true, ms: Date.now() - t0 });
  } catch (e) {
    steps.push({ name, ok: false, error: e.message });
  }
};

const server = spawn(process.execPath, ['server/index.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: ['ignore', 'pipe', 'pipe'] });
let nat = null, browser = null;
const dir = mkdtempSync(path.join(tmpdir(), 'sp2p-6b-'));
const log = [];
try {
  let serverErr = '';
  server.stderr.on('data', (d) => { serverErr += d; });
  await Promise.race([
    new Promise((r, j) => {
      server.stdout.on('data', (d) => String(d).includes('stream-p2p em') && r());
      server.on('exit', (c) => j(new Error(`servidor saiu (${c}) na porta ${PORT}: ${serverErr}`)));
    }),
    sleep(10_000).then(() => { throw new Error('timeout: servidor'); }),
  ]);

  // ── native: the window's child, driven over stdin, events read from stdout ──
  nat = spawn(BIN, ['--server', BASE, '--name', 'Nativo', '--audio', 'off', '--synth', '--voice', 'off'], { cwd: ROOT, stdio: ['pipe', 'pipe', 'pipe'] });
  nat.stderr.on('data', (d) => log.push(...String(d).split(/\r?\n/).filter(Boolean)));
  const ev = { invite: null, session: null, me: null, chat: [] };
  let partial = '';
  nat.stdout.on('data', (d) => {
    const lines = (partial + d).split(/\r?\n/);
    partial = lines.pop();
    for (const line of lines) {
      if (line.startsWith('Convite: ')) ev.invite = line.slice(9).trim();
      const j = line.startsWith('Evento: ') && JSON.parse(line.slice(8));
      if (j?.type === 'session') [ev.session, ev.me] = [j.session, j.me];
      if (j?.type === 'chat') ev.chat.push(j);
    }
  });
  const cmd = (v) => nat.stdin.write(`${JSON.stringify(v)}\n`);
  const member = (name) => ev.session?.members.find((m) => m.name === name);

  await until('convite', () => ev.invite);
  browser = await puppeteer.launch({
    executablePath: BROWSER, headless: true, userDataDir: dir, defaultViewport: { width: 1400, height: 900 }, // desktop layout: people + chat side by side
    args: ['--autoplay-policy=no-user-gesture-required', '--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--disable-background-timer-throttling', '--disable-renderer-backgrounding'],
  });
  const page = (await browser.pages())[0] ?? await browser.newPage();
  const text = (sel) => page.$eval(sel, (e) => e.innerText).catch(() => '');
  const join = async () => {
    await page.goto(`${ev.invite}&name=Web&auto=1`);
    await page.waitForSelector('#f-mic', { visible: true, timeout: 15_000 });
    await until('nativo vê a web', () => member('Web'));
  };
  await join();

  await step('chat nativo → web', async () => {
    cmd({ cmd: 'chat', text: 'olá da janela nativa' });
    await until('web recebe', async () => (await text('#messages')).includes('olá da janela nativa'));
  });
  await step('chat web → nativo', async () => {
    await page.type('#chat-input', 'oi do navegador');
    await page.keyboard.press('Enter');
    await until('nativo recebe', () => ev.chat.some((c) => c.name === 'Web' && c.text === 'oi do navegador'));
  });
  await step('apelido do nativo', async () => {
    cmd({ cmd: 'rename', name: 'Janela' });
    await until('web vê o apelido novo', async () => (await text('#people')).includes('Janela'));
  });
  await step('apelido da web', async () => {
    await page.click('#s-rename');
    await page.$eval('#rename-input', (e) => { e.value = ''; });
    await page.type('#rename-input', 'Navegador');
    await page.keyboard.press('Enter');
    await until('nativo vê o apelido novo', () => member('Navegador'));
  });
  // Slice 15b: pausar e pedir a vez, the same server messages as the web.
  const hidden = (sel) => page.$eval(sel, (e) => e.hidden).catch(() => true);
  await step('pausar e retomar', async () => {
    cmd({ cmd: 'pause', paused: true });
    await until('nativo vê pausado', () => ev.session.presenterState?.paused === true);
    await until('web mostra "pausou"', async () => !(await hidden('#ov-paused')) && (await text('#ov-paused-text')).includes('pausou'));
    cmd({ cmd: 'pause', paused: false });
    await until('web sem o aviso', () => hidden('#ov-paused'));
  });
  await step('web pede a vez, nativo recusa', async () => {
    await until('botão "Pedir a vez"', async () => (await text('#f-stream')).includes('Pedir a vez'));
    await page.click('#f-stream');
    await until('nativo vê o pedido', () => ev.session.queue.includes(member('Navegador').id));
    cmd({ cmd: 'declineRequest', id: member('Navegador').id });
    await until('fila vazia', () => !ev.session.queue.length);
    await until('web avisada', async () => (await text('#toasts')).includes('recusou o pedido'));
  });
  await step('passar a vez', async () => {
    cmd({ cmd: 'passTurn', id: member('Navegador').id });
    await until('nativo vê a vez reservada', () => ev.session.grant?.id === member('Navegador').id && ev.session.presenterId === null);
    await until('web recebe "Sua vez"', async () => (await text('#toasts')).includes('Sua vez de transmitir'));
  });
  await step('nativo pede a vez e cancela', async () => {
    cmd({ cmd: 'requestTurn' });
    await until('nativo na fila', () => ev.session.queue.includes(ev.me));
    cmd({ cmd: 'cancelRequest' });
    await until('fila vazia', () => !ev.session.queue.length);
  });
  // What ui::toggle_mic (the tray's "Silenciar mic") sends to the child.
  await step('silenciar mic (bandeja)', async () => {
    const mine = () => ev.session.members.find((m) => m.id === ev.me);
    cmd({ cmd: 'voice', mic: true });
    await until('mic do nativo ligado', () => mine()?.mic === true);
    cmd({ cmd: 'voice', mic: false });
    await until('nativo vê o mic desligado', () => mine()?.mic === false);
    const row = () => page.$$eval('#people li, #people .person', (l) => l.map((e) => e.textContent).find((t) => t.includes('Janela')) ?? '').catch(() => '');
    await until('web vê "microfone desligado"', async () => (await row()).includes('microfone desligado'));
  });
  await step('silenciar para todos', async () => {
    if (!member('Navegador').mic) await page.click('#f-mic');
    await until('mic da web ligado', () => member('Navegador')?.mic);
    cmd({ cmd: 'mod', action: 'muteForAll', id: member('Navegador').id });
    await until('nativo vê o mic desligado', () => member('Navegador')?.mic === false);
    await until('web avisada', async () => (await text('#toasts')).includes('silenciou seu microfone'));
  });
  await step('remover', async () => {
    cmd({ cmd: 'mod', action: 'kick', id: member('Navegador').id });
    await until('nativo sem a web', () => !member('Navegador'));
    await until('web avisada', async () => (await text('#toasts')).includes('removeu você da sessão'));
  });
  await step('bloquear', async () => {
    await join(); // a kick lets them back in
    cmd({ cmd: 'mod', action: 'ban', id: member('Web').id });
    await until('nativo sem a web', () => !member('Web'));
    await until('web avisada', async () => (await text('#toasts')).includes('bloqueou você'));
    await page.goto(`${ev.invite}&name=Web&auto=1`);
    await until('web não entra de novo', async () => /bloque/i.test(await text('#toasts')) || /bloque/i.test(await text('body')));
    await sleep(1000);
    if (member('Web')) throw new Error('web bloqueada entrou de novo');
  });
} catch (e) {
  steps.push({ name: 'preparo', ok: false, error: e.message });
} finally {
  await browser?.close().catch(() => {});
  nat?.stdin.end();
  nat?.kill();
  server.kill();
  rmSync(dir, { recursive: true, force: true });
}

const fails = steps.filter((s) => !s.ok);
if (fails.length || process.env.SP2P_E2E_LOG) console.error(`log do nativo:\n  ${log.join('\n  ')}`);
mkdirSync(path.join(ROOT, 'e2e/bench/results'), { recursive: true });
writeFileSync(path.join(ROOT, 'e2e/bench/results/s6b-chat.json'), JSON.stringify(result, null, 2));
console.log(JSON.stringify(result, null, 2));
process.exit(fails.length ? 1 : 0);
