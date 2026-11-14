# PLANO DE EXECUÇÃO — app-nativo

| Campo | Valor |
|---|---|
| **Tarefa** | `app-nativo` |
| **Origem** | descrição livre (mapa `.scratch/app-nativo-vs-enxuto/`) |
| **Tipo** | História |
| **Modo de execução** | 🔁 Loop no planejamento; construção fora deste mapa |
| **Data** | 2026-11-09 |
| **Branch** | `feature/app-nativo-<fatia>` (uma por fatia) |
| **ADR** | `docs/planos/ADR-app-nativo.md` |

---

## 1. Enunciado Canônico

- **Problema:** o app Tauri/WebView2 fica acima de 100 ms com captura real, cai para 534–801p e gasta ~190–228 MB (transmissor e relays Edge) [ADR §1].
- **Resultado esperado:** o executável nativo em Rust (`native/`) transmite, assiste e repassa com paridade ao Tauri e substitui o Tauri pela atualização automática.
- **Como validar:**
  - < 100 ms de ponta a ponta;
  - < 15 ms por salto;
  - RAM < 200 MB de working set por processo;
  - 1080p60 na NVIDIA;
  - paridade de [r10] marcada item a item.

## 2. Escopo

**Vou fazer:** as fatias da seção Fatias.

**NÃO vou fazer** [#8]:
- iPhone/Safari iOS garantido [a006#3];
- assinatura de código paga [a008#2];
- SDKs NVENC/AMF/VPL diretos [03];
- simulcast/SVC [09];
- mudar o protocolo WS ou o servidor [11];
- mexer no fluxo da web, exceto o aviso do Firefox [a008#7].

## 3. Premissas Assumidas

| # | Premissa | Por quê | Se estiver errada… |
|---|---|---|---|
| P1 | Meta de RAM contra o working set, não private bytes | 07 mediu 155 MB WS / 308 MB private; a meta só fecha no WS [#99] | Rever a meta ou trocar o caminho de render (DComp direto) |
| P2 | Uma fatia = uma sessão de agente com critério medível | Pedido do ticket 12 [#31] | Dividir a fatia em a/b |
| P3 | Medições na RTX 4060 Ti deste PC até a fatia 13 | Único hardware disponível [a002#6] | Números de AMD/Intel saem na fatia 13 |
| P4 | Bancadas `e2e/bench/native` e `proto07` são fonte de código a portar, não dependência | São protótipos descartáveis [#6] | — |
| P5 | Meta de 100 ms medida pela mediana e inclui os ~60 ms de jitter buffer que o servidor define (`server/topology.js:14`) | 1a: mediana 95–97 ms, p95 107–110 ms [Loop] | Reduzir `jitterMs` do servidor para o nativo ou cobrar o p95 |
| P6 | Congelamento de 99–122 ms ao recriar o encoder na troca de bitrate fica para a fatia 8 | Meta de 100 ms é escolhida, não medida [Loop] | Trocar bitrate sem recriar o MFT (`CODECAPI_AVEncCommonMeanBitRate`) já na 1a |
| P7 | Fatias empilhadas: cada uma parte da branch da fatia de que depende, PR contra `feature/app-nativo` | Merge é do usuário (Regra nº 6) | Rebase quando o usuário mergear a anterior |

## 4. Decisão Visual

- **Tem superfície visual?** Sim: toda a UI do app.
- **Precisa de mockup?** Não: mesmo visual e fluxo da web atual [a003#12]. `web/index.html` e `styles.css` são a referência.
- **`design-de-interface-projeto` acionada?** Na fatia 2 (tela de assistir) e na fatia 6 (voz/chat), para portar os tokens de tema para `.slint`.
- **Referência visual existente:** `web/index.html`, `web/styles.css`, `docs/design/*.html`.

## 5. Terreno

| Arquivo | Papel hoje | O que muda |
|---|---|---|
| `e2e/bench/native/src/bin/presenter.rs` | captura WGC + MFT + str0m (bancada) | portar para `native/` (fatia 1) |
| `e2e/bench/native/src/main.rs` | relay RTP + BWE (bancada) | portar (fatias 3–4) |
| `e2e/bench/native/src/bin/transcode.rs` | recodificação 1080p→720p | portar (fatia 4) |
| `e2e/bench/proto07/src/main.rs` | Slint + vídeo D3D11→wgpu | portar (fatias 1b e 2) |
| `app/src-tauri/src/sysaudio.rs` | WASAPI loopback | desacoplar e mover (fatia 1a) |
| `app/src-tauri/src/cli.rs`, `main.rs` | CLI, bandeja, instância única, deep link | portar (fatia 9) |
| `app/src-tauri/hooks.nsh`, `tauri.conf.json` | instalador/updater | base da fatia 9 |
| `web/*.js` | lógica do produto | referência de comportamento; só `app.js`/`stream.js` ganham o aviso do Firefox (fatia 14) |
| `native/` | — | criar |

**Reaproveitamento** [#6]: ver ADR §2.1 (linha "Reaproveitado do Tauri").
**Convenções locais** [#5][#13]: Rust 2021, crate `windows` 0.62, mensagens WS iguais a `server/index.js:307-446`, textos em pt-BR.

## 6. Passos Atômicos

Cada fatia tem os seus passos atômicos, detalhados pelo agente no início da sessão. A ordem e o aceite estão na seção Fatias.

## Fatias

Limites marcados com **(meta escolhida)** não vêm de medição nem de decisão do usuário: são do autor do plano e podem ser revistos. `[#n]` = prática n de `~/.openclaude/skills/executar-projeto/references/100-melhores-praticas.md`; `[a008#n]` = item n de `answers/… 008.md`.

Ordem obrigatória: transmitir primeiro, com o teste de CPU do redesenho junto [a008#8, #9]. A fatia 1 foi dividida em **1a** e **1b**. Motivo: portar o presenter com sinalização WS real, áudio do sistema e o catálogo inicial, mais as três alternativas de render (skia, redesenho parcial, swap chain), não cabe numa sessão. Cada metade é medível sozinha. Elas se encaixam numa única janela no fim da 1b.

| Fatia | Módulo | Depende de | Critério de aceite medível | Estado |
|---|---|---|---|---|
| **1a** Transmitir pelo app (sem UI rica) | `native/` (núcleo: captura, encode, str0m, cliente WS, sysaudio) | — | Cria sessão no servidor real e um espectador Chrome/Edge/Firefox recebe 1080p60 com áudio do sistema. Latência ponta a ponta < 100 ms e transmissor < 200 MB WS (bancada: 30 MB, 87–103 ms [05]). Espectador que rejeita o formato não derruba o processo e cai para 42e01f [19]. Troca de bitrate ao vivo sem congelar > 100 ms (meta escolhida) [13] | PR #4 pronto (PASS; ressalvas P5/P6) |
| **1b** Tela de transmitir + teste de CPU do redesenho | `native/ui` | 1a | Janela Slint com picker e prévia do vídeo a 60 Hz. Mede CPU de femtovg × `renderer-skia` × redesenho parcial × swap chain/DComp sob a UI, 3 rodadas cada, e escolhe uma com CPU ≤ 25 % de um núcleo (meta escolhida; hoje 85–89 % com vídeo [07]); se nenhuma chegar, registra o melhor número e abre pergunta. Narrador lê os campos (UIA) [07] | PR #5 pronto (PASS na 2ª verificação; swapchain 5–9 % CPU) |
| **2** Assistir | `native/viewer` | 1b | Recebe de transmissor web e nativo; 1080p60 decodificado na GPU com `MF_LOW_LATENCY`. Latência até o vsync medida (hoje só até o submit: p50 16,5 ms [07]). Espectador < 200 MB WS. Perda: congela + PLI ≤ 1/500 ms [08]. Áudio Opus em sincronia por Sender Reports | `feature/app-nativo-2-assistir` PASS na 2ª verificação: web e nativo 1080p60, latência até o vsync p50 84–86 ms, pico 93–96 MB, A/V −63 ms; perda congela e pede PLI; correção `91b5043` (low latency do decoder exige VT_UI4) |
| **3** Repassar intacto | `native/relay` | 2 | Nativo assiste e repassa RTP intacto a um filho web e a um nativo; < 15 ms por salto (bancada 2–7 ms [05 2a]); +RAM do repasse < 10 MB (meta escolhida; bancada 4 MB [05 2a]); reconexão sem 409 (prazo 10 s, backoff 1/2/4/5 s [11]) | `feature/app-nativo-3-repassar` PASS na 2ª verificação (`76f4174`: repassa ao sair do próprio buffer, como a web; filhos com buffer 13–20 ms): salto −3 a 6 ms contra espectador direto, atraso do relay p95 1,4 ms (máx 4 ms), +RAM ≤ 7,5 MB, reconexão ≤ 0,9 s sem 409. 3b `feature/app-nativo-3b-rtx-filhos` PASS: relay desembrulha o RTX e repassa uma vez cada seq (`b54ec29`); e2e `--loss` confere fps ≥ 50 e PLIs dos filhos (`e5504c9`); com 0,5 % de perda filhos a 57–60 fps, ≤ 2 PLIs, atraso do relay p95 1,4 ms; a base falha o mesmo teste. 3c `feature/app-nativo-3c-perfil-filhos` PASS (`3645896`, `450a634`): relay oferece aos filhos o perfil que o pai negociou (42e01f, 42001f, 4d001f) e re-oferece se o pai muda; e2e padrão, `--profile main` (com e sem 0,5 % de perda) e `42001f`: filhos 1080p 58,7–60,7 fps, salto −7 a 3 ms, 0 PLI; filho que recusa o perfil sai com `aviso:` sem cair; ponytail: filho que recusa fica sem vídeo até a recodificação (fatia 4), troca de perfil com filhos já ligados só revista no código |
| **4** Recodificação sob demanda + realocação | `native/relay` + `server/topology.js` só se precisar de mensagem nova (precisa de pergunta antes) | 3 | Com netsim limitando um filho a 2 Mbps, só ele recebe 720p em ≤ 2 s (meta escolhida; BWE abaixo de 2 Mbps em 3,3–4,0 s [18]), sem congelar os outros; custo ≤ 15 ms por salto (medido 4,2 ms [18]). Com a GPU disputada, o filho vai para outro relay com folga ou recebe o vídeo intacto [a008#4]. BWE entre dois relays nativos coerente (hoje ausente [18]) | aberta |
| **5** TURN | `native/net` | 1a | Conecta via coturn e Cloudflare em UDP, TCP e TLS 443, com credencial de `/ice.json` renovada antes de expirar [15]. Catálogo: aviso "servidor de apoio" | `feature/app-nativo-5-turn` pronta (PASS na 2ª verificação): UDP com pacer 50 Mbps e renovação de credencial; latência > 100 ms em bancada carregada, igual à base. 5b `feature/app-nativo-5b-turn-tcp` PASS: TCP/TLS com fallback UDP→TCP→TLS e aviso "servidor de apoio"; 60 s por TCP com 0 congelamentos, 1º quadro ~5 s; TLS 443 só com teste de unidade; 1 de 4 renovações UDP teve gap de 2,2 s com CPU 100 %, não reproduzido |
| **6** Voz, chat e moderação | `native/voice`, `native/ui` | 2 | Voz em mesh com Opus, AEC/NS do Windows e PTT V [a008#6]. Teste de eco com alto-falante: o outro lado não ouve o próprio eco (avaliação gravada). Mixer, volume por pessoa, chat, renomear, passar a vez, silenciar, remover e banir iguais à web [r10] | 6a (voz) `feature/app-nativo-6a-voz` PASS: mesh Opus, AEC/NS do Windows, PTT V, M/D; volume por pessoa só por stdin; teste de eco precisa de humano (mic deste PC manda zeros). 6b `feature/app-nativo-6b-chat-moderacao` PASS: chat, renomear, passar a vez, silenciar, remover e banir pela matriz CAN, volume por pessoa na janela; e2e `native-6b-chat.js` 8/8; ponytail: promover/passar a dona, confirmação antes de remover, horário no chat; falta ver na tela e testar com o Narrador. Achado fora do escopo: mensagem WS > 64 KB derruba o servidor (`server/index.js:466`), anterior à fatia |
| **7** Demais formatos | `native/codec` | 2, 4 | VP8, VP9 (libvpx), AV1 (MFT ou dav1d) e H.265 (MFT) assistidos a 1080p60; transmitir onde a máquina permite, e o resto cai para H.264 com aviso [a005#1]. SDP anuncia só o que a máquina faz [20] | 7a (transmitir) `feature/app-nativo-7a-codecs` PASS: H.264/H.265/AV1 por MFT NVIDIA, VP8/VP9 caem para H.264 com aviso (libvpx ponytail); assistir os formatos espera a fatia 2; timeout do e2e era colisão de porta entre worktrees (EADDRINUSE), corrigido em `0f00a3d` com porta livre do SO. 7b (assistir) `feature/app-nativo-7b-assistir-codecs` PASS: H.265 e AV1 1080p60 p50 82–85 ms, pico ≤ 102 MB; SDP do espectador anuncia só decoders que abrem; sem extensão da Store cai para H.264 (só simulado por `SP2P_TEST_NO_DEC`); decoders da Store sem low latency, sem efeito medido; aviso de fallback só no log do espectador (ponytail); repetição sob carga deu 50,6 fps |
| **8** Catálogo de problemas | `native/ui` + todos | 1a–7 | Cada linha do ADR §2.9 tem teste que provoca o problema e confere aviso, atalho e plano B. Inclui investigar a causa do `0x8000FFFF` e a recuperação [13] | 8a `feature/app-nativo-8a-mft-erro`: causa do `0x8000FFFF` achada (ProcessOutput sem METransformHaveOutput após FLUSH); PASS na 2ª verificação (`8e8c8a9`: recuperação sem `exit`, backoff 1–30 s; `928eb05`: harness por `<video>`); backoff no meio da transmissão só com teste de unidade. 8b `feature/app-nativo-8b-turn-audio` (sobre a 5b) PASS: TURN fora e áudio negado avisam com atalho e plano B; avisos só no stdout (a 5b não tem janela), atalhos pelo stdin (`retry`, `diag`, `audioSettings`, `heal`); e2e `--relay-tls` com TURN sobre TLS local (`fbc0199`, `e7c953e`): 59,6–59,8 fps, 0 congelamentos; certificado de teste só via `SP2P_TEST_TURN_CA`, validação continua ligada; só o apresentador usa TLS; ressalvas corrigidas: aviso de TURN só quando o espectador depende do TURN (`3e19c6b`, `Peer::needs_turn`), log do áudio mostra a próxima espera (`f3d38b5`). 8c `feature/app-nativo-8c-sem-gpu` (sobre a 8a) PASS: sem GPU cai para MFT de software com aviso, 1080p60 a ~154–181 % CPU e 133–148 MB; dica só em texto (ponytail); rebase sobre a 8a corrigida feito (`d32dda2`): 20 testes, `--no-hw` 1080p60 p50 81 ms, 132 MB. 8d `feature/app-nativo-8d-catalogo` (sobre a 8c) PASS: formato sem suporte avisa "Seu PC não consegue enviar VP9. Mudamos para H.264." no log e na janela, 1080p60 p50 79–85 ms; espectador que recusa (`--refuse`, `m=video 0`) renegocia 4d001f → 42e01f sem cair, p50 77–80 ms; ponytail: atalho de formato (janela sem seletor), Firefox real não testado (não instalado), próximo `Aviso:` sobrescreve o anterior na janela |
| **9** Instalador + updater + recursos do Tauri | `native/` (bundle, bandeja, CLI, deep link, instância única) | 1b | NSIS por usuário pt-BR com `hooks.nsh`; `latest.json` + minisign no GitHub; deep link `streamp2p://join` abre o nativo; CLI com os testes de `cli.rs` passando | `feature/app-nativo-9-instalador` entregue; verificação PASS exceto desinstalador barrado pelo Defender, corrigido em `41f513d` (manifesto e versão como o Tauri); bandeja a conferir à mão |
| **10** Medir o GOP | `native/` (bancada) | 3, 4 | Compara GOP 10 s + PLI × 2 s × 5 s: congelamento médio após perda e banda média, 3 rodadas cada; decide o intervalo [a008#5] | aberta |
| **11** Paridade | — (checklist) | 1a–9 | Cada linha de [r10] marcada como feita ou "some", com evidência | rascunho `PARIDADE-app-nativo.md`: 46 itens, feito 32, some 4 (picker Chromium, flags WebView2, IPC, PWA), pendente 1 (repasse), falta 9, que viram a fatia 15; reconferir depois do merge das branches empilhadas |
| **15** Lacunas de paridade | `native/ui`, `native/` | 11 | 15a (transmitir): trocar fonte ao vivo, áudio só da janela, excluir apps e listar sessões de áudio, prioridade qualidade/balanceado/fps, speedtest de upload. 15b (sala): boost e saída do mixer, pedir a vez e pausar, salvar posição/tamanho da janela, "silenciar mic" da bandeja ligado à voz. Cada item com teste ou e2e | 15a `feature/app-nativo-15a-paridade-transmitir`: 6 itens entregues; PASS na 2ª verificação: BWE ligado por padrão sem a latência de 1,5 s (`29fcadf`: o pacer do str0m pedia vários timeouts por volta e só um era entregue), p50 74–77 ms; faixa morta do bitrate relativa à taxa atual (`848fed8`); speedtest com resposta ilegível vira erro e tem timeout de leitura e escrita (`1c8c4f4`); e2e `--priority` com limite real de 4 Mbps (`d2b65ec`, `6fc3431`): qualidade cai para 20–24 fps, fps segura 59–60; ponytail: abaixo de 2 Mbps o encoder da GPU manda ~2× o alvo (sem reduzir a resolução). 15b `feature/app-nativo-15b-paridade-sala` PASS: boost até 200 % e saída do mixer, pedir a vez/pausar, posição da janela, `ui::toggle_mic` para a bandeja (ligar no merge com a 9); correção `06481a0`: referência do AEC segue a saída escolhida (eco real precisa de humano); `9e760d6` limita o tamanho salvo da janela; ponytail: lista de saídas lida ao abrir, botão de vez não expira sozinho |
| **12** Migração do Tauri | `app/` (última versão) + release | 11, 13 | A última atualização do Tauri instala o nativo, migra `server.txt` e `device` e remove o Tauri. Rollback: republicar o `latest.json` do Tauri [a008#3] | aberta |
| **13** Validação AMD/Intel e segundo PC | — (HITL) | 11 | Lista de verificação e executável para o usuário; AMD e Intel com troca ao vivo e `FLUSH` na Intel [14]; dois PCs em rede real < 100 ms | roteiro pronto (`cfe52fe`, `VALIDACAO-HITL-app-nativo.md`): 10 cenários (AMD, Intel com `FLUSH`, dois PCs, eco, bandeja, Narrador, áudio só da janela, saída do mixer com AEC, posição da janela, Firefox); cada cenário diz de qual branch gerar o executável até o merge; aguarda a pessoa |
| **14** Aviso do Firefox na web | `web/` | — | Espectador Firefox vê a dica com link do app [a008#7]; testes `e2e` passam | PR #3 pronto (PASS) |

Paralelismo possível: 5 e 14 rodam a qualquer momento depois da 1a; 9 depois da 1b.

## 7. Impacto em Dados e Contratos

- **Banco de dados:** nenhum.
- **Contrato de API:** WS inalterado [11]. A realocação da fatia 4 pode exigir mensagem nova: só com pergunta antes.
- **Configuração:** `server.txt` e `device` passam de `localStorage` para um arquivo do app [r10].
- **Dados pessoais (LGPD):** apelido e `device` aleatório, como hoje; sem login.

## 8. Plano de Testes

| Nível | O que cobre | Caminho de falha coberto |
|---|---|---|
| Unidade [#41] | histerese do BWE, SDP/fallback de formato, CLI, parsing de `/ice.json` | formato recusado, credencial expirada |
| Integração [#42] | `e2e/bench-relay.js` com nós nativos e navegadores (Chrome, Edge e Firefox headless com IP de LAN) | perda/limite via `e2e/netsim.js`, TURN fora |
| E2E [#43] | sessão real no servidor: transmitir, assistir, repassar, voz | reconexão, catálogo §2.9 |

**Comando para rodar:** `cargo test` em `native/`; `node --test e2e/`; bancadas `e2e/bench-relay.js` com `BENCH_*`.

## 9. Riscos e Rollback

Ver ADR §5.

**Rollback** [#84]: até a fatia 12, o Tauri segue distribuído e nada muda para o usuário. Depois da 12, republicar o `latest.json` do Tauri.

## 10. Definição de Pronto

- [ ] Todas as fatias com estado `revisada: pronta`
- [ ] Metas: < 100 ms ponta a ponta, < 15 ms/salto, < 200 MB WS, medidas e registradas
- [ ] Build passa
- [ ] Testes novos e existentes passam [#49]
- [ ] App conferido em sessão real com navegadores
- [ ] Sem segredo em código [#37]
- [ ] Erros tratados e logados, catálogo §2.9 coberto [#92][#93]
- [ ] Commits atômicos em Conventional Commits [#31][#32]
- [ ] `docs/planos/ENTREGA-app-nativo.md` escrito
- [ ] `CLAUDE.md` atualizado se surgir regra nova
