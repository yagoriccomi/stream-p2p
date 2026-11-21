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
  palco: { url: '/', states: Object.fromEntries(['livre', 'sua-vez', 'vez-de', 'conectando', 'pausado', 'tocando'].map((s) => [s, s])) },
};
// Palco isolado (ticket 11): sessão visível, só o .stage; resto da sessão escondido. Nome fixo "Ana".
// "tocando" = sem overlay, só o fundo (--glow + #000) onde o vídeo entra.
const stageState = (s) => {
  const $ = (id) => document.getElementById(id);
  for (const el of document.querySelectorAll('[data-screen]')) el.hidden = el.dataset.screen !== 'session';
  for (const el of document.body.children) if (el.matches('.banner')) el.style.display = 'none';
  for (const el of document.querySelector('.session').children) if (!el.classList.contains('stage')) el.style.display = 'none';
  $('ov-empty').hidden = !['livre', 'sua-vez', 'vez-de'].includes(s);
  $('ov-connecting').hidden = s !== 'conectando';
  $('ov-paused').hidden = s !== 'pausado';
  $('ov-empty-title').textContent = s === 'sua-vez' ? 'Sua vez' : s === 'vez-de' ? 'Vez de Ana' : 'Palco livre';
  $('ov-empty-text').textContent = s === 'vez-de' ? 'Ana tem até 1 minuto para começar.' : 'Um de cada vez.';
  $('ov-stream').hidden = s === 'vez-de';
  $('ov-paused-text').textContent = 'Ana pausou. O vídeo volta sozinho.';
  // Um recorte [data-cell] por filho visível do overlay (título, texto, botão, ícone).
  for (const ov of document.querySelectorAll('.stage .overlay:not([hidden])'))
    for (const [i, c] of [...ov.children].entries()) if (!c.hidden) Object.assign(c.dataset, { cell: `${ov.id}-${i}`, self: '' });
};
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
  await (screen === 'palco' ? page.evaluate(stageState, state) : page.evaluate(sc.states[state]));
  const fams = await page.evaluate(async () => {
    await document.fonts.ready;
    await Promise.all([...document.fonts].map((f) => (f.status === 'loading' ? f.loaded.catch(() => {}) : 0)));
    return [...new Set([...document.fonts].filter((f) => f.status === 'loaded').map((f) => f.family))];
  });
  if (!fams.length) console.warn('AVISO: nenhuma web font carregou (offline?); o diff vai acusar a troca de fonte');
  const cells = await page.evaluate(() => [...document.querySelectorAll('[data-cell]')].map((e) => {
    // Recorte = caixa do primeiro filho (o componente) + 6px de folga para anel e antialias.
    const r = (('self' in e.dataset ? e : e.firstElementChild) ?? e).getBoundingClientRect();
    const box = e.dataset.cell === 'icons' ? e.getBoundingClientRect() : r;
    return { name: e.dataset.cell, x: Math.floor(box.x) - 6, y: Math.floor(box.y) - 6, w: Math.ceil(box.width) + 12, h: Math.ceil(box.height) + 12 };
  }));
  await page.screenshot({ path: out });
  if (cells.length) fs.writeFileSync(`${out}.cells.json`, JSON.stringify(cells, null, 1));
  console.log(`${out} ${W}x${H} fontes: ${fams.join(', ') || '(nenhuma)'}${cells.length ? ` recortes: ${cells.length}` : ''}`);
} finally {
  await browser.close();
  srv.close();
}
