// Captura a web de referência em PNG (1280x800, dpr 1), par de `native.exe --render-screen`.
// Uso: node capture-web.mjs <tela> <estado> <saida.png> --web=<pasta web/> [--w=1280 --h=800]
// Telas: "home" (página real, estado forçado) e "catalogo" (componentes base com o CSS da web,
// nas mesmas posições de native/ui/catalog.slint). Grava também <saida>.cells.json com os recortes
// de cada [data-cell] para o diff por componente.
// Fontes: espera o Google Fonts como a página real (bloquear muda a fonte e gera ~8% sozinho).
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const require = createRequire(path.resolve(HERE, '../../../package.json'));
const puppeteer = require('puppeteer-core');

const arg = (k, d) => (process.argv.find((a) => a.startsWith(`--${k}=`)) ?? `=${d}`).split('=').slice(1).join('=');
const [screen, state, out] = process.argv.slice(2).filter((a) => !a.startsWith('--'));
if (!out) { console.error('uso: node capture-web.mjs <tela> <estado> <saida.png> --web=<pasta web/>'); process.exit(2); }
const WEB = path.resolve(arg('web', path.resolve(HERE, '../../../web')));
const SESSION = path.resolve(WEB, '../server/session.js');
const W = +arg('w', 1280), H = +arg('h', 800);
const CHROME = process.env.CHROME ?? 'C:/Program Files/Google/Chrome/Application/chrome.exe';

// Componentes base nas posições de catalog.slint. O sprite de ícones vem do index.html da própria web.
const at = (x, y, html, cell, w) => `<div data-cell="${cell}" style="position:absolute;left:${x}px;top:${y}px${w ? `;width:${w}px` : ''}">${html}</div>`;
const ic = (n, cls = '') => `<svg class="i ${cls}"><use href="#i-${n}"/></svg>`;
const catalog = (st) => [
  at(40, 40, '<button class="btn">Entrar</button>', 'btn'),
  at(150, 40, '<button class="btn primary">Criar sala</button>', 'btn-primary'),
  at(290, 40, '<button class="btn ghost">Cancelar</button>', 'btn-ghost'),
  at(410, 40, '<button class="btn danger">Remover</button>', 'btn-danger'),
  at(540, 44, '<button class="btn small">Copiar</button>', 'btn-small'),
  at(650, 36, '<button class="btn primary big">Criar sala</button>', 'btn-big'),
  at(820, 40, `<button class="btn icon" aria-label="Microfone">${ic('mic')}</button>`, 'btn-icon'),
  at(884, 46, `<button class="btn icon sm" aria-label="Fechar">${ic('close', 'sm')}</button>`, 'btn-icon-sm'),
  at(950, 36, `<a class="btn big app-dl">${ic('download', 'sm')}App Windows</a>`, 'btn-app'),
  at(1150, 40, '<button class="btn toggle" aria-pressed="true">Mic</button>', 'btn-toggle'),
  at(40, 130, '<div class="glass card"><h2 class="kicker">Criar sala</h2><p class="hint" style="margin:0">Não precisa criar conta.</p></div>', 'glass', 320),
  at(400, 140, '<h2 class="display md" style="margin:0">Ao vivo</h2>', 'display'),
  at(800, 150, '<h2 class="kicker" style="margin:0">Antes de começar</h2>', 'kicker'),
  at(40, 260, `<input type="text" value="Yago" aria-invalid="${st === 'erro'}">`, 'input', 360),
  at(440, 260, '<input type="text" value="ab" aria-invalid="true">', 'input-invalid', 360),
  at(840, 260, `<div class="row"><input class="code" type="text" value="abcd-12"><button class="btn icon eye" aria-pressed="true">${ic('watching')}</button></div>`, 'password', 400),
  at(40, 350, '<button class="switch" role="switch" aria-checked="true"><span>Som da tela</span><span class="track"></span></button>', 'switch-on', 300),
  at(380, 350, '<button class="switch" role="switch" aria-checked="false"><span>Anti-ruído</span><span class="track"></span></button>', 'switch-off', 300),
  at(720, 348, '<div class="seg" role="radiogroup"><button aria-checked="true">Falar</button><button aria-checked="false">Só ouvir</button></div>', 'seg', 320),
  at(40, 440, '<span class="badge live">Ao vivo</span>', 'badge-live'),
  at(160, 440, '<span class="badge paused">Pausado</span>', 'badge-paused'),
  at(280, 440, '<span class="badge role">Dono</span>', 'badge-role'),
  at(400, 448, '<span class="dot ok" style="display:block"></span>', 'dot-ok'),
  at(420, 448, '<span class="dot warn" style="display:block"></span>', 'dot-warn'),
  at(440, 448, '<span class="dot bad" style="display:block"></span>', 'dot-bad'),
  at(460, 448, '<span class="dot" style="display:block"></span>', 'dot'),
  at(520, 440, `<div class="field-error">${ic('alert', 'sm')}<span>Escolha um apelido.</span></div>`, 'field-error', 400),
  `<div data-cell="icons" style="position:absolute;left:40px;top:500px;width:430px;height:48px">` +
    ['mic', 'mic-off', 'headphones', 'chat', 'settings', 'copy', 'close'].map((n, i) => `<svg class="i" style="position:absolute;left:${i * 40}px;top:0">${`<use href="#i-${n}"/>`}</svg>`).join('') +
    `<svg class="i" style="position:absolute;left:280px;top:0;color:var(--error)"><use href="#i-alert"/></svg>` +
    `<svg class="i sm" style="position:absolute;left:340px;top:2px;color:var(--violet-hover)"><use href="#i-download"/></svg>` +
    `<svg class="i xl" style="position:absolute;left:380px;top:0;color:var(--violet-text)"><use href="#i-screen-share"/></svg></div>`,
].join('\n');

const index = fs.readFileSync(path.join(WEB, 'index.html'), 'utf8');
const pages = {
  '/catalogo.html': () => {
    const head = index.slice(0, index.indexOf('</head>'));
    const sprite = index.match(/<svg width="0" height="0"[\s\S]*?<\/svg>/)[0];
    return `${head}<style>body{background:var(--bg)!important;margin:0}</style></head><body>${sprite}${catalog(state)}</body></html>`;
  },
};
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.png': 'image/png', '.webmanifest': 'application/json' };
const srv = http.createServer((q, r) => {
  let p = decodeURIComponent(new URL(q.url, 'http://x').pathname);
  if (p === '/') p = '/index.html';
  if (pages[p]) { r.writeHead(200, { 'content-type': 'text/html' }).end(pages[p]()); return; }
  const f = p === '/session.js' ? SESSION : path.join(WEB, p); // como server/index.js serve
  if (!(f.startsWith(WEB) || f === SESSION) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404).end(); return; }
  r.writeHead(200, { 'content-type': types[path.extname(f)] ?? 'application/octet-stream' }).end(fs.readFileSync(f));
}).listen(0);

const SCREENS = {
  home: { url: '/', states: { padrao: () => {
    document.getElementById('ready-net').className = 'dot ok';
    document.getElementById('ready-net-text').textContent = 'Online';
    document.getElementById('bot-add').hidden = true;
  } } },
  catalogo: { url: '/catalogo.html', states: { padrao: () => {}, erro: () => {} } },
  // Gavetas (ticket 15): página real, só a gaveta aberta sobre o fundo liso, dados fixos como em native/ui/drawers.slint.
  // Estados `-fim`: a gaveta rolada até o fim (Regras e Permissões, Navegador e Salvar).
  volume: { url: '/', states: { dono: drawerAudio, 'dono-fim': drawerAudio, participante: drawerAudio, 'participante-fim': drawerAudio, vazio: drawerAudio } },
  ajustes: { url: '/', states: { padrao: drawerSettings, 'padrao-fim': drawerSettings, app: drawerSettings, 'app-fim': drawerSettings } },
};
// Roda no navegador (injetada como global antes do estado).
function drawerPrep() {
  const $ = (i) => document.getElementById(i);
  const s = document.createElement('style');
  s.textContent = 'body{background:var(--bg)!important} body>:not(dialog){visibility:hidden}';
  document.head.append(s);
  const opts = (sel, list) => $(sel).replaceChildren(...list.map((t) => Object.assign(document.createElement('option'), { text: t })));
  const range = (r, v) => { r.value = v; r.style.setProperty('--p', `${((v - r.min) / (r.max - r.min)) * 100}%`); if (r.nextElementSibling?.tagName === 'OUTPUT') r.nextElementSibling.textContent = v; };
  // Recortes: cabeçalho e cada seção visível da gaveta.
  window.__cells = (d) => { if (window.__state.endsWith('-fim')) d.scrollTop = d.scrollHeight; [d.querySelector('.dlg-head'), ...d.querySelectorAll('.section:not([hidden])')].forEach((e, i) => { e.dataset.cell = i ? `secao${i}` : 'cabecalho'; e.setAttribute('data-self', ''); }); };
  return { $, opts, range };
}
function drawerAudio() {
  const { $, opts, range } = drawerPrep();
  const state = window.__state.replace('-fim', '');
  range($('mx-stream'), 50); range($('mx-voice'), 50); range($('mic-gain'), 100);
  const ic = (n) => `<svg class="i"><use href="#i-${n}"/></svg>`;
  $('mx-people').innerHTML = state === 'vazio' ? '<p class="small muted">Quando alguém entrar, o volume de cada pessoa aparece aqui.</p>'
    : [['Ana', 70, false], ['Bruno', 50, true]].map(([n, v, m]) => `<div class="mix-row"><label class="name">${n}</label><input type="range" min="0" max="100" value="${v}" style="--p:${v}%"><output>${v}</output><button class="btn icon${m ? ' off' : ''}" type="button" aria-pressed="${m}">${ic(m ? 'mute' : 'volume')}</button></div>`).join('');
  opts('dev-in', ['Padrão do sistema']); opts('dev-out', ['Padrão do sistema']);
  $('rules').hidden = state !== 'dono';
  $('end-all').hidden = state !== 'dono';
  const Y = '<td class="yes"><svg class="i sm"><use href="#i-check"/></svg></td>', N = '<td class="no">—</td>';
  const rows = [['Passar a vez / aprovar pedido', 3], ['Tirar alguém da transmissão', 2], ['Silenciar para todos', 2], ['Remover da sessão', 2], ['Trancar a sessão', 2],
    ['Bloquear (403)', 1], ['Nomear moderadores', 1], ['Passar a coroa', 1], ['Mudar regras', 1], ['Encerrar para todos', 1]];
  $('matrix').innerHTML = `<thead><tr><th scope="col">Ação</th>${['Dono', 'Moderador', 'Transmitindo', 'Participante'].map((c) => `<th scope="col">${c}</th>`).join('')}</tr></thead><tbody>`
    + rows.map(([l, k]) => `<tr><th scope="row" style="font-weight: 400">${l}</th>${[0, 1, 2, 3].map((i) => (i < k ? Y : N)).join('')}</tr>`).join('') + '</tbody>';
  $('dlg-audio').showModal();
  document.activeElement?.blur();
  window.__cells($('dlg-audio'));
}
function drawerSettings() {
  const { $, opts } = drawerPrep();
  opts('set-codec', ['Automático (normalmente VP8)']); opts('set-priority', ['Balanceado']); opts('set-latency', ['Automático (recomendado)']);
  $('set-codec-hint').textContent = 'Vale para a próxima transmissão ou retransmissão. H.264 costuma usar a placa de vídeo; AV1 e VP9 dão mais qualidade por Mbps, com mais CPU.';
  $('set-encoder').textContent = 'Ao transmitir, aqui aparece se o vídeo é codificado na placa de vídeo ou no processador.';
  $('set-latency-now').textContent = 'Durante uma transmissão, aqui aparece o atraso recomendado para a rede de quem está assistindo.';
  $('set-upload').value = 20;
  $('set-support').innerHTML = ['✓ Transmitir a tela (getDisplayMedia)', '✓ Contexto seguro (HTTPS ou localhost)', '✓ Atraso igual para todos (jitterBufferTarget)', '✓ Escolher a saída de áudio', '✓ Escolher o codec'].map((t) => `<li>${t}</li>`).join('');
  $('set-app').hidden = !window.__state.startsWith('app');
  $('set-app-version').textContent = 'Você está na versão 0.9.0 do app.';
  $('dlg-settings').showModal();
  document.activeElement?.blur();
  window.__cells($('dlg-settings'));
}
const sc = SCREENS[screen];
if (!sc?.states[state]) { console.error(`tela/estado desconhecido: ${screen} ${state}`); srv.close(); process.exit(2); }

const browser = await puppeteer.launch({
  executablePath: CHROME, headless: true,
  args: ['--font-render-hinting=none', '--hide-scrollbars', '--force-color-profile=srgb'],
});
try {
  const page = await browser.newPage();
  await page.setViewport({ width: W, height: H, deviceScaleFactor: 1 });
  await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
  await page.goto(`http://localhost:${srv.address().port}${sc.url}`, { waitUntil: 'networkidle0' });
  await page.addStyleTag({ content: '#conn{display:none!important} *{caret-color:transparent!important}' + (process.env.EXTRA_CSS ?? '') });
  await page.evaluate(`window.__state = ${JSON.stringify(state)}; ${drawerPrep}`);
  await page.evaluate(sc.states[state]);
  if (process.env.DUMP) console.log(await page.evaluate(process.env.DUMP));
  const fams = await page.evaluate(async () => {
    await document.fonts.ready;
    await Promise.all([...document.fonts].map((f) => (f.status === 'loading' ? f.loaded.catch(() => {}) : 0)));
    return [...new Set([...document.fonts].filter((f) => f.status === 'loaded').map((f) => f.family))];
  });
  if (!fams.length) console.warn('AVISO: nenhuma web font carregou (offline?); o diff vai acusar a troca de fonte');
  const cells = await page.evaluate(() => [...document.querySelectorAll('[data-cell]')].map((e) => {
    // Recorte = caixa do primeiro filho (o componente) + 6px de folga para anel e antialias.
    const r = (e.firstElementChild ?? e).getBoundingClientRect();
    const box = e.dataset.cell === 'icons' || e.hasAttribute('data-self') ? e.getBoundingClientRect() : r;
    const y = Math.max(0, Math.floor(box.y) - 6), y2 = Math.min(innerHeight, Math.ceil(box.bottom) + 6);
    return { name: e.dataset.cell, x: Math.floor(box.x) - 6, y, w: Math.ceil(box.width) + 12, h: y2 - y };
  }).filter((c) => c.h >= 40)); // recorte só na parte visível (gaveta rolada)
  await page.screenshot({ path: out });
  if (cells.length) fs.writeFileSync(`${out}.cells.json`, JSON.stringify(cells, null, 1));
  console.log(`${out} ${W}x${H} fontes: ${fams.join(', ') || '(nenhuma)'}${cells.length ? ` recortes: ${cells.length}` : ''}`);
} finally {
  await browser.close();
  srv.close();
}
