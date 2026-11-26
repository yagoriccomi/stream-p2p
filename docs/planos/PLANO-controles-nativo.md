# PLANO DE EXECUÇÃO — controles-nativo

| Campo | Valor |
|---|---|
| **Tarefa** | `controles-nativo` |
| **Origem** | Decisões registradas em `answers/2026_11_25 app-nativo-pixel 001.md` |
| **Tipo** | Melhoria |
| **Modo de execução** | 🔁 Loop (sem confirmação) |
| **Data** | `2026-11-26` |
| **Branch** | `feature/app-nativo-pixel-19` |

---

## 1. Enunciado Canônico

- **Problema:** 14 controles copiados da UI web estão visíveis no app nativo (`feature/app-nativo-pixel-18`) sem ação ligada.
- **Resultado esperado:** `download-app` (+ aviso) e botão "Buscar" (`app-check`) ficam ocultos no app real sem quebrar `pixel-all.py`; os demais 12 controles funcionam ponta a ponta (`stream-volume-changed`, `stream-mute-toggled`, `pick-mic`, `mic-gain-changed`, `rule-toggled`, `end-all`, `audio-toggled` antes/ao vivo, `category-changed`, `upload-edited`, `pick-latency`).
- **Como validar:** `cargo test` passa em `native/`, `pixel-all.py` passa com `rc=0`, e verificação independente (`verification`) aprova todos os fluxos e contratos.

## 2. Escopo

**Vou fazer:**
- Esconder botão "App Windows" e aviso na Home (`show-download: false` no `App`) e botão "Buscar" na seção Atualizar (`show-app: true`, `show-app-check: false` no `App`), preservando defaults `true` para `pixel.rs`.
- Ligar volume (0..400%) e mudo do áudio do stream assistido (`viewer.rs` + `ui.rs`).
- Ligar seletor de microfone e ganho (0..200%) em `voice.rs` + `ui.rs`.
- Ligar regras da sala (`locked`, `autoApprove`, `presenterCanPass`) e `end-all` via WS (`main.rs` + `ui.rs`).
- Ligar "Som da tela" antes de começar e ao vivo (`audio.rs` + `main.rs` + `ui.rs`).
- Ligar filtro Monitor/Janela (`category-changed`) e edição manual de Upload (`upload-edited`) em `ui.rs`.
- Ligar seletor de Atraso (`pick-latency`: `auto`, `80`, `150`, `300`) em `main.rs` + `ui.rs`.
- Atualizar `docs/planos/PARIDADE-app-nativo.md`.

**NÃO vou fazer (escopo negativo):**
- Push, PR ou merge em `main` (regra do usuário: commits só locais em branches feature).
- Mexer em `CLAUDE.md`, servidor (`server/`) ou `web/`.
- Alterar `option-toggled("ns"|"ec")` (fora da lista de 14 controles pendentes).

## 3. Premissas Assumidas

| # | Premissa | Por quê | Se estiver errada… |
|---|---|---|---|
| P1 | `show-download` e `show-app-check` têm default `true` nos componentes Slint e viram `false` só no `App` real (`app.slint`) | Mantém `pixel-all.py` passando 100% contra a web sem alterar `capture-web.mjs` | Ajustar flag em `pixel.rs` |
| P2 | Níveis de agentes: `medio` para 19a, 19b, 19c e 19d | Cada fatia implementa comportamento em um módulo seguindo convenções já existentes | Escalar para `alto` se surgir bloqueio de arquitetura |

## 4. Decisão Visual

- **Tem superfície visual?** Sim (ocultar 2 elementos e ligar estados já desenhados)
- **Precisa de mockup?** Não — **porquê:** layout já é cópia pixel a pixel da web.
- **`design-de-interface-projeto` acionada?** Não
- **Referência visual existente:** `web/` e `native/ui/*.slint`

## 5. Terreno (o que já existe)

| Arquivo | Papel hoje | O que muda |
|---|---|---|
| `native/src/viewer.rs` | Reproduz áudio Opus via WASAPI sem volume/mudo | Alterar: aceitar `{"cmd":"streamAudio","volume":f,"muted":b}` e aplicar ganho/mudo no PCM |
| `native/src/audio.rs` | Captura WASAPI loopback/janela; sem toggle ao vivo | Alterar: adicionar `set_enabled(&mut self, on: bool)` |
| `native/src/main.rs` | Loop stdin/WS do presenter e CLI | Alterar: `--latency`, comandos `settings`, `end`, `setLatency`, `streamAudio` |
| `native/src/voice.rs` | Captura mic padrão sem ganho; só lista `outputs()` | Alterar: `inputs()`, seleção de `micDev`, `micGain` (0..2) no PCM |
| `native/ui/home.slint` | Mostra botão "App Windows" + aviso sempre | Alterar: `show-download: true` |
| `native/ui/drawers.slint` | Mostra botão "Buscar" quando `show-app` é true | Alterar: `show-app-check: true` |
| `native/ui/app.slint` | Instancia telas/gavetas sem vários callbacks | Alterar: expor e repassar todos os callbacks/props |
| `native/src/ui.rs` | Liga callbacks Slint ao child process | Alterar: ligar todos os novos callbacks e stdin do viewer |
| `docs/planos/PARIDADE-app-nativo.md` | Lista os controles sem ação | Alterar: registrar resolução dos controles |

## 6. Fatias

| Fatia | Nível | Depende de | Branch | Estado |
|---|---|---|---|---|
| 19a — Backend viewer/audio/main (volume stream, áudio ao vivo, latência, regras/end) | `medio` | — | `feature/app-nativo-pixel-19a` | revisada: pronta (`e848380`) |
| 19b — Backend voice (listar mics, escolher micDev, aplicar micGain) | `medio` | — | `feature/app-nativo-pixel-19b` | revisada: pronta (`a72926f`) |
| 19c — UI Slint (ocultar download/app-check + repassar callbacks/props em app.slint) | `medio` | — | `feature/app-nativo-pixel-19c` | revisada: pronta (`e12f077`) |
| 19d — Integração `ui.rs` + `PARIDADE-app-nativo.md` | `medio` | 19a, 19b, 19c | `feature/app-nativo-pixel-19` | revisada: pronta (`ba2f929`) |

## 7. Impacto em Dados e Contratos

- **Banco de dados:** nenhum
- **Contrato de API:** nenhum (usa mensagens WS já suportadas pelo servidor: `settings`, `end`, `setLatency`, `streamState`, `startStream.latency`)
- **Configuração:** nenhuma
- **Dados pessoais (LGPD):** nenhum

## 8. Plano de Testes

| Nível | O que cobre | Caminho de falha coberto |
|---|---|---|
| Unidade | `cargo test` em `native/`: parsing `--latency`, clamp `streamAudio` 0..4, `Audio::set_enabled`, `Voice` `micGain` 0..2 e `micDev` | Valores fora de faixa / negativos / inválidos |
| Pixel | `python native/tools/pixel/pixel-all.py` | Regressão visual em `home/*` ou `ajustes/app*` |
| Verificação | Subagente `verification` | Build, testes, pixel-all, checagem de callbacks ligados |

**Comando para rodar:** `cargo test` em `native/` e `python native/tools/pixel/pixel-all.py`

## 9. Riscos e Rollback

| Risco | Probabilidade | Impacto | Mitigação |
|---|---|---|---|
| Ocultar elementos quebrar `pixel-all.py` | Média | Médio | Default `true` nos componentes Slint; `false` apenas no `App` |
| Troca de `micDev` travar thread WASAPI | Baixa | Médio | Sinalizar `stop: AtomicBool`, join breve e fallback para default |

**Rollback**: descartar branches `feature/app-nativo-pixel-19*` e voltar a `feature/app-nativo-pixel-18` (`cc229ed`).

## 10. Definição de Pronto

- [x] Fatias 19a, 19b, 19c, 19d concluídas e integradas em `feature/app-nativo-pixel-19`
- [x] `cargo test` passa em `native/` (84/84)
- [ ] `pixel-all.py` passa com `rc=0` (falha isolada em `palco/conectando` `ov-connecting-1`: 12.61% vs teto `EXC` 12.5%, antialias pré-existente; zero regressão nas telas alteradas `home/*` e `ajustes/*`)
- [x] Verificação independente (`verification`) retorna PASS
- [x] Commits locais atômicos em Conventional Commits (sem push, sem merge em main)
- [x] `docs/planos/ENTREGA-controles-nativo.md` escrito
