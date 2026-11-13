// E2E slice 6 (voice): the native app (native/, --voice tone) and a headless web peer (Chrome/Edge
// with the fake mic beep) join the same session and talk over the voice mesh (vsignal).
// Checks: each side receives the other's audio with energy above a threshold; push-to-talk on the
// native side gates what it sends (held: audio arrives; released: nothing arrives).
//
//   node e2e/native-6a-voz.js [--echo]
// --echo: the native app uses the real mic (--voice mic) and plays the web's beep out of the
// default speaker; measures the energy its mic sends with Windows AEC on vs off (--voice-aec off).
// ponytail: needs a real speaker + mic in the same room, and the plan's recorded loudspeaker test
// still needs a human ear; without a mic the run reports "sem microfone" and skips the verdict.
// Results: e2e/bench/results/s6a-voz.json. Exit 1 when a done-criterion fails.
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { parseArgs } from 'node:util';
import puppeteer from 'puppeteer-core';

const { values: opt } = parseArgs({ options: { echo: { type: 'boolean', default: false } } });
const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, '$1')), '..');
const BIN = path.join(ROOT, 'native/target/release/native.exe');
const PORT = 4010 + Math.floor(Math.random() * 9);
const BASE = `http://localhost:${PORT}`;
const MIN_RMS = 0.01; // received voice above this = audible (tone is 0.2 peak, ~0.14 RMS)
const GATED_RMS = 0.002; // PTT released: what still arrives must be below this
const BROWSER = process.env.CHROME_PATH ?? [
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
].find(existsSync);
if (!existsSync(BIN)) throw new Error(`falta ${BIN}: rode cd native && cargo build --release`);
if (!BROWSER) throw new Error('Edge/Chrome não encontrado; defina CHROME_PATH');

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const withTimeout = (p, ms, what) => Promise.race([p, sleep(ms).then(() => { throw new Error(`timeout: ${what}`); })]);

// Every RTCPeerConnection the page makes, so the test can read the voice one's stats.
const PAGE_HOOKS = () => {
  const Orig = window.RTCPeerConnection;
  window.__pcs = [];
  window.RTCPeerConnection = function (...a) { const pc = new Orig(...a); window.__pcs.push(pc); return pc; };
  window.RTCPeerConnection.prototype = Orig.prototype;
};

// Voice inbound audio on the web side: the sendrecv connection's totalAudioEnergy / duration.
async function webInbound(page) {
  return page.evaluate(async () => {
    let energy = 0, dur = 0, packets = 0;
    for (const pc of window.__pcs) {
      if (pc.connectionState === 'closed' || !pc.getTransceivers().some((t) => t.currentDirection === 'sendrecv')) continue;
      (await pc.getStats()).forEach((r) => {
        if (r.type === 'inbound-rtp' && r.kind === 'audio') { energy += r.totalAudioEnergy ?? 0; dur += r.totalSamplesDuration ?? 0; packets += r.packetsReceived ?? 0; }
      });
    }
    return { energy, dur, packets };
  });
}
const rmsBetween = (a, b) => (b.dur > a.dur ? Math.sqrt((b.energy - a.energy) / (b.dur - a.dur)) : 0);

function startNative(args) {
  const nat = spawn(BIN, ['--server', BASE, '--name', 'Nativo', '--audio', 'off', '--synth', ...args], { cwd: ROOT, stdio: ['pipe', 'pipe', 'pipe'] });
  const log = [];
  nat.stderr.on('data', (d) => log.push(...String(d).split(/\r?\n/).filter(Boolean)));
  const waiting = [];
  nat.invite = null;
  nat.stdout.on('data', (d) => {
    for (const line of String(d).split(/\r?\n/).filter(Boolean)) {
      const m = line.match(/^Convite: (\S+)/);
      if (m) nat.invite = m[1];
      else if (line.startsWith('{')) waiting.shift()?.(JSON.parse(line).stats);
    }
  });
  nat.log = log;
  nat.cmd = (v) => nat.stdin.write(`${JSON.stringify(v)}\n`);
  nat.stats = () => withTimeout(new Promise((r) => { waiting.push(r); nat.cmd({ cmd: 'stats' }); }), 5000, 'stats do nativo');
  return nat;
}
// Native side: energy received from the (only) voice peer, and what it sent.
const natVoice = (s) => { const p = Object.values(s.voice.peers)[0] ?? { recv: { sq: 0, n: 0 }, packets: 0, connected: false }; return { ...p, sent: s.voice.sent, sentPackets: s.voice.sentPackets, aec: s.voice.aec }; };
const rms = (a, b) => (b.n > a.n ? Math.sqrt((b.sq - a.sq) / (b.n - a.n)) : 0);

async function session(natArgs, body) {
  const nat = startNative(natArgs);
  const dir = mkdtempSync(path.join(tmpdir(), 'sp2p-6a-'));
  let browser = null;
  try {
    await withTimeout((async () => { while (!nat.invite) await sleep(50); })(), 15_000, 'convite');
    browser = await puppeteer.launch({
      executablePath: BROWSER, headless: true, userDataDir: dir,
      args: ['--autoplay-policy=no-user-gesture-required', '--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--disable-background-timer-throttling', '--disable-renderer-backgrounding'],
    });
    const page = (await browser.pages())[0] ?? await browser.newPage();
    await page.evaluateOnNewDocument(PAGE_HOOKS);
    await page.goto(`${nat.invite}&name=Web&auto=1`);
    await page.waitForSelector('#f-mic', { visible: true, timeout: 15_000 });
    await page.click('#f-mic'); // the fake mic (beep), like a person clicking Microfone
    await withTimeout((async () => { while (!natVoice(await nat.stats()).connected) await sleep(200); })(), 20_000, 'voz conectada');
    await sleep(1500); // jitter buffers fill
    return await body(nat, page);
  } finally {
    await browser?.close().catch(() => {});
    nat.stdin.end();
    nat.kill();
    rmSync(dir, { recursive: true, force: true });
    if (process.env.SP2P_E2E_LOG) console.error(nat.log.join('\n'));
  }
}

const server = spawn(process.execPath, ['server/index.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: ['ignore', 'pipe', 'pipe'] });
const result = { at: new Date().toISOString(), browser: path.basename(BROWSER) };
const fails = [];
try {
  await withTimeout(new Promise((r) => server.stdout.on('data', (d) => String(d).includes('stream-p2p em') && r())), 10_000, 'servidor');

  await session(['--voice', 'tone'], async (nat, page) => {
    // ── both directions, open mic ──
    const [w0, n0] = [await webInbound(page), natVoice(await nat.stats())];
    await sleep(3000);
    const [w1, n1] = [await webInbound(page), natVoice(await nat.stats())];
    result.open = { webRecvRms: rmsBetween(w0, w1), nativeRecvRms: rms(n0.recv, n1.recv), nativePackets: n1.packets - n0.packets, webPackets: w1.packets - w0.packets };

    // ── push-to-talk on, released: nothing leaves the native app ──
    nat.cmd({ cmd: 'voice', ptt: true, pttDown: false });
    await sleep(1000);
    const [w2, s2] = [await webInbound(page), natVoice(await nat.stats())];
    await sleep(2000);
    const [w3, s3] = [await webInbound(page), natVoice(await nat.stats())];
    // ── held (V down) ──
    nat.cmd({ cmd: 'voice', pttDown: true });
    await sleep(1000);
    const w4 = await webInbound(page);
    await sleep(2000);
    const [w5, s5] = [await webInbound(page), natVoice(await nat.stats())];
    result.ptt = {
      releasedWebRms: rmsBetween(w2, w3), releasedSentPackets: s3.sentPackets - s2.sentPackets,
      heldWebRms: rmsBetween(w4, w5), heldSentPackets: s5.sentPackets - s3.sentPackets,
    };
  });
  if (!(result.open.webRecvRms > MIN_RMS)) fails.push(`web não ouviu o nativo (RMS ${result.open.webRecvRms.toFixed(4)})`);
  if (!(result.open.nativeRecvRms > MIN_RMS)) fails.push(`nativo não ouviu a web (RMS ${result.open.nativeRecvRms.toFixed(4)})`);
  if (result.ptt.releasedSentPackets !== 0 || !(result.ptt.releasedWebRms < GATED_RMS)) fails.push(`PTT solto ainda enviou (${result.ptt.releasedSentPackets} pacotes, RMS ${result.ptt.releasedWebRms.toFixed(4)})`);
  if (!(result.ptt.heldSentPackets > 50) || !(result.ptt.heldWebRms > MIN_RMS)) fails.push(`PTT segurado não enviou (${result.ptt.heldSentPackets} pacotes, RMS ${result.ptt.heldWebRms.toFixed(4)})`);

  if (opt.echo) {
    // The web's beep plays out of this PC's speaker; whatever the native mic sends of it is echo.
    result.echo = {};
    for (const aec of ['on', 'off']) {
      result.echo[aec] = await session(['--voice', 'mic', '--voice-aec', aec], async (nat) => {
        const a = natVoice(await nat.stats());
        await sleep(5000);
        const b = natVoice(await nat.stats());
        return { sentRms: rms(a.sent, b.sent), recvRms: rms(a.recv, b.recv), aecControl: b.aec, noMic: nat.log.some((l) => l.includes('sem microfone')) };
      });
    }
    const { on, off } = result.echo;
    if (on.noMic || off.noMic || off.sentRms < 1e-4) result.echo.verdict = 'microfone ausente ou mudo (sem sinal): pulado, precisa de humano';
    else {
      result.echo.reductionDb = 20 * Math.log10(Math.max(off.sentRms, 1e-6) / Math.max(on.sentRms, 1e-6));
      result.echo.verdict = result.echo.reductionDb >= 10 ? 'AEC reduz o eco' : 'AEC sem efeito medido (confira o alto-falante/volume)';
    }
  }
} catch (e) {
  fails.push(e.message);
} finally {
  server.kill();
}

result.fails = fails;
mkdirSync(path.join(ROOT, 'e2e/bench/results'), { recursive: true });
writeFileSync(path.join(ROOT, 'e2e/bench/results/s6a-voz.json'), JSON.stringify(result, null, 2));
console.log(JSON.stringify(result, null, 2));
process.exit(fails.length ? 1 : 0);
