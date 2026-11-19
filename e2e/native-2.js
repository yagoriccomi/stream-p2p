// E2E slice 2: the native viewer (native.exe --watch <code>) joins by session code and receives
//   web    : a headless Edge presenter (fake 1080p60 capture with the bench clock + a tone)
//   native : a native presenter (--synth --audio tone)
// Measures fps, latency up to the vsync (clock blocks read by the viewer), freezes (> 100 ms
// between presents), the viewer's working set and audio received, as the viewer's own stats.
//
//   node e2e/native-2.js [--rounds 3] [--scenario web|native|both] [--measure-ms 10000] [--loss N] [--codec h265|av1]
// --codec: the native presenter encodes that format; the viewer must decode it (native only).
// --no-dec: the viewer pretends not to decode --codec (SP2P_TEST_NO_DEC); expects H.264 instead.
// --loss N: the viewer drops 1 in N packets (SP2P_TEST_LOSS); checks that it freezes and asks
// for keyframes at most every 500 ms instead of showing garbage. Results: s2-<scenario>-loss-<n>.
// Results: e2e/bench/results/s2-<scenario>-<n>.json. Exit 1 when a done-criterion fails.
import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import net from 'node:net';
import path from 'node:path';
import { parseArgs } from 'node:util';
import puppeteer from 'puppeteer-core';

const { values: opt } = parseArgs({ options: {
  rounds: { type: 'string', default: '3' }, scenario: { type: 'string', default: 'both' },
  'measure-ms': { type: 'string', default: '10000' }, loss: { type: 'string', default: '0' }, codec: { type: 'string' }, 'no-dec': { type: 'boolean', default: false },
} });
const LOSS = Number(opt.loss);
const CODEC = { h265: 'H.265', av1: 'AV1' }[opt.codec] ?? null;
if (opt.codec && !CODEC) throw new Error(`--codec h265|av1, não ${opt.codec}`);
const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, '$1')), '..');
const BIN = path.join(ROOT, 'native/target/release/native.exe');
const MEASURE_MS = Number(opt['measure-ms']);
const LIMITS = { latencyMs: 100, workingSetMB: 200, fps: 55, freezes: 0 };
const BROWSER = process.env.CHROME_PATH ?? [
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
].find(existsSync);
if (!existsSync(BIN)) throw new Error(`falta ${BIN}: rode cd native && cargo build --release`);

const freePort = () => new Promise((r) => { const s = net.createServer().listen(0, () => { const { port } = s.address(); s.close(() => r(port)); }); });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const withTimeout = (p, ms, what) => Promise.race([p, sleep(ms).then(() => { throw new Error(`timeout: ${what}`); })]);

function memory(pid) {
  const out = execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command',
    `$p = Get-Process -Id ${pid}; "$($p.WorkingSet64) $($p.PeakWorkingSet64)"`], { encoding: 'utf8', windowsHide: true }).trim().split(' ').map(Number);
  return { workingSetMB: +(out[0] / 2 ** 20).toFixed(1), peakWorkingSetMB: +(out[1] / 2 ** 20).toFixed(1) };
}

// getDisplayMedia → canvas with the bench clock as native/src/capture.rs draws it (32 blocks on
// the top 1/8: 24-bit ms stamp + 0xa5), moving content, and a 440 Hz tone as system audio.
const FAKE_CAPTURE = () => {
  navigator.mediaDevices.getDisplayMedia = async ({ video }) => {
    const c = Object.assign(document.createElement('canvas'), { width: video.width, height: video.height });
    const g = c.getContext('2d');
    let t = 0;
    setInterval(() => {
      t++;
      g.fillStyle = `hsl(${t % 360} 70% 40%)`;
      g.fillRect(0, 0, c.width, c.height);
      g.fillStyle = '#fff';
      g.font = '120px sans-serif';
      g.fillText(String(t), 100 + (t * 7) % (c.width - 400), c.height / 2);
      const bits = ((Date.now() & 0xffffff) | (0xa5 << 24)) >>> 0;
      const bw = c.width / 32;
      for (let i = 0; i < 32; i++) {
        g.fillStyle = (bits >>> i) & 1 ? '#fff' : '#000';
        g.fillRect(i * bw, 0, bw, c.height / 8);
      }
    }, 1000 / video.frameRate);
    const stream = c.captureStream(video.frameRate);
    const ac = new AudioContext();
    const osc = ac.createOscillator();
    const dst = ac.createMediaStreamDestination();
    osc.frequency.value = 440;
    osc.connect(dst);
    osc.start();
    stream.addTrack(dst.stream.getAudioTracks()[0]);
    return stream;
  };
};

function lines(proc, onLine) {
  let buf = '';
  proc.stdout.on('data', (d) => {
    buf += d;
    const parts = buf.split(/\r?\n/);
    buf = parts.pop();
    parts.filter(Boolean).forEach(onLine);
  });
}

async function webPresenter(base) {
  const profileDir = mkdtempSync(path.join(tmpdir(), 'sp2p-2-'));
  const browser = await puppeteer.launch({
    executablePath: BROWSER, headless: true, userDataDir: profileDir,
    args: ['--autoplay-policy=no-user-gesture-required', '--mute-audio', '--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows'],
  });
  const p = await browser.newPage();
  await p.evaluateOnNewDocument(FAKE_CAPTURE);
  p.on('pageerror', (e) => console.error('pageerror:', e.message));
  await p.goto(base);
  await p.waitForFunction(() => !document.querySelector('[data-screen=home]').hidden && document.getElementById('conn').hidden, { timeout: 15_000 });
  await p.type('#create-name', 'Web');
  await p.click('#create-form button[type=submit]');
  await p.waitForFunction(() => window.__app.session?.members.length === 1, { timeout: 10_000 });
  const code = await p.evaluate(() => window.__app.code);
  await p.click('#ov-stream');
  await p.evaluate(() => [...document.querySelectorAll('#q-modes button')].find((b) => b.textContent === '1080p60').click());
  await p.$eval('#q-upload', (i) => { i.value = '50'; i.dispatchEvent(new Event('input')); });
  await p.click('#q-start');
  return { code, stop: async () => { await browser.close().catch(() => {}); rmSync(profileDir, { recursive: true, force: true }); } };
}

async function nativePresenter(base) {
  const nat = spawn(BIN, ['--server', base, '--name', 'Nativo', '--audio', 'tone', '--synth', ...(CODEC ? ['--codec', opt.codec] : [])], { cwd: ROOT, stdio: ['pipe', 'pipe', 'pipe'] });
  nat.stderr.on('data', () => {});
  let code = null;
  lines(nat, (l) => { const m = l.match(/^Convite: \S+\?code=(\S+)/); if (m) code = m[1]; });
  await withTimeout((async () => { while (!code) await sleep(50); })(), 15_000, 'convite do nativo');
  return { code, stop: async () => nat.kill() };
}

async function round(scenario, n) {
  const port = await freePort();
  const base = `http://localhost:${port}`;
  const server = spawn(process.execPath, ['server/index.js'], { cwd: ROOT, env: { ...process.env, PORT: port }, stdio: ['ignore', 'pipe', 'pipe'] });
  await withTimeout(new Promise((r) => server.stdout.on('data', (d) => String(d).includes('stream-p2p em') && r())), 10_000, 'servidor');
  let presenter = null, viewer = null;
  const log = [];
  try {
    presenter = await (scenario === 'web' ? webPresenter(base) : nativePresenter(base));
    viewer = spawn(BIN, ['--server', base, '--watch', presenter.code, '--name', 'Assistente'], { cwd: ROOT, env: { ...process.env, ...(LOSS ? { SP2P_TEST_LOSS: String(LOSS) } : {}), ...(opt['no-dec'] ? { SP2P_TEST_NO_DEC: opt.codec } : {}) }, stdio: ['pipe', 'pipe', 'pipe'] });
    viewer.stderr.on('data', (d) => log.push(...String(d).split(/\r?\n/).filter(Boolean)));
    const waiting = [];
    lines(viewer, (l) => l.startsWith('{') && waiting.shift()?.(JSON.parse(l)));
    const stats = () => withTimeout(new Promise((r) => { waiting.push(r); viewer.stdin.write('{"cmd":"stats"}\n'); }), 5000, 'stats do espectador');
    // Warm-up: connect, first keyframe, the encoder's bandwidth ramp.
    const t0 = Date.now();
    while ((await stats()).fps < (LOSS ? 1 : 50)) {
      if (Date.now() - t0 > 30_000) throw new Error(`sem vídeo a 60 fps em 30 s\n${log.slice(-15).join('\n')}`);
      await sleep(1000);
    }
    await sleep(3000);
    await stats(); // reset the window
    await sleep(MEASURE_MS);
    const s = await stats();
    const mem = memory(viewer.pid);
    const checks = LOSS ? {
      plis: s.plis > 0 && s.plis <= MEASURE_MS / 500 + 1, // asked, and never more than every 500 ms
      frozenNotBroken: s.dropped > 0 && s.decodeErrors === 0,
      workingSet: mem.peakWorkingSetMB <= LIMITS.workingSetMB,
    } : {
      res: s.w === 1920 && s.h === 1080,
      ...(CODEC ? { codec: s.codec === (opt['no-dec'] ? 'H.264' : CODEC) } : {}),
      fps: s.fps >= LIMITS.fps,
      latency: s.latencyMs.median !== null && s.latencyMs.median <= LIMITS.latencyMs,
      workingSet: mem.peakWorkingSetMB <= LIMITS.workingSetMB,
      freezes: s.freezes <= LIMITS.freezes,
      audio: s.audio.packets > MEASURE_MS / 25 && s.audio.rmsDb > -40,
    };
    const result = { scenario, round: n, measureMs: MEASURE_MS, at: new Date().toISOString(), viewer: s, memory: mem, limits: LIMITS, checks, ok: Object.values(checks).every(Boolean), log: log.slice(-20) };
    mkdirSync(path.join(ROOT, 'e2e/bench/results'), { recursive: true });
    writeFileSync(path.join(ROOT, `e2e/bench/results/s2-${scenario}${CODEC ? `-${opt.codec}${opt['no-dec'] ? '-nodec' : ''}` : ''}${LOSS ? '-loss' : ''}-${n}.json`), JSON.stringify(result, null, 2));
    console.log(`${scenario} #${n}: ${s.codec} ${s.w}x${s.h} ${s.fps} fps, latência p50 ${s.latencyMs.median} ms p95 ${s.latencyMs.p95} ms (${s.latencyMs.samples}), ` +
      `descartados ${s.dropped}, RAM ${mem.workingSetMB} MB (pico ${mem.peakWorkingSetMB}), travadas ${s.freezes} (maior ${s.maxGapMs} ms), PLI ${s.plis}, ` +
      `áudio ${s.audio.packets} pacotes ${s.audio.rmsDb} dB A/V ${s.audio.avSkewMs} ms, buffer ${s.jitterMs} ms → ${result.ok ? 'OK' : `FALHOU ${Object.entries(checks).filter(([, v]) => !v).map(([k]) => k)}`}`);
    return result.ok;
  } finally {
    viewer?.kill();
    await presenter?.stop();
    server.kill();
  }
}

let ok = true;
for (const scenario of CODEC ? ['native'] : opt.scenario === 'both' ? ['web', 'native'] : [opt.scenario]) {
  for (let n = 1; n <= Number(opt.rounds); n++) ok = (await round(scenario, n)) && ok;
}
process.exit(ok ? 0 : 1);
