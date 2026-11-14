// E2E slice 3: native presenter (--synth, --upload 20 so it takes two direct viewers) → native relay
// (--watch, forwards the RTP intact) → a headless Chrome/Edge child and a native child; a second
// native viewer hangs on the presenter directly, as the reference.
// Per hop, from the bench clock: (child latency − its buffer) − (direct latency − its buffer) − the
// relay's buffer (it forwards what leaves it, server/topology.js). Every term is measured the same
// way at both ends, so socket queueing and the relay's loop count. Also printed: the relay's own
// lateness (packet due out of its buffer to written to the child, sub-ms). Extra RAM: relay working set with its children minus before they joined.
// Reconnection: the native child is killed and restarted with the same name (the server evicts the
// ghost, no 409), then the relay is killed and the Chrome child must get video back.
//   node e2e/native-3.js [--measure-ms 10000] [--loss 0.5] [--profile main]
// --profile P: the presenter encodes P (42e01f|42001f|4d001f|main...); the relay must offer its children
// that same profile-level-id, and both children must still get 1080p.
// --loss N: the relay drops N % of what its parent sends (SP2P_TEST_LOSS); children must still get
// >= 50 fps and send at most measureMs/500 + 1 keyframe requests each.
// Results: e2e/bench/results/s3-1.json. Exit 1 when a done-criterion fails.
import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import net from 'node:net';
import path from 'node:path';
import { parseArgs } from 'node:util';
import puppeteer from 'puppeteer-core';

const { values: opt } = parseArgs({ options: { 'measure-ms': { type: 'string', default: '10000' }, loss: { type: 'string', default: '0' }, profile: { type: 'string', default: '42e01f' } } });
const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, '$1')), '..');
const BIN = path.join(ROOT, 'native/target/release/native.exe');
const MEASURE_MS = Number(opt['measure-ms']);
const LOSS = Number(opt.loss);
const MAX_PLIS = MEASURE_MS / 500 + 1;
const LIMITS = { hopMs: 15, extraRamMB: 10, recoverS: 10 + 5 + 5 }; // deadline 10 s + backoff, plus signaling
const BROWSER = process.env.CHROME_PATH ?? [
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
].find(existsSync);
if (!existsSync(BIN)) throw new Error(`falta ${BIN}: rode cd native && cargo build --release`);
const PORT = await new Promise((r) => { const s = net.createServer().listen(0, () => { const p = s.address().port; s.close(() => r(p)); }); });
const BASE = `http://localhost:${PORT}`;

const T0 = Date.now();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const withTimeout = (p, ms, what) => Promise.race([p, sleep(ms).then(() => { throw new Error(`timeout: ${what}`); })]);
const until = async (f, ms, what) => withTimeout((async () => { while (!(await f())) await sleep(300); })(), ms, what);
const memMB = (pid) => +(Number(execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `(Get-Process -Id ${pid}).WorkingSet64`], { encoding: 'utf8', windowsHide: true }).trim()) / 2 ** 20).toFixed(1);

// A native process; stats() asks for its {"cmd":"stats"} line.
function native(args, label, env = {}) {
  const p = spawn(BIN, ['--server', BASE, ...args], { cwd: ROOT, env: { ...process.env, ...env }, stdio: ['pipe', 'pipe', 'pipe'] });
  const log = [];
  const waiting = [];
  let invite = null;
  p.stderr.on('data', (d) => log.push(...String(d).split(/\r?\n/).filter(Boolean).map((l) => `${((Date.now() - T0) / 1000).toFixed(1)} ${label}: ${l}`)));
  p.stdout.on('data', (d) => {
    for (const l of String(d).split(/\r?\n/).filter(Boolean)) {
      const m = l.match(/^Convite: \S+\?code=(\S+)/);
      if (m) invite = m[1];
      else if (l.startsWith('{')) { const v = JSON.parse(l); waiting.shift()?.(v.stats ?? v); }
    }
  });
  const stats = () => withTimeout(new Promise((r) => { waiting.push(r); p.stdin.write('{"cmd":"stats"}\n'); }), 5000, `stats ${label}`);
  return { p, log, stats, code: () => invite };
}

// Chrome child: frames decoded and the bench clock (native/src/capture.rs: 32 blocks, 0xa5 tag).
const PAGE_HOOKS = () => {
  window.__readClock = () => {
    const v = document.getElementById('video');
    if (!v || v.readyState < 2) return null;
    const c = Object.assign(document.createElement('canvas'), { width: 320, height: 180 });
    const g = c.getContext('2d', { willReadFrequently: true });
    g.drawImage(v, 0, 0, c.width, c.height);
    const now = Date.now();
    const { data, width } = g.getImageData(0, 0, c.width, c.height / 8);
    for (let y = 4; y < c.height / 8 - 2; y += 3) {
      let bits = 0, ok = true;
      for (let i = 0; i < 32 && ok; i++) {
        const p = (y * width + Math.floor((i + 0.5) * width / 32)) * 4;
        const rgb = [data[p], data[p + 1], data[p + 2]];
        if (rgb.every((x) => x >= 200)) bits |= 1 << i;
        else if (!rgb.every((x) => x <= 55)) ok = false;
      }
      if (ok && (bits >>> 24) === 0xa5) return ((now & 0xffffff) - (bits & 0xffffff) + 0x1000000) % 0x1000000;
    }
    return null;
  };
};
const webStats = (page) => page.evaluate(async () => {
  const pc = window.__app?.video?.upstream;
  if (!pc) return null;
  const r = { parent: window.__app.video.parentId, jitterMs: window.__app.video.jitterMs };
  (await pc.getStats()).forEach((s) => {
    if (s.type === 'inbound-rtp' && s.kind === 'video') Object.assign(r, { frames: s.framesDecoded ?? 0, plis: s.pliCount ?? 0, w: s.frameWidth, h: s.frameHeight, fps: s.framesPerSecond });
    if (s.type === 'candidate-pair' && s.nominated && s.state === 'succeeded') r.rttMs = (s.currentRoundTripTime ?? 0) * 1000;
  });
  return r;
});

const procs = [];
const server = spawn(process.execPath, ['server/index.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: ['ignore', 'pipe', 'pipe'] });
const profileDir = mkdtempSync(path.join(tmpdir(), 'sp2p-3-'));
let browser = null;
const fail = [];
const result = { at: new Date().toISOString(), measureMs: MEASURE_MS, lossPct: LOSS, profile: opt.profile, limits: { ...LIMITS, childFps: 50, childPlis: MAX_PLIS } };
try {
  await withTimeout(new Promise((r) => server.stdout.on('data', (d) => String(d).includes('stream-p2p em') && r())), 10_000, 'servidor');
  const pres = native(['--name', 'Transmissor', '--synth', '--audio', 'tone', '--upload', '20', '--profile', opt.profile], 'pai');
  procs.push(pres);
  await until(() => pres.code(), 15_000, 'convite');
  const code = pres.code();
  const relay = native(['--watch', code, '--name', 'Relay'], 'relay', LOSS > 0 ? { SP2P_TEST_LOSS: String(Math.round(100 / LOSS)) } : {});
  procs.push(relay);
  await until(async () => (await relay.stats()).fps >= 50, 30_000, 'relay a 60 fps');
  const direct = native(['--watch', code, '--name', 'Direto'], 'direto');
  procs.push(direct);
  await until(async () => (await direct.stats()).fps >= 50, 30_000, 'espectador direto a 60 fps');
  await sleep(3000);
  const ramBefore = memMB(relay.p.pid);

  // ── children: Chrome and native, both hung on the relay (the presenter's one slot is taken) ──
  browser = await puppeteer.launch({ executablePath: BROWSER, headless: true, userDataDir: profileDir,
    args: ['--autoplay-policy=no-user-gesture-required', '--mute-audio', '--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows'] });
  const page = (await browser.pages())[0] ?? await browser.newPage();
  await page.evaluateOnNewDocument(PAGE_HOOKS);
  await page.goto(`${BASE}/?code=${code}&name=Chrome&auto=1`);
  let kid = native(['--watch', code, '--name', 'Filho'], 'filho');
  procs.push(kid);
  await until(async () => (await webStats(page))?.frames > 0, 30_000, 'primeiro quadro no Chrome');
  await until(async () => (await kid.stats()).fps >= 50, 30_000, 'filho nativo a 60 fps');
  await sleep(3000);
  await Promise.all([relay.stats(), direct.stats()]); // reset the window
  const w0 = await webStats(page);
  const lat = [];
  const end = Date.now() + MEASURE_MS;
  while (Date.now() < end) {
    const v = await page.evaluate(() => window.__readClock());
    if (v !== null) lat.push(v);
    await sleep(100);
  }
  const w1 = await webStats(page);
  const [rs, ks, ds] = [await relay.stats(), await kid.stats(), await direct.stats()];
  const ramAfter = memMB(relay.p.pid);
  lat.sort((a, b) => a - b);
  const chrome = { parentIsRelay: w1.parent !== null, plis: w1.plis - w0.plis, fps: +((w1.frames - w0.frames) / (MEASURE_MS / 1000)).toFixed(1), res: `${w1.w}x${w1.h}`, rttMs: w1.rttMs, clockMs: lat.length ? { p50: lat[lat.length >> 1], p95: lat[Math.floor(lat.length * 0.95)] } : null };
  // Path without the buffers; the relay's child also waited in the relay's buffer.
  const path = (lat, buf) => lat - buf;
  const directPath = path(ds.latencyMs.median, ds.jitterMs);
  const hop = { nativeMs: +(path(ks.latencyMs.median, ks.jitterMs) - rs.jitterMs - directPath).toFixed(1),
    chromeMs: chrome.clockMs ? +(path(chrome.clockMs.p50, w1.jitterMs) - rs.jitterMs - directPath).toFixed(1) : null };
  const hopMs = Math.max(hop.nativeMs, hop.chromeMs ?? 0);
  result.steady = { relay: { fps: rs.fps, latencyMs: rs.latencyMs, jitterMs: rs.jitterMs, ...rs.relay }, direct: { fps: ds.fps, latencyMs: ds.latencyMs, jitterMs: ds.jitterMs },
    nativeChild: { fps: ks.fps, res: `${ks.w}x${ks.h}`, latencyMs: ks.latencyMs, jitterMs: ks.jitterMs, freezes: ks.freezes, plis: ks.plis }, chrome: { ...chrome, jitterMs: w1.jitterMs }, hop, hopMs, ram: { before: ramBefore, after: ramAfter, extra: +(ramAfter - ramBefore).toFixed(1) } };
  if (!(ds.fps >= 50)) fail.push(`espectador direto ${ds.fps} fps`);
  if (rs.relay.connected !== 2) fail.push(`relay com ${rs.relay.connected} filhos conectados`);
  if (!(chrome.fps >= 50)) fail.push(`Chrome ${chrome.fps} fps`);
  if (!(ks.fps >= 50)) fail.push(`filho nativo ${ks.fps} fps`);
  if (ks.w !== 1920 || ks.h !== 1080) fail.push(`filho nativo ${ks.w}x${ks.h}`);
  if (chrome.res !== '1920x1080') fail.push(`Chrome ${chrome.res}`);
  const sent = relay.log.find((l) => l.includes('pai envia H.264'))?.match(/H\.264 (\w+)/)?.[1] ?? '42e01f';
  result.steady.relayProfile = sent;
  const want = { main: '4d001f', baseline: '42001f', 'constrained-baseline': '42e01f' }[opt.profile] ?? opt.profile;
  if (sent !== want) fail.push(`relay oferece ${sent} aos filhos, pai ${want}`);
  if (!(ks.plis <= MAX_PLIS)) fail.push(`filho nativo pediu ${ks.plis} PLIs`);
  if (!(chrome.plis <= MAX_PLIS)) fail.push(`Chrome pediu ${chrome.plis} PLIs`);
  if (!(hopMs < LIMITS.hopMs)) fail.push(`salto ${hopMs} ms`);
  if (!(ramAfter - ramBefore < LIMITS.extraRamMB)) fail.push(`RAM extra ${(ramAfter - ramBefore).toFixed(1)} MB`);

  // ── reconnection 1: native child dies and comes back with the same name and device ──
  kid.p.kill();
  await sleep(1000);
  let t = Date.now();
  kid = native(['--watch', code, '--name', 'Filho'], 'filho2');
  procs.push(kid);
  await until(async () => (await kid.stats()).fps >= 30, LIMITS.recoverS * 1000, 'filho nativo de volta').catch((e) => fail.push(e.message));
  const kidBackS = +((Date.now() - t) / 1000).toFixed(1);

  // ── reconnection 2: the relay dies; its children are re-hung and must get video again ──
  const p0 = (await webStats(page))?.parent;
  relay.p.kill();
  t = Date.now();
  procs[0].log.push(`${((t - T0) / 1000).toFixed(1)} teste: relay morto`);
  const back = (f, what) => until(f, LIMITS.recoverS * 1000, what).then(() => +((Date.now() - t) / 1000).toFixed(1), (e) => { fail.push(e.message); return null; });
  // A new upstream connection restarts framesDecoded: wait for the new parent and 30 frames on it.
  const [chromeBackS, kidBack2S] = await Promise.all([
    back(async () => { const w = await webStats(page); return w && w.parent !== p0 && w.frames > 30; }, 'Chrome de volta sem o relay'),
    back(async () => (await kid.stats()).fps >= 30, 'filho nativo de volta sem o relay'),
  ]);
  const logs = procs.flatMap((p) => p.log);
  const conflicts = logs.filter((l) => /\b409\b/.test(l));
  if (conflicts.length) fail.push(`409: ${conflicts[0]}`);
  result.reconnect = { nativeChildRestartS: kidBackS, chromeAfterRelayDiesS: chromeBackS, nativeChildAfterRelayDiesS: kidBack2S, conflicts };
  result.log = logs.filter((l) => /repasse|assistindo|conex|erro|espectador|teste/.test(l)).slice(-40);
} catch (e) {
  fail.push(e.message);
} finally {
  result.failures = fail;
  mkdirSync(path.join(ROOT, 'e2e/bench/results'), { recursive: true });
  writeFileSync(path.join(ROOT, 'e2e/bench/results/s3-1.json'), `${JSON.stringify(result, null, 2)}\n`);
  const s = result.steady;
  console.log(s ? `salto filho nativo ${s.hop.nativeMs} ms, Chrome ${s.hop.chromeMs} ms (buffer relay ${s.relay.jitterMs}, direto ${s.direct.jitterMs}, filho ${s.nativeChild.jitterMs}, Chrome ${s.chrome.jitterMs} ms; lat direto ${s.direct.latencyMs.median} ms; ` +
    `atraso do relay p50 ${s.relay.fwdMsP50} p95 ${s.relay.fwdMsP95} ms, RTT filhos ${s.relay.childRttMs}), RAM ${s.ram.before} → ${s.ram.after} MB (+${s.ram.extra}), ` +
    `relay ${s.relay.fps} fps, filho nativo ${s.nativeChild.fps} fps lat ${s.nativeChild.latencyMs?.median} ms, Chrome ${s.chrome.fps} fps lat ${s.chrome.clockMs?.p50} ms, PLIs dos filhos: nativo ${s.nativeChild.plis}, Chrome ${s.chrome.plis} (repassados ${s.relay.childPlis}), perda no relay ${LOSS} %` : 'sem medição');
  if (result.reconnect) console.log(`reconexão: filho nativo ${result.reconnect.nativeChildRestartS} s; sem relay: Chrome ${result.reconnect.chromeAfterRelayDiesS} s, nativo ${result.reconnect.nativeChildAfterRelayDiesS} s`);
  console.log(fail.length ? `FALHOU: ${fail.join('; ')}` : 'OK');
  await browser?.close().catch(() => {});
  for (const p of procs) p.p.kill();
  server.kill();
  await sleep(500);
  rmSync(profileDir, { recursive: true, force: true, maxRetries: 5 });
}
process.exit(fail.length ? 1 : 0);
