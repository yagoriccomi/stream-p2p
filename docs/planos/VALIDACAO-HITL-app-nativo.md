# Validação com pessoa: app nativo (fatia 13)

Este roteiro serve para conferir o app nativo em computadores que não temos aqui. Aqui só existe uma placa NVIDIA RTX 4060 Ti. Cada cenário tem uma lista. Para cada item:

- siga os passos na ordem;
- compare com "O que deve acontecer";
- anote o número pedido;
- marque **[x] Passou** ou **[x] Falhou**.

Se algo falhar, copie o texto da janela preta (o log) e mande junto.

---

## 0. Preparar

### 0.1 Pegar o executável

São duas opções. Use a que for mais fácil.

**A) Instalador (fatia 9).**

1. Num PC com Rust, abra o PowerShell na pasta `native\installer` da branch `feature/app-nativo-9-instalador`.
2. Rode `.\build.ps1`.
3. O instalador sai em `native\target\release\stream-p2p-native_<versão>_x64-setup.exe`.
4. Copie esse arquivo para o PC de teste e dê dois cliques. Ele instala em `%LOCALAPPDATA%\Stream P2P` com o nome `stream-p2p.exe`.
5. Se o SmartScreen avisar, clique em "Mais informações" e depois em "Executar assim mesmo".

**B) Executável solto.**

1. Num PC com Rust, rode `cargo build --release` na pasta `native` da branch indicada no cenário.
2. O executável sai em `native\target\release\native.exe`.
3. Copie para o PC de teste, por exemplo para `C:\sp2p\native.exe`.

> **Atenção:** as fatias ainda estão em branches separadas. Cada cenário diz de qual branch gerar o executável. Depois do merge, todas ficam no mesmo executável.

| Branch | Traz |
|---|---|
| `feature/app-nativo-15a-paridade-transmitir` | `--codec`, troca de fonte ao vivo, áudio só da janela, `--priority` |
| `feature/app-nativo-15b-paridade-sala` | voz, saída de som, posição da janela |
| `feature/app-nativo-3b-rtx-filhos` | `--watch` (assistir pelo nativo), latência no `stats` |
| `feature/app-nativo-9-instalador` | instalador, bandeja, `--status`, `--quit` |
| `feature/app-nativo-8b-turn-audio` | comando `diag` (servidor de apoio TURN) |

### 0.2 Abrir a janela de comandos

1. Abra o **PowerShell** na pasta do executável.
2. Rode os comandos deste roteiro ali. Troque `<servidor>` pelo endereço do servidor de testes, por exemplo `https://exemplo.onrender.com`.
3. A janela mostra duas coisas:
   - **o log**: linhas como `codificador: ...`, `espectador ...: conectado`, `aviso: ...`;
   - **as respostas em JSON**, depois que você digita um comando.
4. Para pedir números, digite a linha abaixo na mesma janela e aperte Enter:

```
{"cmd":"stats"}
```

O app responde com uma linha `{"stats":{...}}`. Os campos usados neste roteiro estão em cada item.

### 0.3 Opções que ajudam

Estas são opções reais do código. Confira com `native.exe --help`.

| Opção | Para que serve | Branch |
|---|---|---|
| `--server <url>` | servidor da sessão (obrigatório) | todas |
| `--ui` | abre a janela "Transmitir" com a escolha de tela ou janela | todas |
| `--watch <código>` | assiste a uma sessão pelo app nativo | 3b |
| `--codec h264\|h265\|av1\|vp9\|vp8` | formato de vídeo da transmissão | 15a, 8d |
| `--profile 42e01f\|42001f\|4d001f` | perfil H.264 | todas |
| `--encoder hardware\|software` | `software` força o codificador sem placa de vídeo | todas |
| `--kbps <n>` | bitrate inicial (100 a 100000) | todas |
| `--monitor <n>` / `--window <hwnd>` | qual tela ou janela capturar | todas |
| `--audio system\|tone\|off` | som do PC, tom de teste ou sem som | todas |
| `--priority quality\|balanced\|fps` | o que cede quando a rede aperta | 15a |
| `--voice mic\|tone\|off`, `--voice-aec on\|off` | voz e cancelamento de eco | 15b |

| Variável de ambiente | Para que serve |
|---|---|
| `SP2P_CODEC=h265` | igual a `--codec` (15a, 8d) |
| `SP2P_NO_HW_ENCODER=1` | esconde o codificador da placa e simula um PC sem GPU (15a, 8c, 8d). É o que o e2e chama de `--no-hw` |
| `SP2P_RELAY_ONLY=1` | usa só o servidor de apoio TURN (5, 5b). É o que o e2e chama de `--relay` |
| `SP2P_DEBUG=1` | log mais detalhado |

No PowerShell, defina a variável antes de rodar: `$env:SP2P_NO_HW_ENCODER="1"`. Para apagar: `Remove-Item Env:SP2P_NO_HW_ENCODER`.

> **Observação:** `--no-hw` e `--relay` **não** são opções do `native.exe`. São opções dos testes automáticos (`e2e/native-1a.js`). No app, use as variáveis acima.

Comandos digitados na janela (stdin):

| Comando | Resposta |
|---|---|
| `{"cmd":"stats"}` | números da transmissão ou do espectador |
| `{"cmd":"bitrate","kbps":4000}` | troca o bitrate ao vivo |
| `{"cmd":"source","monitor":1}` | troca a tela ao vivo (15a) |
| `{"cmd":"diag"}` | diagnóstico do servidor de apoio TURN, sem senhas (só na 8b) |

---

## Cenário 1. PC com placa AMD

Executável: branch **15a**. Anote o modelo da placa: ______________________

Comando base, trocando o formato em cada item:

```
.\native.exe --server <servidor> --ui --codec h264
```

Clique em **Transmitir**. Abra o convite num Chrome de outro PC ou de outra aba e assista por 1 minuto.

| # | Passos | O que deve acontecer | Onde ler o número | Número | Resultado |
|---|---|---|---|---|---|
| 1.1 | `--codec h264` | Vídeo liso no espectador. O log mostra `codificador: <nome da AMD> h264 (1920x1080@60, ...)` | `stats`: `encoder`, `codec`, `software` deve ser `false`, `encodeMsAvg` | encodeMsAvg = ____ ms | [ ] Passou [ ] Falhou |
| 1.2 | `--codec h265` | Igual ao 1.1 com `h265`. Se a placa não fizer H.265: `aviso: este PC não codifica ...; usando H.264` | `stats`: `codec`, `notice`, `encodeMsAvg` | codec = ____ / ____ ms | [ ] Passou [ ] Falhou |
| 1.3 | `--codec av1` (só RX 7000 ou mais nova) | Igual ao 1.1 com `av1`, ou o aviso de troca para H.264 | `stats`: `codec`, `notice`, `encodeMsAvg` | codec = ____ / ____ ms | [ ] Passou [ ] Falhou |
| 1.4 | Com a transmissão no ar, digite `{"cmd":"bitrate","kbps":3000}`. Espere 5 s. Digite `{"cmd":"bitrate","kbps":12000}`. Depois `{"cmd":"stats"}`. Repita para cada formato que funcionou | A imagem fica mais borrada e depois mais nítida, **sem congelar** | `stats`: `bitrate` (o último valor pedido), `recreates` deve ser `0`, item `live` com `applyMs` | applyMs = ____ ms, recreates = ____ | [ ] Passou [ ] Falhou |
| 1.5 | Troque de tela ao vivo: `{"cmd":"source","monitor":1}` (com 2 monitores) | O espectador passa a ver a outra tela | log: `codificador: reaberto (...)` só se o tamanho mudou. `stats`: `faults` | faults = ____ | [ ] Passou [ ] Falhou |
| 1.6 | Feche tudo. Rode de novo com `$env:SP2P_NO_HW_ENCODER="1"` | Aviso "Sua placa de vídeo não codifica vídeo..." e a transmissão continua | `stats`: `software` deve ser `true` | encodeMsAvg = ____ ms | [ ] Passou [ ] Falhou |

---

## Cenário 2. PC com placa Intel (inclui o erro `0x8000FFFF`)

Executável: branch **15a**. Anote o modelo da placa: ______________________

A placa Intel é a suspeita do erro `0x8000FFFF`. A fatia 8a achou a causa: o codificador pede um quadro depois de um `FLUSH` sem ter quadro pronto. O app deve descartar esse quadro e seguir, sem fechar.

| # | Passos | O que deve acontecer | Onde ler o número | Número | Resultado |
|---|---|---|---|---|---|
| 2.1 | `--codec h264`, transmita 1 min | Vídeo liso. Log: `codificador: <nome da Intel> h264 ...` | `stats`: `encoder`, `software` deve ser `false`, `encodeMsAvg` | ____ ms | [ ] Passou [ ] Falhou |
| 2.2 | `--codec h265` | Igual, ou o aviso de troca para H.264 | `stats`: `codec`, `notice` | ____ | [ ] Passou [ ] Falhou |
| 2.3 | `--codec av1` (Arc ou Core Ultra) | Igual, ou o aviso de troca para H.264 | `stats`: `codec`, `notice` | ____ | [ ] Passou [ ] Falhou |
| 2.4 | Troca de bitrate ao vivo, como no item 1.4 | Sem congelar | `stats`: `bitrate`, `recreates`, `applyMs` em `live` | applyMs = ____ ms | [ ] Passou [ ] Falhou |
| 2.5 | **FLUSH:** com `--ui`, transmita uma **janela**. Mude o tamanho dela arrastando a borda 5 vezes. Depois troque entre telas de tamanhos diferentes com `{"cmd":"source","monitor":0}` e `{"cmd":"source","monitor":1}` | O app **não fecha**. O espectador pode piscar, mas volta em até 2 s | log: procure `codificador: erro 0x8000ffff, quadro descartado` e `aviso: O codificador falhou, reiniciando`. `stats`: `faults`, `recreates`, `dropped` | faults = ____, recreates = ____ | [ ] Passou [ ] Falhou |
| 2.6 | Repita o 2.5 com `--codec h265` | Igual | Igual | ____ | [ ] Passou [ ] Falhou |

---

## Cenário 3. Dois PCs em rede real (menos de 100 ms)

Executáveis: branch **3b** nos dois PCs. Os PCs ficam em **redes diferentes**, por exemplo casa e 4G do celular.

1. **PC A (transmite):** `.\native.exe --server <servidor> --ui`. Clique em Transmitir e copie o código do convite (formato `ABCD-EF`).
2. **PC B (assiste):** `.\native.exe --server <servidor> --watch ABCD-EF`.
3. Deixe 1 minuto rodando.
4. No PC B, digite `{"cmd":"stats"}`.

| # | Passos | O que deve acontecer | Onde ler o número | Número | Resultado |
|---|---|---|---|---|---|
| 3.1 | Passos 1 a 4 | Vídeo em 1080p e liso no PC B. Log: `vídeo: conectado`, `assistindo: pai ..., buffer N ms` | `stats` do PC B: `latencyMs.median` **< 100**, `latencyMs.p95`, `fps` perto de 60, `freezes` | mediana = ____ ms, p95 = ____ ms, fps = ____ | [ ] Passou [ ] Falhou |
| 3.2 | Mexa uma janela rápido no PC A por 30 s | Movimento sem travar | `stats` do PC B: `freezes`, `maxGapMs`, `plis` | freezes = ____ | [ ] Passou [ ] Falhou |
| 3.3 | Som: toque um vídeo com som no PC A | O PC B ouve, sincronizado com a imagem | `stats` do PC B: `audio.avSkewMs` (entre −80 e +80) | ____ ms | [ ] Passou [ ] Falhou |
| 3.4 | Abra o mesmo convite num Chrome de um terceiro PC ou celular | Os dois espectadores veem | `stats` do PC A (o que transmite): `peers`, `connected` | ____ | [ ] Passou [ ] Falhou |
| 3.5 | Opcional, servidor de apoio (TURN). Use o executável da branch **8b** no PC A. Digite `{"cmd":"diag"}` | Lista com `servidor de apoio (TURN): N credencial(is)` e `alocação ...: relay <endereço>` | resposta `{"diag":"..."}` | ____ | [ ] Passou [ ] Falhou |

---

## Cenário 4. Teste de eco com alto-falante

Executável: branch **15b** nos dois PCs. Use **caixas de som**, não fone. Cada PC tem um microfone de verdade.

1. **PC A:** `.\native.exe --server <servidor> --ui`. Crie a sala.
2. **PC B:** entre na sala pelo convite (app ou Chrome).
3. A pessoa no PC B fala uma frase de 5 s, com o volume da caixa do PC A alto.
4. **Grave a chamada no PC B** com o celular, para a avaliação.

| # | Passos | O que deve acontecer | Onde ler o número | Número | Resultado |
|---|---|---|---|---|---|
| 4.1 | Passos 1 a 4 | Quem fala no PC B **não ouve a própria voz de volta**. Ouvir um resto curto e baixo é aceitável | log do PC A: `voz: microfone ligado (AEC/NS do Windows: sim, referência na saída escolhida)`. `stats` do PC A: `voice.aec` deve ser `true` | nota de eco 0 a 5 (0 = nenhum) = ____ | [ ] Passou [ ] Falhou |
| 4.2 | Controle: feche o PC A e abra com `--voice-aec off`. Repita | Agora o eco aparece. Isso prova que o 4.1 mediu algo | log: `voz: microfone ligado (AEC/NS do Windows: desligado (Raw))` | nota de eco = ____ | [ ] Passou [ ] Falhou |
| 4.3 | Com o AEC ligado, os dois falam ao mesmo tempo por 10 s | As duas vozes passam, sem cortes longos | `stats`: `voice.sentPackets` sobe. Em `voice.peers`, `packets` sobe | ____ | [ ] Passou [ ] Falhou |

---

## Cenário 5. Bandeja (ícone perto do relógio)

Executável: **instalador da branch 9** (opção A).

| # | Passos | O que deve acontecer | Onde ler | Resultado |
|---|---|---|---|---|
| 5.1 | Abra o Stream P2P pelo menu Iniciar | Aparece um ícone perto do relógio. Se estiver escondido, clique na seta `^` | — | [ ] Passou [ ] Falhou |
| 5.2 | Clique com o botão direito no ícone | O menu mostra, nesta ordem: "Abrir o Stream P2P", "Parar transmissão", "Silenciar mic", "Copiar convite", "Sair" | — | [ ] Passou [ ] Falhou |
| 5.3 | Comece a transmitir | O ícone muda de cor (transmitindo) | PowerShell: `& "$env:LOCALAPPDATA\Stream P2P\stream-p2p.exe" --status` | [ ] Passou [ ] Falhou |
| 5.4 | Use "Copiar convite" e cole no Bloco de Notas | O link do convite aparece | — | [ ] Passou [ ] Falhou |
| 5.5 | Use "Parar transmissão" | A transmissão para e o ícone volta à cor normal | `--status` | [ ] Passou [ ] Falhou |
| 5.6 | Feche a janela no X | O app continua no ícone. "Abrir o Stream P2P" traz a janela de volta | — | [ ] Passou [ ] Falhou |
| 5.7 | Use "Sair" | O ícone some e o processo fecha (confira no Gerenciador de Tarefas) | — | [ ] Passou [ ] Falhou |
| 5.8 | "Silenciar mic" (só depois do merge da 9 com a 15b) | O microfone da sala desliga | `stats`: `voice.mic` deve ser `false` | [ ] Passou [ ] Falhou |

---

## Cenário 6. Narrador (leitor de tela)

Executáveis: branch **15a** (janela Transmitir) e **15b** (sala). Ligue o Narrador com **Ctrl + Win + Enter**.

| # | Passos | O que deve acontecer | Resultado |
|---|---|---|---|
| 6.1 | Abra `--ui`. Ande com **Tab** por toda a janela | O Narrador fala o nome de cada botão e campo em português, por exemplo "Transmitir, botão" | [ ] Passou [ ] Falhou |
| 6.2 | Na lista de telas e janelas, use as setas | O Narrador lê o nome de cada item | [ ] Passou [ ] Falhou |
| 6.3 | Escolha da prioridade (qualidade, balanceado, fps) | O Narrador lê a opção escolhida | [ ] Passou [ ] Falhou |
| 6.4 | Na sala (15b): chat, campo de nome, volume por pessoa, botões de moderação | Todos são lidos com nome e função | [ ] Passou [ ] Falhou |
| 6.5 | Provoque um aviso, por exemplo `$env:SP2P_NO_HW_ENCODER="1"` | O Narrador lê o texto do aviso | [ ] Passou [ ] Falhou |

Anote os controles que o Narrador leu errado ou não leu: ______________________

---

## Cenário 7. Som só de uma janela

Executável: branch **15a**.

1. Abra dois programas com som. Exemplo: YouTube no Chrome e Spotify.
2. Rode `.\native.exe --server <servidor> --ui`.
3. Escolha **a janela do Chrome**, não a tela inteira. Transmita.
4. Assista de outro PC ou de outra aba.

| # | Passos | O que deve acontecer | Onde ler o número | Número | Resultado |
|---|---|---|---|---|---|
| 7.1 | Passos 1 a 4 | O espectador ouve **só o YouTube**. O Spotify não aparece | `stats`: `audioSamples` sobe entre duas leituras | ____ | [ ] Passou [ ] Falhou |
| 7.2 | Pause o YouTube | O espectador fica em silêncio, mesmo com o Spotify tocando | — | — | [ ] Passou [ ] Falhou |
| 7.3 | Feche a janela do Chrome durante a transmissão | O app não fecha. Aparece um aviso ou a imagem para | log: `captura: ...` ou `aviso: ...` | — | [ ] Passou [ ] Falhou |
| 7.4 | Tela inteira, tirando um app: `--exclude Spotify` | O espectador ouve tudo menos o Spotify | — | — | [ ] Passou [ ] Falhou |

---

## Cenário 8. Escolher a saída de som (o cancelamento de eco acompanha)

Executável: branch **15b**. É preciso ter **duas saídas de som**, por exemplo caixa de som e fone USB.

| # | Passos | O que deve acontecer | Onde ler o número | Resultado |
|---|---|---|---|---|
| 8.1 | Na sala, no mixer, escolha a saída **fone** | As vozes passam a tocar no fone | `stats`: `voice.out` mostra o id do fone | [ ] Passou [ ] Falhou |
| 8.2 | Volte para a **caixa de som** e repita o teste de eco do item 4.1 | Sem eco: o cancelamento seguiu a nova saída | log: **não** deve aparecer `voz: AEC não seguiu a nova saída (...)` | [ ] Passou [ ] Falhou |
| 8.3 | Escolha "padrão do sistema" | Toca no padrão do Windows | `stats`: `voice.out` vazio (`""`) | [ ] Passou [ ] Falhou |
| 8.4 | Desconecte o fone enquanto ele está escolhido | O app não fecha | log: `voz: sem saída de som (...)` é aceitável | [ ] Passou [ ] Falhou |

Nota de eco no 8.2 (0 a 5): ____

---

## Cenário 9. A janela volta no mesmo lugar

Executável: branch **15b**.

| # | Passos | O que deve acontecer | Onde conferir | Resultado |
|---|---|---|---|---|
| 9.1 | Abra a sala. Mova a janela para um canto e mude o tamanho. Feche | — | O arquivo `%APPDATA%\app.streamp2p.desktop\native-window.txt` tem 5 números: x, y, largura, altura, maximizada | [ ] Passou [ ] Falhou |
| 9.2 | Abra de novo | A janela volta no mesmo lugar e com o mesmo tamanho | — | [ ] Passou [ ] Falhou |
| 9.3 | Maximize, feche e abra | A janela abre maximizada | último número do arquivo = `1` | [ ] Passou [ ] Falhou |
| 9.4 | Com 2 monitores: deixe a janela no segundo, feche, **desconecte** esse monitor e abra | A janela aparece numa tela visível, não fora da tela | — | [ ] Passou [ ] Falhou |

---

## Cenário 10. Firefox como espectador real

Executável: branch **15a**, ou **8d** para a troca de formato. Instale o Firefox no PC que assiste.

| # | Passos | O que deve acontecer | Onde ler o número | Número | Resultado |
|---|---|---|---|---|---|
| 10.1 | Transmita com `--ui`. Abra o convite no **Firefox** | Vídeo e som tocam. O Firefox pode receber qualidade menor, e isso é esperado | `stats` do transmissor: `connected`. Log: `espectador ...: conectado` | ____ | [ ] Passou [ ] Falhou |
| 10.2 | Abra `about:webrtc` no Firefox, em outra aba | Mostra resolução e quadros por segundo recebidos | `about:webrtc`, parte "Estatísticas de RTP de entrada" | ____ x ____ @ ____ fps | [ ] Passou [ ] Falhou |
| 10.3 | Transmita com `--codec h265` e assista no Firefox | O Firefox recusa H.265 e cai para H.264 **sem cair** | log: `espectador ...: formato recusado (...), usando H.264 42e01f` | — | [ ] Passou [ ] Falhou |
| 10.4 | Transmita com `--profile 4d001f` | O vídeo toca no Firefox | log: `formato recusado` só se o Firefox recusar | — | [ ] Passou [ ] Falhou |
| 10.5 | Gerenciador de Tarefas, aba Processos, Firefox | Anote CPU e memória | Gerenciador de Tarefas | CPU ____ %, RAM ____ MB | [ ] Passou [ ] Falhou |

---

## Resumo para devolver

| Cenário | Passou | Falhou | Observação |
|---|---|---|---|
| 1. AMD | | | |
| 2. Intel e `0x8000FFFF` | | | |
| 3. Dois PCs < 100 ms | | | |
| 4. Eco com alto-falante | | | |
| 5. Bandeja | | | |
| 6. Narrador | | | |
| 7. Som só da janela | | | |
| 8. Saída de som e AEC | | | |
| 9. Posição da janela | | | |
| 10. Firefox | | | |

Mande este arquivo preenchido, os logs dos itens que falharam e a gravação do teste de eco.
