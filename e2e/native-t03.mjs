// Run with node e2e/native-t03.mjs <release/native.exe> from the worktree root.
import { spawn } from 'node:child_process';
import { createServer } from 'node:net';
import { createInterface } from 'node:readline';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const dir = mkdtempSync(path.join(tmpdir(), 'native-t03-'));
const children = [];
const port = await new Promise(resolve => {
  const s = createServer().listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => resolve(p)); });
});
const base = `http://127.0.0.1:${port}`;
function start(exe, args, env) {
  const p = spawn(exe, args, { env: { ...process.env, ...env }, stdio: 'pipe' });
  children.push(p);
  p.stderr.resume();
  return p;
}
async function until(label, check) {
  const end = Date.now() + 20000;
  while (!check()) {
    if (Date.now() > end || children.some(p => p.exitCode !== null)) throw Error(label);
    await delay(100);
  }
}
function peer(name, args) {
  const p = start(process.argv[2], ['--server', base, '--name', name, '--voice', 'tone', ...args], {
    SP2P_BIND_IP: '127.0.0.1', LOCALAPPDATA: path.join(dir, name),
  });
  const state = { chat: [], cmd: v => p.stdin.write(JSON.stringify(v) + '\n') };
  createInterface({ input: p.stdout }).on('line', line => {
    if (line.startsWith('Evento: ')) {
      const m = JSON.parse(line.slice(8));
      if (m.type === 'session') Object.assign(state, { session: m.session, me: m.me });
      if (m.type === 'chat') state.chat.push(m.text);
    } else if (line.startsWith('{')) {
      const v = JSON.parse(line);
      state.voice = (v.stats ?? v).voice;
    }
  });
  return state;
}
try {
  const server = start(process.execPath, ['server/index.js'], { PORT: port, TURN_URLS: '', CLOUDFLARE_API_TOKEN: '' });
  let ready = false;
  server.stdout.on('data', d => { ready ||= d.toString().includes('stream-p2p em'); });
  await until('servidor local', () => ready);
  const a = peer('HostT03', ['--synth', '--audio', 'off']);
  await until('criação da sala', () => a.session?.code);
  const b = peer('ViewerT03', ['--watch', a.session.code]);
  const both = [a, b];
  await until('duas pessoas nas duas instâncias', () => both.every(p => p.session?.members.length === 2));
  b.cmd({ cmd: 'rename', name: 'VisitanteT03' });
  await until('renomeação em ambas', () => both.every(p => p.session.members.some(m => m.name === 'VisitanteT03')));
  for (const [i, p] of both.entries()) p.cmd({ cmd: 'chat', text: `mensagem-${i}` });
  await until('chat bidirecional', () => both.every(p => ['mensagem-0', 'mensagem-1'].every(t => p.chat.includes(t))));
  try { await until('voz sintética bidirecional', () => {
    for (const p of both) p.cmd({cmd: 'stats'});
    return both.every((p, i) => p.voice?.peers[both[1-i].me]?.packets > 0);
  });
  } catch (e) { console.error(both.map(p => ({ me: p.me, voice: p.voice }))); throw e; }
  console.log('OK: pessoas, renomeação, chat e pacotes de voz nos dois processos.');
} finally {
  for (const p of children.reverse()) p.kill();
  rmSync(dir, { recursive: true, force: true });
}
