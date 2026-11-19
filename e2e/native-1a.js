// E2E slice 1a: the native presenter (native/) creates a session on a local server and a headless
// web viewer (Edge/Chrome, or Firefox) joins through the printed invite. Measures resolution, fps,
// glass-to-glass latency (clock blocks drawn by --synth), audio received, the presenter's RAM,
// a live bitrate change and an encoder failure (recreate), each as the viewer's longest frame gap.
//
//   node e2e/native-1a.js [--rounds N] [--label s1a] [--viewer edge|firefox] [--profile 4d001f]
//                         [--no-hw] [--screen] [--measure-ms 10000] [--codec h264|h265|av1|vp9|vp8]
// --codec (slice 7): the presenter encodes that format (or falls back to H.264 with a notice);
// measures 60 s by default and checks 0 freezes, longest gap <= 500 ms and the codec received.
// --fallback (slice 8): keeps failing the encoder until it falls back (H.265/AV1 to H.264, then GPU
// to software MFT); each time the video must resume in <= 2 s and the window gets the warning line.
// --no-hw (slice 8c): SP2P_NO_HW_ENCODER=1 hides the GPU MFTs; checks the software MFT, the window
// warning and video in the viewer; CPU and RAM of the presenter go to the result as always.
// --refuse (slice 8d): the viewer's first answer rejects the video m-line (port 0), as Firefox does
// with main/4d001f [r19]; use with --profile 4d001f. Checks the log line and the renegotiation in 42e01f.
// --viewer firefox needs FIREFOX_PATH; --profile 4d001f with it checks the fallback to 42e01f [r19].
// --screen captures the real monitor instead of --synth (no clock: latency not measured; a still
// desktop is repeated at 10 fps, so fps and freeze checks are skipped).
// --relay: slice 5. Local pion TURN (~/go/bin/simple.exe, as e2e/netsim.js) in /ice.json, presenter
// with SP2P_RELAY_ONLY=1 and the viewer with iceTransportPolicy 'relay': every byte crosses the TURN.
// --renew (with --relay): /ice.json reloaded every 20 s (SP2P_ICE_RELOAD_S); each reload must move
// the viewer to the new allocation and close the old one, with no freeze in the steady phase.
// --relay-tcp (implies --relay): TURN over TCP only (~/go/bin/sp2p-turn-tcp.exe, from e2e/turn-tcp).
// /ice.json lists UDP first on a port nothing answers, then TCP: the presenter must fall back to
// TCP and log the "servidor de apoio" notice.
// --relay-tls (implies --relay-tcp): same server plus a TLS listener (native/src/testdata/localhost.*,
// self-signed, trusted only via SP2P_TEST_TURN_CA). SP2P_TURN_FAIL=udp,tcp makes the presenter use
// turns:localhost; the viewer stays on TCP. fps >= 50 (TLS costs CPU), stats.relayed "tls".
// --turn-down (implies --relay): SP2P_TURN_FAIL=all blocks UDP, TCP and TLS. The presenter must print
// the "servidor de apoio" warning, a diagnostic without the credential, and recover on heal + retry.
// --audio-denied: --audio system with SP2P_AUDIO_FAIL=1. Warning, video keeps flowing, and system
// audio starts after heal (backoff retry).
// --priority (slice 15a): uplink capped at CAP_KBPS ({"cmd":"cap"} drops what leaves the socket above it);
//   str0m's real estimate must follow, and quality must drop the viewer's fps, fps must keep it.
// --switch (slice 15a): live source switch synth → monitor → synth through stdin; each must
// succeed with the same viewer connected and the video back in <= 2 s.
// Results: e2e/bench/results/<label>-<n>.json. Exit 1 when a done-criterion fails.
import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import net from 'node:net';
import { homedir, tmpdir } from 'node:os';
import path from 'node:path';
import { parseArgs } from 'node:util';
import puppeteer from 'puppeteer-core';

const { values: opt } = parseArgs({ options: {
  rounds: { type: 'string', default: '1' }, label: { type: 'string', default: 's1a' },
  viewer: { type: 'string', default: 'edge' }, profile: { type: 'string', default: '42e01f' },
  switch: { type: 'boolean', default: false }, priority: { type: 'boolean', default: false }, 'no-bwe': { type: 'boolean', default: false }, 'no-hw': { type: 'boolean', default: false }, screen: { type: 'boolean', default: false },
  'measure-ms': { type: 'string' }, codec: { type: 'string' }, fallback: { type: 'boolean', default: false }, relay: { type: 'boolean', default: false },
  renew: { type: 'boolean', default: false }, 'relay-tcp': { type: 'boolean', default: false }, 'relay-tls': { type: 'boolean', default: false },
  'turn-down': { type: 'boolean', default: false }, 'audio-denied': { type: 'boolean', default: false },
  refuse: { type: 'boolean', default: false },
} });
if (opt['relay-tls']) opt['relay-tcp'] = true;
if (opt['relay-tcp'] || opt['turn-down']) opt.relay = true;
const TRANSPORT = opt['relay-tls'] ? 'tls' : 'tcp';
const TLS_CERT = path.join('native', 'src', 'testdata', 'localhost'); // .crt is its own CA
const TURN_BIN = process.env.NETSIM_TURN_BIN ?? path.join(homedir(), 'go', 'bin', opt['relay-tcp'] ? 'sp2p-turn-tcp.exe' : 'simple.exe');
const TURN_PORT = 3478 + Math.floor(Math.random() * 400);
if (opt.relay && !existsSync(TURN_BIN)) throw new Error(`TURN não encontrado em ${TURN_BIN}`);
const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, '$1')), '..');
const BIN = path.join(ROOT, 'native/target/release/native.exe');
// Free port from the OS: the old 3990-3998 range collided with the other worktrees' harnesses
// (server died with EADDRINUSE, seen as "timeout: servidor"). ponytail: tiny close-to-listen race.
const PORT = await new Promise((r) => { const s = net.createServer().listen(0, () => { const p = s.address().port; s.close(() => r(p)); }); });
const BASE = `http://localhost:${PORT}`;
const MEASURE_MS = Number(opt['measure-ms'] ?? (opt.codec ? 60_000 : 10_000));
const MIME = { h264: 'video/H264', h265: 'video/H265', av1: 'video/AV1', vp9: 'video/VP9', vp8: 'video/VP8' };
const CAP_KBPS = Number(process.env.CAP_KBPS ?? 4000); // the HW encoder overshoots ~2x at 1080p60 under 2 Mbps (no resize yet)
const CAP_SLACK = 1.5; // the BWE probes up to ~25% past the link; 6000 still proves it left the 8000 start
const LIMITS = { latencyMs: 100, workingSetMB: 200, freezeMs: 100, steadyGapMs: 500 };
const BROWSER = opt.viewer === 'firefox' ? process.env.FIREFOX_PATH : process.env.CHROME_PATH ?? [
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
].find(existsSync);
if (!existsSync(BIN)) throw new Error(`falta ${BIN}: rode cd native && cargo build --release`);
if (!BROWSER || !existsSync(BROWSER)) throw new Error(opt.viewer === 'firefox' ? 'defina FIREFOX_PATH' : 'Edge/Chrome não encontrado; defina CHROME_PATH');

const TURN_WARNING = 'Aviso: Não foi possível conectar pelo servidor de apoio. Pode ser firewall ou rede da empresa.';
const AUDIO_WARNING = 'Aviso: Não conseguimos acessar o áudio. Confira as permissões do Windows.';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const withTimeout = (p, ms, what) => Promise.race([p, sleep(ms).then(() => { throw new Error(`timeout: ${what}`); })]);

// Working set of a process, in MB (current and peak), from the OS.
function memory(pid) {
  const out = execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command',
    `$p = Get-Process -Id ${pid}; "$($p.WorkingSet64) $($p.PeakWorkingSet64) $($p.TotalProcessorTime.TotalMilliseconds)"`], { encoding: 'utf8', windowsHide: true }).trim().split(' ').map(Number);
  return { workingSetMB: +(out[0] / 2 ** 20).toFixed(1), peakWorkingSetMB: +(out[1] / 2 ** 20).toFixed(1), cpuMs: out[2] };
}

// Runs in the viewer page: frame times (requestVideoFrameCallback) and the bench clock reader
// (same encoding as e2e/bench/relay.html: 32 blocks on the top 1/8, 24-bit ms stamp + 0xa5).
const PAGE_HOOKS = () => {
  window.__frames = [];
  const watch = () => {
    const v = document.getElementById('video');
    if (!v?.requestVideoFrameCallback) return setTimeout(watch, 100);
    const tick = (now, meta) => { window.__frames.push({ t: Date.now(), w: meta.width, h: meta.height }); if (window.__frames.length > 20000) window.__frames.splice(0, 10000); v.requestVideoFrameCallback(tick); };
    v.requestVideoFrameCallback(tick);
  };
  addEventListener('DOMContentLoaded', watch);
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

async function rtpStats(page) {
  return page.evaluate(async () => {
    const pc = window.__app?.video?.upstream;
    if (!pc) return null;
    const r = { video: null, audio: null };
    (await pc.getStats()).forEach((s) => {
      if (s.type !== 'inbound-rtp') return;
      if (s.kind === 'video') r.video = { frames: s.framesDecoded, fps: s.framesPerSecond, w: s.frameWidth, h: s.frameHeight, freezes: s.freezeCount ?? 0, lost: s.packetsLost, bytes: s.bytesReceived, codec: s.codecId, keys: s.keyFramesDecoded };
      if (s.kind === 'audio') r.audio = { bytes: s.bytesReceived, packets: s.packetsReceived, samples: s.totalSamplesReceived ?? null, level: s.audioLevel ?? null, energy: s.totalAudioEnergy ?? null };
    });
    if (r.video?.codec) { const c = (await pc.getStats()).get(r.video.codec); r.video.codec = `${c?.mimeType} ${c?.sdpFmtpLine ?? ''}`.trim(); }
    return r;
  });
}

// Longest gap between presented frames in [from, to] (ms since epoch).
const maxGap = (frames, from, to) => {
  const ts = frames.map((f) => f.t).filter((t) => t >= from && t <= to);
  let gap = 0;
  for (let i = 1; i < ts.length; i++) gap = Math.max(gap, ts[i] - ts[i - 1]);
  return { maxGapMs: gap, frames: ts.length };
};

async function round(n) {
  const tlsArgs = opt['relay-tls'] ? ['-tls-port', String(TURN_PORT + 1), '-cert', `${TLS_CERT}.crt`, '-key', `${TLS_CERT}.key`] : [];
  const turn = opt.relay ? spawn(TURN_BIN, ['-public-ip', '127.0.0.1', '-port', String(TURN_PORT), '-users', 'sp2p=e2e', ...tlsArgs], { cwd: ROOT, stdio: 'ignore', windowsHide: true }) : null;
  const iceEnv = opt.relay ? { TURN_URLS: opt['relay-tcp'] || opt['turn-down'] ? `turn:127.0.0.1:${TURN_PORT}?transport=udp,turn:127.0.0.1:${TURN_PORT}?transport=tcp${opt['relay-tls'] ? `,turns:localhost:${TURN_PORT + 1}` : ''}` : `turn:127.0.0.1:${TURN_PORT}?transport=udp`, TURN_USERNAME: 'sp2p', TURN_CREDENTIAL: 'e2e', TURN_SECRET: '', CF_TURN_KEY_ID: '' } : {};
  const server = spawn(process.execPath, ['server/index.js'], { cwd: ROOT, env: { ...process.env, PORT, ...iceEnv }, stdio: ['ignore', 'pipe', 'pipe'] });
  let serverErr = '';
  server.stderr.on('data', (d) => { serverErr += d; });
  const serverT0 = Date.now();
  await withTimeout(new Promise((r, j) => {
    server.stdout.on('data', (d) => String(d).includes('stream-p2p em') && r());
    server.on('exit', (c) => j(new Error(`servidor saiu (${c}) na porta ${PORT}: ${serverErr.split('\n').find((l) => /Error/.test(l)) ?? serverErr}`)));
  }), 10_000, 'servidor');
  console.error(`[${opt.label}-${n}] servidor na porta ${PORT} em ${Date.now() - serverT0} ms`);
  const args = ['--server', BASE, '--name', 'Nativo', '--audio', opt['audio-denied'] ? 'system' : 'tone', '--profile', opt.profile, ...(opt.screen ? [] : ['--synth']), ...(opt.codec ? ['--codec', opt.codec] : []), ...(opt['no-bwe'] ? ['--no-bwe'] : [])];
  const env = { ...process.env, ...(opt['no-hw'] ? { SP2P_NO_HW_ENCODER: '1' } : {}), ...(opt.relay ? { SP2P_RELAY_ONLY: '1' } : {}), ...(opt.renew ? { SP2P_ICE_RELOAD_S: '20' } : {}), ...(opt['turn-down'] ? { SP2P_TURN_FAIL: 'all' } : {}), ...(opt['relay-tls'] ? { SP2P_TURN_FAIL: 'udp,tcp', SP2P_TEST_TURN_CA: path.join(ROOT, `${TLS_CERT}.crt`) } : {}), ...(opt['audio-denied'] ? { SP2P_AUDIO_FAIL: '1' } : {}) };
  const nat = spawn(BIN, args, { cwd: ROOT, env, stdio: ['pipe', 'pipe', 'pipe'] });
  const log = [];
  let errPartial = ''; // a line can arrive split across chunks: keep the tail until its newline
  nat.stderr.on('data', (d) => { const lines = (errPartial + d).split(/\r?\n/); errPartial = lines.pop(); log.push(...lines.filter(Boolean)); });
  let invite = null;
  const warnings = [];
  const waiting = [];
  let partial = ''; // a long stats line arrives in several chunks
  nat.stdout.on('data', (d) => {
    const lines = (partial + d).split(/\r?\n/);
    partial = lines.pop();
    for (const line of lines.filter(Boolean)) {
      const m = line.match(/^Convite: (\S+)/);
      if (m) invite = m[1];
      else if (line.startsWith('Aviso: ')) warnings.push(line.slice(7));
      else if (line.startsWith('{')) waiting.shift()?.(JSON.parse(line));
    }
  });
  const natCmd = (cmd) => withTimeout(new Promise((r) => { waiting.push(r); nat.stdin.write(`${JSON.stringify({ cmd })}\n`); }), 5000, `${cmd} do nativo`);
  const natStats = async () => (await natCmd('stats')).stats;
  const profileDir = mkdtempSync(path.join(tmpdir(), 'sp2p-1a-'));
  let browser = null;
  try {
    await withTimeout((async () => { while (!invite) await sleep(50); })(), 15_000, 'convite');
    browser = await puppeteer.launch(opt.viewer === 'firefox' ? {
      browser: 'firefox', executablePath: BROWSER, headless: true, userDataDir: profileDir,
      extraPrefsFirefox: { 'media.peerconnection.ice.loopback': true, 'media.peerconnection.ice.obfuscate_host_addresses': false, 'media.autoplay.default': 0, 'media.autoplay.blocking_policy': 0 },
    } : {
      executablePath: BROWSER, headless: true, userDataDir: profileDir,
      args: ['--autoplay-policy=no-user-gesture-required', '--mute-audio', '--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows'],
    });
    const page = (await browser.pages())[0] ?? await browser.newPage();
    await page.setViewport({ width: 1280, height: 800 });
    await page.evaluateOnNewDocument(PAGE_HOOKS);
    if (opt.relay) await page.evaluateOnNewDocument(() => { const N = window.RTCPeerConnection; window.RTCPeerConnection = class extends N { constructor(cfg = {}, ...r) { super({ ...cfg, iceTransportPolicy: 'relay' }, ...r); } }; });
    if (opt.refuse) await page.evaluateOnNewDocument(() => {
      const send = WebSocket.prototype.send;
      let done = false;
      WebSocket.prototype.send = function (m) {
        const v = JSON.parse(m);
        if (!done && v.type === 'signal' && v.data?.sdp?.type === 'answer') {
          done = true;
          v.data.sdp = { type: 'answer', sdp: v.data.sdp.sdp.replace(/^m=video \d+/m, 'm=video 0') };
          m = JSON.stringify(v);
        }
        return send.call(this, m);
      };
    });
    const browserVersion = await browser.version();
    const t0 = Date.now();
    await page.goto(`${invite}&name=Espectador&auto=1`, opt['turn-down'] ? { waitUntil: 'domcontentloaded' } : {}); // load waits on the blocked TURN
    const outage = {};
    if (opt['turn-down']) {
      await withTimeout((async () => { while (!warnings.includes(TURN_WARNING.slice(7))) await sleep(200); })(), 30_000, 'aviso "servidor de apoio"');
      outage.warnedMs = Date.now() - t0;
      outage.diag = (await natCmd('diag')).diag;
      outage.videoWhileDown = (await rtpStats(page))?.video?.frames ?? 0;
      nat.stdin.write('{"cmd":"heal"}\n{"cmd":"retry"}\n');
    }
    await withTimeout((async () => { while (!(await rtpStats(page))?.video?.frames) await sleep(200); })(), 30_000, 'primeiro quadro no espectador');
    const firstFrameMs = Date.now() - t0;
    await sleep(5000); // settle: bandwidth estimate and jitter buffer

    // ── steady state ──
    const a = await rtpStats(page);
    const tA = Date.now();
    const mA = memory(nat.pid);
    const lat = [];
    const until = Date.now() + MEASURE_MS;
    while (Date.now() < until) {
      const v = opt.screen ? null : await page.evaluate(() => window.__readClock());
      if (v !== null) lat.push(v);
      await sleep(100);
    }
    const b = await rtpStats(page);
    const secs = (Date.now() - tA) / 1000;
    const mB = memory(nat.pid);
    lat.sort((x, y) => x - y);
    const steady = {
      resolution: `${b.video.w}x${b.video.h}`,
      fps: +((b.video.frames - a.video.frames) / secs).toFixed(1),
      kbps: Math.round(((b.video.bytes - a.video.bytes) * 8) / 1000 / secs),
      freezes: b.video.freezes - a.video.freezes,
      lost: b.video.lost - a.video.lost,
      codec: b.video.codec,
      latencyMs: lat.length ? { median: lat[lat.length >> 1], p95: lat[Math.floor(lat.length * 0.95)], samples: lat.length } : 'não medido',
      audio: { kbps: Math.round(((b.audio?.bytes - a.audio?.bytes) * 8) / 1000 / secs), packetsPerS: +((b.audio?.packets - a.audio?.packets) / secs).toFixed(1), samplesPerS: b.audio?.samples !== null && a.audio?.samples !== null ? Math.round((b.audio.samples - a.audio.samples) / secs) : 'não medido', level: b.audio?.level ?? 'não medido' },
      presenter: { ...mB, cpuPctOfOneCore: +(((mB.cpuMs - mA.cpuMs) / (secs * 1000)) * 100).toFixed(1) },
      // The web viewer holds frames for the show time the server dictates (latency 'auto').
      viewerBuffer: await page.evaluate(() => ({ jitterBufferTargetMs: window.__app.video.jitterMs, showTimeMs: window.__app.latency?.targetMs ?? null })),
      maxFrameGap: maxGap(await page.evaluate(() => window.__frames), Date.now() - MEASURE_MS, Date.now()),
    };

    // ── live bitrate change: 8000 → 4000 → 8000 kbps ──
    const live = [];
    for (const kbps of [4000, 8000]) {
      const at = Date.now();
      nat.stdin.write(`${JSON.stringify({ cmd: 'bitrate', kbps })}\n`);
      await sleep(3000);
      const frames = await page.evaluate(() => window.__frames);
      live.push({ kbps, viewer: maxGap(frames, at - 200, at + 2000) });
    }

    // ── encoder failure: 1 error (frame dropped) then 2 in a row (encoder recreated) ──
    const faults = [];
    for (const nFaults of [1, 2]) {
      const at = Date.now();
      nat.stdin.write(`${JSON.stringify({ cmd: 'fault', n: nFaults })}\n`);
      await sleep(3000);
      faults.push({ injected: nFaults, viewer: maxGap(await page.evaluate(() => window.__frames), at - 200, at + 2500) });
    }
    // ── repeated failures: recreate until the fallback (main.rs FALLBACK_AFTER) ──
    const fallback = [];
    for (let i = 0; opt.fallback && i < 3; i++) {
      const at = Date.now();
      nat.stdin.write(`${JSON.stringify({ cmd: 'fault', n: 2 })}\n`);
      await sleep(3000);
      const s = await natStats();
      fallback.push({ codec: s.codec, software: s.software, warning: warnings.at(-1), viewer: maxGap(await page.evaluate(() => window.__frames), at - 200, at + 2500) });
    }
    // ── live source switch: synth → monitor 0 → synth, same viewer ──
    const switches = [];
    for (const cmd of opt.switch ? [{ cmd: 'source', monitor: 0 }, { cmd: 'source', synth: true }] : []) {
      const at = Date.now();
      nat.stdin.write(`${JSON.stringify(cmd)}\n`);
      await sleep(3000);
      const ev = (await natStats()).live.filter((e) => e.cmd === 'source').at(-1);
      switches.push({ to: cmd.monitor ?? 'synth', ev, viewer: maxGap(await page.evaluate(() => window.__frames), at - 200, at + 2500) });
    }
    // ── priority under a real tight link (CAP_KBPS uplink, no estimate override), quality vs fps ──
    const priorities = [];
    if (opt.priority) nat.stdin.write(`${JSON.stringify({ cmd: 'cap', kbps: CAP_KBPS })}
`);
    for (const value of opt.priority ? ['quality', 'fps'] : []) {
      nat.stdin.write(`${JSON.stringify({ cmd: 'priority', value })}
`);
      const trace = [];
      for (let i = 0; i < 6; i++) { await sleep(1000); const x = await natStats(); trace.push([x.bweKbps, Math.round(x.bitrate / 1000), x.targetFps, maxGap(await page.evaluate(() => window.__frames), Date.now() - 1000, Date.now()).frames]); }
      const t = Date.now();
      await sleep(3000);
      const s = await natStats();
      priorities.push({ value, targetFps: s.targetFps, bitrate: s.bitrate, bweKbps: s.bweKbps, trace, viewerFps: maxGap(await page.evaluate(() => window.__frames), t, t + 3000).frames / 3 });
    }
    if (opt.priority) nat.stdin.write(`${JSON.stringify({ cmd: 'cap', kbps: 0 })}
${JSON.stringify({ cmd: 'priority', value: 'balanced' })}
`);
    const after = await rtpStats(page);
    if (opt['audio-denied']) {
      outage.sourceWhileDenied = (await natStats()).audioSource;
      nat.stdin.write('{"cmd":"heal"}\n');
      await sleep(7000); // backoff 1, 2, 4, 5 s
    }
    // Frames presented since steady, from the <video> element: survives the new RTCPeerConnection of a
    // renegotiation (framesDecoded restarts at 0 on it). ponytail: __frames keeps the last 10-20k only.
    const framesSinceSteady = maxGap(await page.evaluate(() => window.__frames), tA + secs * 1000, Date.now()).frames;
    const ns = await natStats();
    const result = {
      label: `${opt.label}-${n}`, at: new Date().toISOString(), viewer: `${opt.viewer} ${browserVersion}`,
      source: opt.screen ? 'monitor (WGC)' : 'synth 1080p60 + relógio', offeredProfile: opt.profile, noHw: opt['no-hw'],
      measureMs: MEASURE_MS, firstFrameMs, steady, liveBitrate: live, encoderFaults: faults, fallback, switches, priorities, warnings,
      afterFaults: { resolution: `${after.video.w}x${after.video.h}`, framesSinceSteady, codec: after.video.codec },
      presenterStats: ns, presenterLog: log, outage,
    };
    const fail = [];
    if (steady.resolution !== '1920x1080') fail.push(`resolução ${steady.resolution}`);
    if (!opt.screen && steady.fps < (opt['relay-tls'] ? 50 : 55)) fail.push(`fps ${steady.fps}`);
    if (typeof steady.latencyMs === 'object' && steady.latencyMs.median >= LIMITS.latencyMs) fail.push(`latência ${steady.latencyMs.median} ms`);
    if (steady.presenter.peakWorkingSetMB >= LIMITS.workingSetMB) fail.push(`RAM ${steady.presenter.peakWorkingSetMB} MB`);
    if (!(steady.audio.packetsPerS > 40)) fail.push(`áudio ${steady.audio.packetsPerS} pacotes/s`);
    if (opt.renew) {
      const moved = log.filter((l) => l.includes('renovando TURN')).length, closed = log.filter((l) => l.includes('alocação antiga')).length;
      result.renew = { moved, closed };
      if (moved < Math.floor(MEASURE_MS / 20_000) || closed < moved - 1) fail.push(`renovação: ${moved} trocas, ${closed} fechadas`);
    }
    if (opt['relay-tcp'] && !log.join('').includes(`servidor de apoio (TURN ${TRANSPORT})`)) fail.push(`sem aviso "servidor de apoio" via TURN ${TRANSPORT}`);
    if (opt['relay-tcp'] && !ns.relayed?.includes(TRANSPORT)) fail.push(`stats.relayed ${JSON.stringify(ns.relayed)}`);
    // Over TCP only the deliberate drop (queued > 250 ms, stats turn.stale, whole run) may lose packets.
    if (opt['relay-tcp'] && steady.lost > (ns.turn?.stale ?? 0)) fail.push(`${steady.lost} pacotes perdidos sobre TCP, só ${ns.turn?.stale} descartados de propósito`);
    if (opt['relay-tcp'] && firstFrameMs > 8000) fail.push(`primeiro quadro em ${firstFrameMs} ms (fallback para TCP demorou)`);
    if (opt['turn-down']) {
      if (/e2e|sp2p=|credential/i.test(outage.diag)) fail.push('diagnóstico com credencial');
      if (!/udp .*tcp /.test(outage.diag) || !outage.diag.includes('erro:')) fail.push(`diagnóstico incompleto: ${outage.diag}`);
      if (outage.videoWhileDown) fail.push('vídeo chegou com o TURN bloqueado');
      if (ns.turnDown) fail.push('aviso de TURN ainda ativo depois de recuperar');
    } else if (warnings.includes(TURN_WARNING.slice(7))) fail.push('aviso "servidor de apoio" sem queda do TURN');
    if (opt['audio-denied']) {
      if (!warnings.includes(AUDIO_WARNING.slice(7))) fail.push('sem aviso de áudio');
      if (outage.sourceWhileDenied !== 'retrying') fail.push(`áudio negado: fonte ${outage.sourceWhileDenied}`);
      if (ns.audioSource !== 'system') fail.push(`áudio não voltou depois de liberar: ${ns.audioSource}`);
    } else if (warnings.includes(AUDIO_WARNING.slice(7))) fail.push('aviso de áudio sem falha');
    // A still monitor only sends a repeat every 100 ms (capture.rs REPEAT): gaps say nothing there.
    if (!opt.screen && (steady.freezes > 0 || steady.maxFrameGap.maxGapMs > LIMITS.steadyGapMs)) fail.push(`regime: ${steady.freezes} congelamentos, maior intervalo ${steady.maxFrameGap.maxGapMs} ms`);
    if (!opt.screen) for (const l of live) if (l.viewer.maxGapMs > LIMITS.freezeMs) fail.push(`bitrate ${l.kbps}: congelou ${l.viewer.maxGapMs} ms`);
    if (!(ns.recreates >= 1)) fail.push('falha repetida não recriou o encoder');
    if (!(result.afterFaults.framesSinceSteady > 0)) fail.push('vídeo parou depois das falhas');
    if (opt.profile !== '42e01f' && opt.viewer === 'firefox' && !ns.live.some((e) => e.event === 'fallback')) fail.push('sem fallback para 42e01f');
    if (opt.codec) {
      // After the faults: the codec the viewer decodes now must be the one the presenter switched to.
      const want = MIME[ns.codec.toLowerCase().replace('.', '')];
      if (!after.video.codec?.startsWith(want)) fail.push(`codec depois das falhas ${after.video.codec}, esperado ${want}`);
      if (!opt.fallback && !steady.codec?.startsWith(ns.notice ? MIME.h264 : MIME[opt.codec])) fail.push(`codec ${steady.codec}`);
      if (steady.freezes > 0) fail.push(`${steady.freezes} congelamentos`);
      if (steady.maxFrameGap.maxGapMs > 500) fail.push(`maior intervalo ${steady.maxFrameGap.maxGapMs} ms`);
    }
    const [pq, pf] = priorities;
    if (pq && !(pq.targetFps < 40 && pq.viewerFps < 40 && pq.bitrate <= CAP_KBPS * 1000 * CAP_SLACK)) fail.push(`prioridade qualidade: ${pq.viewerFps} fps, ${pq.bitrate} bps`);
    // fps: the sender keeps 60; what reaches the viewer dips when the BWE probes past the link and the
    // queue drops, so only demand it clearly beat quality.
    if (pf && !(pf.targetFps >= 50 && pf.viewerFps > (pq?.viewerFps ?? 0) + 10 && pf.bitrate <= CAP_KBPS * 1000 * CAP_SLACK)) fail.push(`prioridade fps: ${pf.viewerFps} fps, ${pf.bitrate} bps`);
    for (const s of switches) {
      if (!s.ev?.ok) fail.push(`troca para ${s.to}: ${s.ev?.error ?? 'sem evento'}`);
      if (s.viewer.maxGapMs > 2000) fail.push(`troca para ${s.to}: vídeo parado ${s.viewer.maxGapMs} ms`);
    }
    for (const f of fallback) if (f.viewer.maxGapMs > 2000) fail.push(`recriação (${f.codec}${f.software ? ' software' : ''}): vídeo parado ${f.viewer.maxGapMs} ms`);
    if (opt.fallback && !(ns.software && ns.codec === 'H.264')) fail.push(`falhas repetidas sem plano B (${ns.codec}${ns.software ? ' software' : ''})`);
    if (opt.fallback && !warnings.some((w) => /falhou de novo/.test(w))) fail.push(`sem aviso de plano B (${warnings.join(' | ')})`);
    // Catalog §2.9 "formato sem suporte": the window shows the same notice the stats carry.
    if (opt.codec && !opt.fallback && ns.notice && !warnings.includes(ns.notice)) fail.push(`sem aviso na janela (${ns.notice})`);
    if (opt.refuse && !ns.live.some((e) => e.event === 'fallback' && e.to === '42e01f')) fail.push('recusa sem renegociar em 42e01f');
    if (opt.refuse && !/formato recusado [^]*usando H\.264 42e01f/.test(log.join('\n'))) fail.push('sem "formato recusado" no log');
    if (opt.refuse && ns.profile !== '42e01f') fail.push(`perfil ${ns.profile}`);
    if (opt['no-hw'] && !ns.software) fail.push('sem GPU não caiu para o MFT de software');
    if (opt['no-hw'] && !warnings.some((w) => w.startsWith('Sua placa de vídeo não codifica vídeo.'))) fail.push(`sem aviso de GPU (${warnings.join(' | ')})`);
    result.failures = fail;
    mkdirSync(path.join(ROOT, 'e2e/bench/results'), { recursive: true });
    const file = path.join(ROOT, `e2e/bench/results/${opt.label}-${n}.json`);
    writeFileSync(file, `${JSON.stringify(result, null, 2)}\n`);
    console.log(`[${result.label}] ${steady.codec}${ns.notice ? ` (aviso: ${ns.notice})` : ''} ${steady.resolution} ${steady.fps} fps, ${steady.kbps} kbps, latência ${JSON.stringify(steady.latencyMs)}, buffer ${steady.viewerBuffer.jitterBufferTargetMs} ms, RAM ${steady.presenter.workingSetMB}/${steady.presenter.peakWorkingSetMB} MB, CPU ${steady.presenter.cpuPctOfOneCore}%, áudio ${steady.audio.packetsPerS} pct/s; bitrate gaps ${live.map((l) => l.viewer.maxGapMs).join('/')} ms; falhas gaps ${faults.map((f) => f.viewer.maxGapMs).join('/')} ms; recreates ${ns.recreates}; regime ${steady.freezes} congel., gap ${steady.maxFrameGap.maxGapMs} ms, perdidos ${steady.lost}; turn ${JSON.stringify(ns.turn)}${fallback.length ? `; plano B ${fallback.map((f) => `${f.codec}${f.software ? '/sw' : ''} ${f.viewer.maxGapMs} ms`).join(', ')}; aviso "${warnings.at(-1)}"` : ''}${fail.length ? `\n  FALHOU: ${fail.join('; ')}` : ''}`);
    return fail.length === 0;
  } catch (e) {
    // A timeout throws before the result file: keep the presenter log, or the failing step is blind.
    console.error(`[${opt.label}-${n}] ${e.message}; log do nativo:\n  ${log.join('\n  ')}`);
    throw e;
  } finally {
    await browser?.close().catch(() => {});
    nat.stdin.end();
    nat.kill();
    server.kill();
    turn?.kill();
    await sleep(500);
    rmSync(profileDir, { recursive: true, force: true, maxRetries: 5 });
  }
}

let ok = true;
for (let i = 1; i <= Number(opt.rounds); i++) ok = (await round(i)) && ok;
process.exit(ok ? 0 : 1);
