import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import WebSocket from 'ws';

// Mensagem acima de 64 KB não pode derrubar o servidor.
test('servidor sobrevive a mensagem WS acima de 64 KB', async () => {
  const PORT = String(30000 + Math.floor(Math.random() * 20000));
  const srv = spawn(process.execPath, ['server/index.js'], { env: { ...process.env, PORT }, stdio: ['ignore', 'pipe', 'pipe'] });
  try {
    await new Promise((ok) => srv.stdout.on('data', (d) => String(d).includes('http://') && ok()));
    const big = new WebSocket(`ws://localhost:${PORT}`);
    await once(big, 'open');
    big.on('error', () => {});
    big.send('x'.repeat(65 * 1024));
    await once(big, 'close');
    await new Promise((r) => setTimeout(r, 200));
    assert.equal(srv.exitCode, null, 'servidor caiu');
    const ok = new WebSocket(`ws://localhost:${PORT}`);
    await once(ok, 'open');
    ok.close();
  } finally {
    srv.kill();
  }
});
