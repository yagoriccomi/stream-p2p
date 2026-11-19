// E2E slice 4: native presenter (--synth, --upload 20) → native relay (--watch) → two native
// children; a native viewer on the presenter directly is the reference. Per round, child A's
// downlink is capped at 2 Mbps ({"cmd":"cap"}): A must go to 720p (the relay's re-encode) within
// 2 s, B must stay at 1080p60 without freezing, and the re-encode must cost ≤ 15 ms per hop
// (relay transcode p95, picture decoded to access unit out). Then the cap is lifted and A goes
// back to the intact stream (10 s above 1.25×, 10 s minimum per rung).
// Last: a contended GPU ({"cmd":"slow","ms":20} on the relay) — the relay has no headroom, so A
// must keep getting the intact video (noRoom) instead of the late re-encode.
//   node e2e/native-4.js [--rounds 3] [--measure-ms 5000]
// Results: e2e/bench/results/s4-1.json. Exit 1 when a done-criterion fails.
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { parseArgs } from 'node:util';

const { values: opt } = parseArgs({ options: { rounds: { type: 'string', default: '3' }, 'measure-ms': { type: 'string', default: '5000' } } });
const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, '$1')), '..');
const BIN = path.join(ROOT, 'native/target/release/native.exe');
const ROUNDS = Number(opt.rounds);
const MEASURE_MS = Number(opt['measure-ms']);
const LIMITS = { to720S: 2, costMs: 15, othersFps: 50, capKbps: 2000, backS: 40 };
if (!existsSync(BIN)) throw new Error(`falta ${BIN}: rode cd native && cargo build --release`);
const PORT = await new Promise((r) => { const s = net.createServer().listen(0, () => { const p = s.address().port; s.close(() => r(p)); }); });
const BASE = `http://localhost:${PORT}`;

const T0 = Date.now();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const withTimeout = (p, ms, what) => Promise.race([p, sleep(ms).then(() => { throw new Error(`timeout: ${what}`); })]);
const until = async (f, ms, what, every = 300) => withTimeout((async () => { while (!(await f())) await sleep(every); })(), ms, what);

// A native process; stats() asks for its {"cmd":"stats"} line, send() writes any command.
function native(args, label) {
  const p = spawn(BIN, ['--server', BASE, ...args], { cwd: ROOT, stdio: ['pipe', 'pipe', 'pipe'] });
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
  const send = (c) => p.stdin.write(`${JSON.stringify(c)}\n`);
  const stats = () => withTimeout(new Promise((r) => { waiting.push(r); send({ cmd: 'stats' }); }), 5000, `stats ${label}`);
  return { p, log, stats, send, code: () => invite };
}

const procs = [];
const server = spawn(process.execPath, ['server/index.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: ['ignore', 'pipe', 'pipe'] });
const fail = [];
const result = { at: new Date().toISOString(), rounds: [], limits: LIMITS };
const path_ = (s) => s.latencyMs.median - s.jitterMs; // latency without the receiver's buffer
try {
  await withTimeout(new Promise((r) => server.stdout.on('data', (d) => String(d).includes('stream-p2p em') && r())), 10_000, 'servidor');
  const pres = native(['--name', 'Transmissor', '--synth', '--audio', 'tone', '--upload', '20'], 'pai');
  procs.push(pres);
  await until(() => pres.code(), 15_000, 'convite');
  const code = pres.code();
  const relay = native(['--watch', code, '--name', 'Relay'], 'relay');
  procs.push(relay);
  await until(async () => (await relay.stats()).fps >= 50, 30_000, 'relay a 60 fps');
  const direct = native(['--watch', code, '--name', 'Direto'], 'direto');
  procs.push(direct);
  await until(async () => (await direct.stats()).fps >= 50, 30_000, 'espectador direto a 60 fps');
  const a = native(['--watch', code, '--name', 'FilhoA'], 'filhoA');
  const b = native(['--watch', code, '--name', 'FilhoB'], 'filhoB');
  procs.push(a, b);
  await until(async () => (await a.stats()).fps >= 50 && (await b.stats()).fps >= 50, 30_000, 'filhos a 60 fps');
  await until(async () => (await relay.stats()).relay.connected === 2, 10_000, 'dois filhos no relay');
  await sleep(3000);
  await b.stats();
  await sleep(MEASURE_MS);
  const base = await b.stats(); // B with no cap anywhere: this machine's own freezes
  result.baseline = { fps: base.fps, freezes: base.freezes, maxGapMs: base.maxGapMs };

  for (let r = 1; r <= ROUNDS; r++) {
    const round = { round: r };
    result.rounds.push(round);
    await Promise.all([relay.stats(), b.stats(), direct.stats()]); // reset the windows
    a.send({ cmd: 'cap', kbps: LIMITS.capKbps });
    const t = Date.now();
    // From the cap, and from when the relay's estimate for A first falls below 0.9x the video
    // (the link is seen as short; rung.rs then waits 1 s on purpose). The 2 s criterion is on the latter.
    let seen = null;
    await until(async () => {
      const rs = await relay.stats();
      if (!seen && rs.relay.lanes.some((l) => l.estKbps < 0.9 * rs.relay.videoKbps)) seen = Date.now();
      return (await a.stats()).h === 720;
    }, 30_000, `rodada ${r}: filho A em 720p`, 100).catch((e) => fail.push(e.message));
    round.capTo720S = +((Date.now() - t) / 1000).toFixed(1);
    round.to720S = seen ? +((Date.now() - seen) / 1000).toFixed(1) : null;
    await sleep(MEASURE_MS);
    const [rs, as, bs, ds] = [await relay.stats(), await a.stats(), await b.stats(), await direct.stats()];
    const hop = (s) => +(path_(s) - rs.jitterMs - path_(ds)).toFixed(1);
    Object.assign(round, {
      a: { res: `${as.w}x${as.h}`, fps: as.fps, freezes: as.freezes, hopMs: hop(as), plis: as.plis, keyframes: as.keyframes, dropped: as.dropped, decodeErrors: as.decodeErrors, maxGapMs: as.maxGapMs },
      b: { res: `${bs.w}x${bs.h}`, fps: bs.fps, freezes: bs.freezes, maxGapMs: bs.maxGapMs, hopMs: hop(bs) },
      direct: { fps: ds.fps, freezes: ds.freezes, maxGapMs: ds.maxGapMs, keyframes: ds.keyframes },
      relay: { fps: rs.fps, videoKbps: rs.relay.videoKbps, childPlis: rs.relay.childPlis, fwdMsMax: rs.relay.fwdMsMax, keyframes: rs.keyframes, lanes: rs.relay.lanes, transcode: rs.relay.transcode },
    });
    if (!(round.to720S <= LIMITS.to720S)) fail.push(`rodada ${r}: 720p em ${round.to720S} s`);
    if (!(bs.fps >= LIMITS.othersFps) || bs.h !== 1080 || bs.freezes > ds.freezes) fail.push(`rodada ${r}: filho B ${bs.w}x${bs.h} ${bs.fps} fps, ${bs.freezes} congelamentos`);
    if (!(rs.relay.transcode.msP95 <= LIMITS.costMs)) fail.push(`rodada ${r}: recodificação p95 ${rs.relay.transcode.msP95} ms`);
    if (rs.relay.lanes.filter((l) => l.mode !== 'Full').length !== 1) fail.push(`rodada ${r}: degraus ${JSON.stringify(rs.relay.lanes)}`);

    a.send({ cmd: 'cap', kbps: 0 });
    const t2 = Date.now();
    await until(async () => (await a.stats()).h === 1080, LIMITS.backS * 1000, `rodada ${r}: filho A de volta a 1080p`, 500).catch((e) => fail.push(e.message));
    round.backS = +((Date.now() - t2) / 1000).toFixed(1);
    await sleep(11_000); // the 10 s minimum stay on the full rung (rung.rs MIN_STAY)
  }

  // ── contended GPU: the re-encode misses its deadline, A keeps the intact stream ──
  relay.send({ cmd: 'slow', ms: 20 });
  a.send({ cmd: 'cap', kbps: LIMITS.capKbps });
  await until(async () => (await relay.stats()).relay.noRoom, 20_000, 'relay sem folga').catch((e) => fail.push(e.message));
  await sleep(3000);
  await a.stats();
  a.send({ cmd: 'cap', kbps: 0 }); // the intact stream must flow again for A
  await sleep(2000);
  await a.stats(); // the window starts after the capped queue drained
  await sleep(MEASURE_MS);
  const [rs, as] = [await relay.stats(), await a.stats()];
  result.contended = { noRoom: rs.relay.noRoom, lanes: rs.relay.lanes, a: { res: `${as.w}x${as.h}`, fps: as.fps } };
  if (!rs.relay.noRoom || rs.relay.lanes.some((l) => l.mode !== 'Full')) fail.push(`GPU disputada: ${JSON.stringify(result.contended)}`);
  if (!(as.fps >= LIMITS.othersFps) || as.h !== 1080) fail.push(`GPU disputada: filho A ${as.w}x${as.h} ${as.fps} fps`);
  result.log = procs.flatMap((p) => p.log).filter((l) => !/hopRtt/.test(l)).slice(-150);
} catch (e) {
  fail.push(e.message);
} finally {
  result.failures = fail;
  mkdirSync(path.join(ROOT, 'e2e/bench/results'), { recursive: true });
  writeFileSync(path.join(ROOT, 'e2e/bench/results/s4-1.json'), `${JSON.stringify(result, null, 2)}\n`);
  for (const r of result.rounds) {
    console.log(`rodada ${r.round}: 720p em ${r.to720S} s, volta em ${r.backS} s; A ${r.a?.res} ${r.a?.fps} fps salto ${r.a?.hopMs} ms; ` +
      `B ${r.b?.res} ${r.b?.fps} fps, ${r.b?.freezes} congel., salto ${r.b?.hopMs} ms; recodificação p50 ${r.relay?.transcode.msP50} p95 ${r.relay?.transcode.msP95} ms a ${r.relay?.transcode.kbps} kbps (vídeo ${r.relay?.videoKbps} kbps)`);
  }
  if (result.contended) console.log(`GPU disputada: noRoom ${result.contended.noRoom}, A ${result.contended.a.res} ${result.contended.a.fps} fps`);
  console.log(fail.length ? `FALHOU: ${fail.join('; ')}` : 'OK');
  for (const p of procs) p.p.kill();
  server.kill();
  await sleep(500);
}
process.exit(fail.length ? 1 : 0);
