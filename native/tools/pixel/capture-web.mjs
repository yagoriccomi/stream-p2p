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



// Sessão (ticket 12): página real com a tela session à mostra, palco preto sem overlays e sem painel lateral
// (ponytail: glow e painel ficam para 11/13; aqui só topo, pedido, painel de quem transmite e doca).
const session = (st) => {
  const $ = (id) => document.getElementById(id);
  const icon = (b, n) => b.querySelector('use').setAttribute('href', `#i-${n}`);
  document.querySelectorAll('[data-screen]').forEach((e) => { e.hidden = e.dataset.screen !== 'session'; });
  document.querySelectorAll('.banner').forEach((e) => { e.hidden = true; });
  document.querySelector('.session').classList.add('side-off');
  document.querySelectorAll('.overlay').forEach((e) => { e.hidden = true; });
  $('stage').style.background = '#000';
  $('people-count').textContent = '(1)';
  const cell = (el, name) => { el.dataset.cell = name; el.dataset.cellSelf = ''; };
  cell(document.querySelector('.s-head'), 'topo'); cell(document.querySelector('.s-foot'), 'doca');
  const live = st !== 'padrao' && st !== 'vez' && st !== 'atalho';
  const mine = st === 'transmitindo' || st === 'recolhido';
  $('s-live').hidden = !live || st === 'pausado';
  $('s-paused').hidden = st !== 'pausado';
  $('s-who').hidden = !live; $('s-who').textContent = mine ? 'Você ao vivo' : 'Ana ao vivo';
  $('s-latency').hidden = !live; $('s-latency-ms').textContent = '1200 ms (automático)';
  if (live) { $('people-count').textContent = '(3)'; $('m-toggle').hidden = false; }
  const mic = $('f-mic'), deaf = $('f-deafen'), btn = $('f-stream');
  mic.classList.toggle('off', st !== 'ao-vivo'); if (st === 'ao-vivo') { mic.setAttribute('aria-pressed', 'true'); icon(mic, 'mic'); }
  if (st === 'ao-vivo') { $('f-unread').hidden = false; deaf.classList.add('off'); deaf.setAttribute('aria-pressed', 'true'); icon(deaf, 'deafen');
    $('s-code').textContent = 'abcd-12'; $('s-eye').setAttribute('aria-pressed', 'true'); icon($('s-eye'), 'hide-code'); }
  else $('s-code').textContent = '•••••••';
  const label = btn.querySelector('span');
  btn.classList.remove('primary');
  if (st === 'ao-vivo') { label.textContent = 'Pedir vez'; icon(btn, 'request-turn'); }
  else if (st === 'pausado') { label.textContent = 'Cancelar'; icon(btn, 'close'); }
  else if (st === 'vez') { label.textContent = 'Mostrar já'; btn.classList.add('primary'); }
  btn.hidden = mine;
  if (st === 'vez') { $('req-banner').hidden = false; $('req-text').textContent = 'Bia pediu a vez (+1 na fila).'; cell($('req-banner'), 'pedido'); }
  if (st === 'transmitindo') {
    $('pbar').hidden = false; cell($('pbar'), 'presenter');
    $('p-quality').replaceChildren(...['720p30', '1080p60', '1440p60'].map((m) => Object.assign(document.createElement('button'), { type: 'button', textContent: m })));
    $('p-quality').children[1].setAttribute('aria-pressed', 'true');
  }
  if (st === 'recolhido') { $('p-chip').hidden = false; cell($('p-chip'), 'chip'); }
};

// Ticket 16: menus, avisos, faixas e modais, nas posições de Avisos em native/ui/overlays.slint.
// Montados com o mesmo HTML que ui.js/app.js geram; modais abertos com showModal().
const mi = (label, icon, red) => `<button type="button" role="menuitem"${red ? ' class="red"' : ''}>${ic(icon, 'sm')}${label}</button>`;
const menu = (x, y, cell, head, items) => `<div data-cell="${cell}" style="position:absolute;left:${x}px;top:${y}px"><div class="menu" style="position:static;width:max-content">${head ? `<div class="menu-head"><span class="avatar">${head[1]}</span><span><b>${head[0]}</b>${head[2] ?? ''}</span></div>` : ''}${items.join('')}</div></div>`;
const toast = (kind, code, title, why, acts = '') => `<div class="err${kind === 'error' ? '' : ` ${kind}`}"><div class="t">${ic(kind === 'ok' ? 'check' : kind === 'info' ? 'info' : 'alert', 'sm')}${code ? `<span class="chip-code">${code}</span>` : ''}<span>${title}</span></div>${why ? `<p class="why">${kind === 'error' ? '<b>Por quê: </b>' : ''}${why}</p>` : ''}<div class="acts">${acts}<button class="btn ghost" type="button">Fechar</button></div></div>`;
const avisos = (st) => ({
  menus: () => [
    menu(40, 40, 'menu-pessoa', ['Ana Souza', 'AS', 'moderador(a)'], [mi('Silenciar', 'mic-off'), mi('Parar tela', 'stop'), mi('Rebaixar', 'moderator'), mi('Dar coroa', 'owner'), mi('Expulsar', 'remove-person', 1), mi('Banir', 'lock', 1)]),
    menu(360, 40, 'menu-mais', null, [mi('Silenciar', 'mic-off'), mi('Passar vez', 'pass-turn'), mi('Promover', 'moderator'), mi('Expulsar', 'remove-person', 1)]),
    menu(680, 40, 'menu-palco', null, [mi('Tela cheia', 'fullscreen'), mi('Métricas', 'stats'), mi('Chat', 'chat')]),
  ].join(''),
  toasts: () => `<div class="toasts">${[
    toast('ok', '', 'Link copiado.'),
    toast('info', '', 'Aviso', 'Você pediu a vez.'),
    toast('info', 429, 'Devagar', 'Espere um pouco antes de tentar de novo.'),
    toast('error', 423, 'Sessão trancada', 'O dono trancou a sala.', '<button class="btn primary" type="button">Tentar de novo</button>'),
  ].map((t, i) => t.replace('<div class="err', `<div data-cell="toast-${i}" data-self class="err`)).join('')}</div>`,
  faixas: () => `<div data-cell="banner">${index.match(/<div id="banner-update"[\s\S]*?<\/div>/)[0].replace(' hidden', '')}</div>`
    + `<div data-cell="conn" style="position:absolute;top:120px;left:0;width:100%;display:flex;justify-content:center"><div class="conn" style="position:static;transform:none"><svg class="i sm"><use href="#i-reconnect"/></svg><span>Conectando…</span></div></div>`,
  apelido: () => index.match(/<dialog id="dlg-rename"[\s\S]*?<\/dialog>/)[0],
  passar: () => index.match(/<dialog id="dlg-pass"[\s\S]*?<\/dialog>/)[0],
})[st]?.() ?? '';
const AVISOS_JS = {
  apelido: () => {
    const d = document.getElementById('dlg-rename'); d.showModal();
    document.getElementById('rename-input').setAttribute('aria-invalid', 'true');
    const e = document.getElementById('rename-err'); e.hidden = false;
    e.innerHTML = '<span class="chip-code">400</span><span>Escolha um apelido.</span>';
    document.activeElement.blur(); d.dataset.cell = 'dialogo'; d.dataset.self = '';
  },
  passar: () => {
    const d = document.getElementById('dlg-pass');
    document.getElementById('pass-list').innerHTML = [['B', 'Bruno', 1], ['AS', 'Ana Souza'], ['C', 'Carla']].map(([i, n, q]) =>
      `<button class="btn" type="button" style="justify-content: flex-start"><span class="avatar">${i}</span>${n}${q ? '<span class="badge role">pediu a vez</span>' : ''}</button>`).join('');
    d.showModal(); document.activeElement.blur(); d.dataset.cell = 'dialogo'; d.dataset.self = '';
  },
};

// Painel lateral (ticket 13): .side com dados fixos, mesmos de native/ui/side-panel.slint (SidePanelScreen).
const vol = (n, v) => `<span class="person-vol">${ic('volume', 'sm')}<input type="range" min="0" max="100" value="${v}" style="--p:${v}%" aria-label="Volume de ${n}"><output>${v}</output></span>`;
const person = (name, tags, v, mic, more) => `<li class="person"><span class="avatar">${name[0]}</span><span class="who"><b>${name}</b><span>${tags}</span>${v == null ? '' : vol(name, v)}</span>${ic(mic ? 'mic' : 'mic-off', 'sm')}${more ? `<button class="btn ghost icon" type="button">${ic('more')}</button>` : ''}</li>`;
const xBtn = `<button class="btn ghost icon sm side-x" type="button">${ic('close', 'sm')}</button>`;
const METRICS = [['Conexão', 'direto', 'direto'], ['Resolução', '1920×1080', '1280×720', 1], ['Captura', '1920×1080 · 60 fps', ''], ['FPS', '60', '58'],
  ['Bitrate', '6.0 Mbps', '3.9 Mbps', 1], ['Codec', 'VP9', 'VP9'], ['Limitado por', 'nenhum', ''], ['Perda', '', '0.4%'], ['Congelamentos', '', '2', 1], ['Atraso', '', '12 ms rede + 80 ms buffer']];
const panel = (st) => `<div class="session${st === 'escondido' ? ' side-off' : ''}"><aside class="side glass"${st === 'escondido' ? '' : ' data-cell="side"'} data-tab="${{ pessoas: 'people', conexao: 'metrics' }[st] ?? 'chat'}">
<section class="panel people"><div class="row"><h3 class="kicker">Na sala</h3><span class="grow"></span><button class="btn ghost small" type="button">${ic('edit-name', 'sm')}Meu apelido</button></div>
<ul class="people-list">${person('Yago (você)', `<span class="badge role">${ic('owner', 'sm')}dono(a)</span>`, null, true, false)}${person('Ana', '<span class="live-dot">● transmitindo</span>', 100, true, true)}${person('Bruno', `<span>pediu a vez (1º)</span><span class="badge role">${ic('moderator', 'sm')}moderador(a)</span>`, 80, false, true)}${person('Carla', '', 35, false, false)}</ul>
<p class="small muted">Botão direito: ações.</p></section>
<section class="panel chat"><div class="row"><h3 class="kicker">Chat</h3><span class="grow"></span>${xBtn}</div>
<div class="messages"><p class="msg system">Yago criou a sala.</p><p class="msg"><b>Ana</b><time>14:02</time><br>oi gente, já tô vendo</p><p class="msg system">Bruno entrou.</p><p class="msg"><b>Yago (você)</b><time>14:03</time><br>começando em um minuto</p></div>
<form class="composer"><input type="text" placeholder="Manda uma mensagem"><button class="btn primary icon" type="button">${ic('send')}</button></form></section>
<section class="panel metrics-panel"><div class="row"><h3 class="kicker">Conexão</h3><span class="grow"></span>${xBtn}</div>
<div class="metrics"><table><thead><tr><th></th><th>Sai de quem mostra</th><th>Chega aqui</th></tr></thead><tbody>${METRICS.map(([n, a, b, w]) => `<tr><th>${n}</th><td>${a}</td><td${w ? ' class="worse"' : ''}>${b}</td></tr>`).join('')}</tbody></table>
<p class="small muted">Chega por outra pessoa (retransmissor), que codifica o vídeo de novo.</p></div></section></aside></div>`;

const index = fs.readFileSync(path.join(WEB, 'index.html'), 'utf8');
const pages = {
  '/catalogo.html': () => {
    const head = index.slice(0, index.indexOf('</head>'));
    const sprite = index.match(/<svg width="0" height="0"[\s\S]*?<\/svg>/)[0];
    return `${head}<style>body{background:var(--bg)!important;margin:0}</style></head><body>${sprite}${catalog(state)}</body></html>`;
  },
  '/painel.html': () => {
    const head = index.slice(0, index.indexOf('</head>'));
    const sprite = index.match(/<svg width="0" height="0"[\s\S]*?<\/svg>/)[0];
    return `${head}<style>body{background:var(--bg)!important;margin:0}</style></head><body>${sprite}${panel(state)}</body></html>`;
  },
  '/avisos.html': () => {
    const head = index.slice(0, index.indexOf('</head>'));
    const sprite = index.match(/<svg width="0" height="0"[\s\S]*?<\/svg>/)[0];
    return `${head}<style>body{background:var(--bg)!important;margin:0}</style></head><body>${sprite}${avisos(state)}</body></html>`;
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

function setupState(k) {
  const $ = (id) => document.getElementById(id);
  const ic = (n) => `<svg class="i"><use href="#i-${n}"/></svg>`;
  const tabs = $('src-tabs').children;
  tabs[0].querySelector('.count').textContent = '(2)';
  tabs[1].querySelector('.count').textContent = '(5)';
  $('src-hint').hidden = true;
  $('src-grid').hidden = false;
  $('src-grid').innerHTML = ['Monitor 1', 'Monitor 2'].map((n, i) => `<button type="button" class="src" aria-pressed="${i === 0}"><span class="thumb">${ic('screen-share')}</span><span>${n}</span></button>`).join('');
  $('q-modes').innerHTML = ['720p30', '1080p60', '1440p60'].map((m) => `<button type="button" aria-pressed="${m === '1080p60'}">${m}</button>`).join('');
  $('q-upload').value = k === 'erro' ? '5' : '20';
  if (k === 'erro') {
    $('q-upload').setAttribute('aria-invalid', 'true');
    $('q-upload-err').innerHTML = '<span class="chip-code">503</span><span>O teste de upload falhou. Meça de novo ou digite o valor.</span>';
    $('q-upload-err').hidden = false;
    $('q-quota').textContent = '8 Mbps por pessoa. Seu upload envia direto para 1 pessoa; as outras 3 recebem via retransmissão (+30 ms por salto, compensado no buffer).';
    $('q-quota').classList.add('warn');
  } else {
    $('q-measured').className = 'hint ok';
    $('q-measured').innerHTML = '<span>Medido: 22 Mbps.</span>';
    $('q-measured').hidden = false;
    $('q-quota').textContent = '8 Mbps por pessoa. Seu upload envia direto para 2 pessoas; todo mundo recebe direto.';
  }
  $('apps-section').hidden = false;
  if (k === 'apps') {
    $('apps-hint').hidden = true;
    $('apps-list').innerHTML = [['Spotify', 'som', true], ['Discord', 'som · microfone', false]].map(([n, u, on]) => `<button class="switch" type="button" role="switch" aria-checked="${on}"><span><span>${n}</span><span class="small muted"> ${u}</span></span><span class="track"></span></button>`).join('');
  } else $('apps-hint').hidden = false;
  $('setup-h').textContent = k === 'swap' ? 'Trocar fonte' : 'Transmitir';
  $('q-start').lastChild.textContent = k === 'swap' ? 'Trocar fonte' : 'Começar a transmitir';
  $('setup-form').classList.toggle('swap', k === 'swap');
  // ponytail: só o diálogo sobre fundo liso; a tela atrás é do roteador (ticket 09). Com 09 pronto, compor por cima da tela real.
  for (const el of document.body.children) if (el.tagName !== 'DIALOG' && el.tagName !== 'svg' && el.tagName !== 'SCRIPT') el.style.visibility = 'hidden';
  document.body.style.background = 'var(--bg)';
  const d = $('dlg-setup');
  d.showModal();
  $('src-grid').dataset.cell = 'src-grid';
  $('q-modes').dataset.cell = 'modes';
  document.activeElement?.blur();
}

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
  // "video": quadro fixo (tools/pixel/frame.png) no lugar do <video> e um .glass sobre ele (mesma caixa do pixel.rs).
  if (s === 'video') {
    const img = Object.assign(document.createElement('img'), { src: window.__frame });
    img.style.cssText = 'flex:1;width:100%;min-height:0;object-fit:contain';
    $('video').replaceWith(img);
    const g = document.createElement('div');
    g.className = 'glass'; g.dataset.cell = 'vidro'; g.dataset.self = '';
    g.style.cssText = 'position:absolute;left:300px;top:240px;width:520px;height:200px;box-sizing:border-box';
    $('stage').append(g);
  }
  // Um recorte [data-cell] por filho visível do overlay (título, texto, botão, ícone).
  for (const ov of document.querySelectorAll('.stage .overlay:not([hidden])'))
    for (const [i, c] of [...ov.children].entries()) if (!c.hidden) Object.assign(c.dataset, { cell: `${ov.id}-${i}`, self: '' });
};

const SCREENS = {
  home: { url: '/', states: {
    padrao: () => {
      document.getElementById('ready-net').className = 'dot ok';
      document.getElementById('ready-net-text').textContent = 'Online';
      document.getElementById('bot-add').hidden = true;
      document.getElementById('banner-install').hidden = true; // PWA aparece só no Chrome; o app não tem.
    },
    // rede conectando (warn) e captura indisponível (bad), como app.js:1363-1367.
    'dots-ruins': () => {
      document.getElementById('ready-net').className = 'dot warn';
      document.getElementById('ready-net-text').textContent = 'Conectando…';
      document.getElementById('ready-cap').className = 'dot bad';
      document.getElementById('ready-cap-text').textContent = 'Só assistir';
      document.getElementById('bot-add').hidden = true;
      document.getElementById('banner-install').hidden = true; // PWA aparece só no Chrome; o app não tem.
    },
    // fieldError('create-name', 'create-err', 400, …) de app.js:454, sem o foco.
    erro: () => {
      document.getElementById('ready-net').className = 'dot ok';
      document.getElementById('ready-net-text').textContent = 'Online';
      document.getElementById('bot-add').hidden = true;
      document.getElementById('banner-install').hidden = true; // PWA aparece só no Chrome; o app não tem.
      const i = document.getElementById('create-name'), b = document.getElementById('create-err');
      i.setAttribute('aria-invalid', 'true');
      b.innerHTML = '<span class="chip-code">400</span><span>Digite um apelido. Ele aparece para quem entrar.</span>';
      b.hidden = false;
    },
  } },
  entrar: { url: '/', states: {
    padrao: () => {
      document.querySelector('[data-screen="home"]').hidden = true;
      document.querySelector('[data-screen="join"]').hidden = false;
    },
    // olho aberto (código visível) e opção "Só ouvir" marcada.
    'ouvir-olho': () => {
      document.querySelector('[data-screen="home"]').hidden = true;
      document.querySelector('[data-screen="join"]').hidden = false;
      const c = document.getElementById('join-code');
      c.value = 'ABCD-1234';
      document.querySelector('[data-eye="join-code"]').click();
      const opts = document.querySelectorAll('.voice-opt');
      opts[opts.length - 1].click();
    },
  } },
  painel: { url: '/painel.html', states: { chat: () => {}, pessoas: () => {}, conexao: () => {}, escondido: () => {} } },
  palco: { url: '/', states: Object.fromEntries(['livre', 'sua-vez', 'vez-de', 'conectando', 'pausado', 'tocando', 'video'].map((s) => [s, s])) },
  sessao: { url: '/', states: Object.fromEntries(['padrao', 'ao-vivo', 'pausado', 'vez', 'transmitindo', 'recolhido', 'atalho'].map((k) => [k, session])) },
  // Ticket 14: dlg-setup aberto no app (nativeSources), DOM montado igual a renderSetup/renderAudioApps.
  fonte: { url: '/', states: Object.fromEntries(['padrao', 'erro', 'apps', 'swap'].map((k) => [k, new Function(`(${setupState})(${JSON.stringify(k)})`)])) },
  // Gavetas (ticket 15): página real, só a gaveta aberta sobre o fundo liso, dados fixos como em native/ui/drawers.slint.
  // Estados `-fim`: a gaveta rolada até o fim (Regras e Permissões, Navegador e Salvar).
  volume: { url: '/', states: { dono: drawerAudio, 'dono-fim': drawerAudio, participante: drawerAudio, 'participante-fim': drawerAudio, vazio: drawerAudio } },
  ajustes: { url: '/', states: { padrao: drawerSettings, 'padrao-fim': drawerSettings, app: drawerSettings, 'app-fim': drawerSettings } },
  avisos: { url: '/avisos.html', states: { menus: () => {}, toasts: () => {}, faixas: () => {}, ...AVISOS_JS } },
  catalogo: { url: '/catalogo.html', states: { padrao: () => {}, erro: () => {} } },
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
  await page.evaluate(`window.__state = ${JSON.stringify(state)}; window.__frame = 'data:image/png;base64,${fs.readFileSync(path.join(HERE, 'frame.png')).toString('base64')}'; ${drawerPrep}`);
  await (screen === 'palco' ? page.evaluate(stageState, state) : page.evaluate(sc.states[state], state));
  if (state === 'video') await page.waitForFunction(() => [...document.images].every((i) => i.complete));
  if (screen === 'sessao' && state === 'atalho') { await page.hover('#s-copy'); await page.evaluate(() => { const r = document.getElementById('s-copy').getBoundingClientRect(); const t = document.createElement('i'); Object.assign(t.style, { position: 'absolute', left: `${r.x + r.width / 2 - 45}px`, top: `${r.bottom + 6}px`, width: '90px', height: '24px' }); t.dataset.cell = 'atalho'; t.dataset.cellSelf = ''; document.body.append(t); }); }
  const fams = await page.evaluate(async () => {
    await document.fonts.ready;
    await Promise.all([...document.fonts].map((f) => (f.status === 'loading' ? f.loaded.catch(() => {}) : 0)));
    return [...new Set([...document.fonts].filter((f) => f.status === 'loaded').map((f) => f.family))];
  });
  // Sem texto visível (ex.: painel/escondido) o Chrome não baixa fonte nenhuma: não é falha de rede.
  if (!fams.length && await page.evaluate(() => document.body.innerText.trim() !== '')) console.warn('AVISO: nenhuma web font carregou (offline?); o diff vai acusar a troca de fonte');
  const cells = await page.evaluate(() => [...document.querySelectorAll('[data-cell]')].map((e) => {
    // Recorte = caixa do primeiro filho (o componente) + 6px de folga para anel e antialias.
    // Recorte do próprio elemento quando marcado (data-self / data-cell-self), dos ícones e do painel.
    const own = ['icons', 'side'].includes(e.dataset.cell) || 'self' in e.dataset || 'cellSelf' in e.dataset;
    const box = (own ? e : e.firstElementChild ?? e).getBoundingClientRect();
    const y = Math.max(0, Math.floor(box.y) - 6), y2 = Math.min(innerHeight, Math.ceil(box.bottom) + 6);
    return { name: e.dataset.cell, x: Math.floor(box.x) - 6, y, w: Math.ceil(box.width) + 12, h: y2 - y };
  }).filter((c) => c.h >= 20)); // gaveta rolada: recorte só na parte visível
  await page.screenshot({ path: out });
  if (cells.length) fs.writeFileSync(`${out}.cells.json`, JSON.stringify(cells, null, 1));
  console.log(`${out} ${W}x${H} fontes: ${fams.join(', ') || '(nenhuma)'}${cells.length ? ` recortes: ${cells.length}` : ''}`);
} finally {
  await browser.close();
  srv.close();
}
