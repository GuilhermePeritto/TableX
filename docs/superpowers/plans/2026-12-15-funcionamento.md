# TableX — fazer funcionar (Projeto 1) — Plano de implementação

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Uma reunião inteira no Mac operada do Windows (imagem, teclado, mouse, som no fone, microfone "TableX") e o
caminho inverso com imagem, teclado, mouse e som — com um autoteste que diz o que falha em cada computador.

**Architecture:** O autoteste (`app/src/selftest.rs`) vem primeiro e cada correção acrescenta a ele a sua verificação,
porque o Windows só é testado pelo usuário. As correções ficam nos crates já existentes (`render` para monitores,
`codec` para o codificador do Windows, `audio` para som, mudo e microfone). O microfone no Mac é um driver
AudioServerPlugIn em C, no estilo "loopback": o app toca o som do microfone na **saída** do dispositivo "TableX" e
os apps leem a **entrada** dele. Assim o app e o driver não precisam de canal próprio.

**Tech Stack:** Rust 2024 (workspace atual), eframe/egui 0.38, quinn, cpal 0.16, windows-rs, objc2; C (clang) para o
driver HAL; `osascript … with administrator privileges` para instalar.

**Spec:** `docs/superpowers/specs/2026-12-14-funcionamento-design.md` — leia antes de qualquer tarefa.

## Global Constraints

- Latência de vídeo p95 < 16 ms; nada novo pode passar disso nem travar o vídeo (anti-objetivo).
- Microfone: < 80 ms fim a fim, sem eco ou cortes constantes.
- Som, microfone ou codificador que falham **degradam sozinhos com aviso** (`Control::Notice` / toast); nunca
  derrubam vídeo, teclado ou mouse.
- Driver nunca é instalado sem o usuário aceitar; a senha é pedida uma vez por instalação.
- Textos para o usuário em português, no estilo atual. Mudanças visuais: só o mínimo (o redesenho é o projeto 2).
- Sem compatibilidade com versões antigas: versões diferentes → aviso "atualize o outro computador".
- Uma direção por vez entre dois computadores.
- Windows: instalação por usuário, sem admin. macOS: app assinado ad hoc (`app.tablex.TableX`).
- Driver HAL escrito do zero a partir da interface `AudioServerPlugIn.h` e do exemplo NullAudio da Apple; **não**
  copiar código do BlackHole (GPL).
- `tablex.log` na raiz do repositório é do usuário: nunca adicionar ao git.
- Verificação por tarefa: `~/.cargo/bin/cargo fmt --all`, `~/.cargo/bin/cargo clippy --all-targets -- -D warnings`,
  `~/.cargo/bin/cargo test --all`. Código Windows também precisa passar em:
  `~/.cargo/bin/cargo clippy --target x86_64-pc-windows-msvc -p tablex-proto -p tablex-session -p tablex-capture -p tablex-codec -p tablex-render -p tablex-input -p tablex-audio -p tablex-clipboard -p xtask -- -D warnings`.
  Esse comando não compila `net` nem o app (por causa do `ring`); o código Windows do app precisa ficar mínimo e
  vai ser verificado pelo CI.

## Review Focus

1. **Monitor ligado que não responde a DDC/CI** (a maioria dos monitores baratos): ele tem que continuar virando tela
   do Mac. "Não respondeu" significa *desconhecido*, nunca *desligado*. Só uma resposta explícita de desligado
   (VCP 0xD6 ≠ 1) exclui o monitor. Teste na Tarefa 5.
2. **Codificador que falha no meio da sessão, e não ao abrir:** a sessão continua. O próximo candidato abre, o
   primeiro quadro dele é keyframe, e o espectador volta sozinho. Teste na Tarefa 6.
3. **App fecha de forma inesperada com o Mac mudo:** na próxima abertura o volume e o mudo voltam ao que eram. Se o
   arquivo de restauração aponta para um dispositivo que sumiu, nada quebra. Teste na Tarefa 8.
4. **Driver "TableX" instalado, mas sem sessão:** a entrada entrega silêncio, sem ruído nem eco do que foi tocado na
   sessão anterior. Teste na Tarefa 9.
5. **Mac controlado por um Windows que não tem microfone (ou que o deixou mudo):** nada de aviso repetido, e o
   pedido de instalar o driver aparece no máximo uma vez por sessão. Teste na Tarefa 10.

---

### Task 1: Log anterior preservado e resumo de sessão

**Files:**
- Modify: `app/src/main.rs` (`init_logging`)
- Create: `app/src/summary.rs` (contadores da sessão e linha de resumo)
- Modify: `app/src/peer.rs` (abre e fecha o resumo no início e no fim da sessão), `app/src/main.rs` (`mod summary;`)

**Interfaces:**
- Produces: `pub fn rotate_log(dir: &Path)`: renomeia `tablex.log` → `tablex-anterior.log`, substituindo o anterior.
- Produces: `pub struct SessionSummary` com `pub fn new(role: Role) -> Self` (`Role::{Controlling, Sharing}`). Campos
  `AtomicU64`: `keys_sent`, `keys_received`, `audio_sent`, `audio_received`, `mic_sent`, `mic_received`,
  `frames_lost`. Também `pub fn latency(&self, us: u64)`, que guarda as amostras para p50 e p95, e
  `pub fn finish(&self) -> String`, uma linha:
  `sessão: <papel> <duração>s; latência p50 <x> ms p95 <y> ms; picos <n>; quadros perdidos <n>; teclas env/rec <a>/<b>; som env/rec <c>/<d>; microfone env/rec <e>/<f>`.
- Produces: o peer guarda `Arc<SessionSummary>` por sessão, em `State.summary: Option<Arc<SessionSummary>>`. As
  Tarefas 6, 7, 8, 10 e 11 incrementam estes contadores.

- [ ] **Step 1: Testes que falham** em `app/src/summary.rs`:
  - `rotate_keeps_previous`: dentro de um diretório temporário, cria `tablex.log` com o texto "a" e chama
    `rotate_log`. Depois `tablex-anterior.log` contém "a" e `tablex.log` não existe.
  - `summary_line`: soma 3 a `keys_sent`, registra as latências 5000, 7000 e 30000 µs e chama `finish()`. O texto
    contém `teclas env/rec 3/0` e `p50 7.0 ms`.
- [ ] **Step 2:** `~/.cargo/bin/cargo test -p tablex summary` → FAIL (módulo inexistente).
- [ ] **Step 3: Implementar.**
  - `init_logging` chama `rotate_log` antes de `File::create`.
  - Um pico é uma amostra > 16 000 µs.
  - O peer cria o resumo ao entrar em sessão (aceite enviado ou recebido) e registra `finish()` com
    `tracing::info!` ao sair. A saída inclui queda de conexão.
- [ ] **Step 4:** `~/.cargo/bin/cargo test -p tablex summary` → PASS. Rodar também o fmt e o clippy globais.
- [ ] **Step 5: Commit** `git commit -m "Log anterior preservado e resumo por sessão" -- app/src/main.rs app/src/summary.rs app/src/peer.rs`

### Task 2: Verificação de atualizações sem erro no 403

**Files:**
- Modify: `app/src/update.rs` (`latest`, `tick`, `State`)

**Interfaces:**
- Produces: `fn classify(status: u16) -> Outcome`, em que `Outcome::{UpToDate, TryLater, Error}`.
  - 404 → `UpToDate`.
  - 403 e 429 → `TryLater`.
  - Qualquer outro status ≥ 400 → `Error`.
- `TryLater` não mostra erro na UI: o estado volta ao anterior e a próxima tentativa fica para daqui a 1 h, depois 2 h
  e depois 6 h (a constante `RECHECK` atual).
- Com `TryLater`, o botão manual "Verificar agora" mostra "O GitHub limitou as consultas; tente mais tarde".

- [ ] **Step 1: Teste que falha.** `classifies_rate_limit`: `classify(403) == TryLater`, `classify(429) == TryLater`,
  `classify(404) == UpToDate`, `classify(500) == Error`.
- [ ] **Step 2:** `~/.cargo/bin/cargo test -p tablex update` → FAIL.
- [ ] **Step 3: Implementar** `classify` e usá-la em `latest()` e `tick()`, com o espaçamento descrito acima.
- [ ] **Step 4:** testes → PASS; fmt e clippy.
- [ ] **Step 5: Commit** `git commit -m "Atualizações: 403/429 viram 'tente mais tarde'" -- app/src/update.rs`

### Task 3: Mesma versão obrigatória e uma direção por vez

**Files:**
- Modify: `crates/proto/src/lib.rs` (`PROTOCOL_VERSION` 4 → 5; `PeerInfo.app_version: String` como **último** campo)
- Modify: `crates/session/src/lib.rs` (`on_message` para `Hello`; tratamento de `Hello` que não decodifica)
- Modify: `app/src/peer.rs` (preenche `app_version` com `env!("CARGO_PKG_VERSION")`; recusa o pedido de controle
  quando já controla esse mesmo par)

**Interfaces:**
- Produces: `pub fn version_mismatch_text(remote: Option<&str>) -> String`, em `crates/session/src/lib.rs`.
  - Com versão conhecida: `"O outro computador está com o TableX {remote}; este está com o {local}. Atualize os dois para a mesma versão."`
  - Sem versão conhecida, porque o Hello não decodificou: `"O outro computador usa uma versão diferente do TableX. Atualize os dois para a mesma versão."`
- Produces: `RejectReason::Other("Este computador está controlando o seu agora. Encerre essa sessão para inverter.")`,
  enviado quando chega um `RequestControl` de um par que este computador está vendo.

- [ ] **Step 1: Testes que falham** em `crates/session/src/lib.rs`:
  - Os testes `rejects_incompatible_version` existentes passam a verificar que a ação `ShowError` contém
    "Atualize os dois".
  - Novo `undecodable_hello_asks_to_update`: bytes de um Hello truncado ou de outro formato → `ShowError` com o
    texto "versão diferente". Isso exige descobrir onde o session decodifica o `Control` e tratar a falha de
    decodificação **antes** do `Hello` como diferença de versão.
- [ ] **Step 2:** `~/.cargo/bin/cargo test -p tablex-session` → FAIL.
- [ ] **Step 3: Implementar.**
  - A recusa de direção dupla fica em `peer.rs`, no tratamento de `Control::RequestControl` quando
    `st.viewing` existe para o mesmo link.
  - O teste dessa recusa vai em `peer.rs` se houver ponto de teste. Se não houver, verificar pelo smoke de duas
    instâncias na Tarefa 12.
- [ ] **Step 4:** testes → PASS; fmt, clippy e a verificação Windows.
- [ ] **Step 5: Commit** `git commit -m "Mesma versão obrigatória e uma direção por vez" -- crates/proto crates/session app/src/peer.rs`

### Task 4: Autoteste — estrutura, relatório e botão

**Files:**
- Create: `app/src/selftest.rs`
- Modify: `app/src/main.rs` (subcomando `tablex selftest`, igual ao padrão de `bench`)
- Modify: `app/src/ui/main_view.rs` (seção "Diagnóstico" em Configurações, perto de "Atualizações", l.~632)
- Modify: `app/src/ui/mod.rs` (estado do autoteste em andamento)

**Interfaces:**
- Produces:
  ```rust
  pub enum Status { Ok, Aviso, Falhou, Pulado }
  pub struct Check { pub name: &'static str, pub status: Status, pub detail: String }
  pub struct Report { pub header: String, pub checks: Vec<Check> }
  impl Report { pub fn to_text(&self) -> String; pub fn save(&self) -> std::io::Result<PathBuf>; }
  pub trait Probe: Send { fn name(&self) -> &'static str; fn run(&mut self, ui: &dyn Prompt) -> Check; }
  pub trait Prompt: Sync { fn say(&self, text: &str); } // "Pressione algumas teclas…" (UI e terminal)
  pub fn probes() -> Vec<Box<dyn Probe>>;            // as Tarefas 5–10 acrescentam aqui
  pub fn run(prompt: &dyn Prompt, progress: impl Fn(usize, usize)) -> Report;
  ```
- O cabeçalho do relatório traz: versão do app, SO e versão, nome do computador, CPU, GPU e data/hora. A GPU no
  Windows vem de `tablex_capture::d3d()` (adapter `GetDesc1().Description`); no Mac, de "Apple" + o modelo de
  `sysctl hw.model`.
- Destino do relatório: `settings::data_dir()/autoteste-AAAAMMDD-HHMMSS.txt`.
- Na UI:
  - o botão "Testar este computador" abre uma janela de progresso com a mensagem atual do `Prompt`;
  - ao final mostra as linhas e os botões "Copiar" (área de transferência) e "Abrir pasta".
  - O autoteste roda numa thread; a UI fica responsiva. Fica bloqueado durante uma sessão, com o aviso "Encerre a
    sessão para testar".
- Primeiro probe desta tarefa: `Monitores`, que lista `tablex_render::monitors()` (nome, resolução, escala, Hz,
  principal). A Tarefa 5 completa esse probe.

- [ ] **Step 1: Testes que falham.**
  - `report_text_lists_every_check`: um `Report` com 2 checks (Ok e Falhou) → o texto contém as linhas
    `[OK] Monitores — …` e `[FALHOU] …`, e termina com um resumo `1 ok, 0 avisos, 1 falhou`.
  - `run_uses_all_probes`: `run` com 2 probes falsos (definidos no teste) produz 2 checks na ordem.
    Para isso, `run_with(probes, …)` fica exposto para teste e `run` chama `run_with(probes(), …)`.
- [ ] **Step 2:** `~/.cargo/bin/cargo test -p tablex selftest` → FAIL.
- [ ] **Step 3: Implementar.**
  - Relatório, `run`, CLI e botão. No CLI, o `Prompt` imprime no terminal e cada etapa interativa espera 5 s.
  - Acrescentar um snapshot da janela de resultado em `app/src/ui/snapshots.rs` e conferir o PNG.
- [ ] **Step 4:** testes → PASS; `~/.cargo/bin/cargo run -p tablex -- selftest` imprime o relatório com o check de
  monitores e salva o arquivo.
- [ ] **Step 5: Commit** `git commit -m "Autoteste: relatório, comando e botão 'Testar este computador'" -- app/src`

### Task 5: Telas — só monitores ativos, sempre estender o Mac, "usar só este monitor"

**Files:**
- Modify: `crates/render/src/lib.rs`, que ganha `Monitor.id: String` e `Monitor.power: Power`:
  - `id` é estável: `DeviceName` no Windows (`\\.\DISPLAY1`) e `CGDisplaySerialNumber`/ID no Mac;
  - `power` é `Power::{On, Off, Unknown}`.
- Modify: `crates/render/src/win.rs` (DDC/CI via `dxva2`; feature `Win32_Devices_Display` no Cargo.toml do render)
- Modify: `crates/render/src/macos.rs` (`power = On` sempre)
- Modify: `app/src/settings.rs`: novo `monitor_choice: HashMap<String, Vec<String>>`, com chave = impressão do
  conjunto de monitores e valor = ids escolhidos.
- Modify: `app/src/ui/mod.rs`:
  - `extend_request`: sem o gate `extend_screens` quando o remoto é Mac;
  - filtra os monitores e loga cada um.
- Modify: `app/src/ui/overlay.rs` (item "Usar só este monitor" / "Usar todos os monitores", só com 2+ monitores)
- Modify: `app/src/selftest.rs` (o probe Monitores mostra `power`)

**Interfaces:**
- Produces: `pub fn fingerprint(monitors: &[Monitor]) -> String`, a lista ordenada de `id:LARGxALT` unida por `|`.
- Produces: `pub fn screens_for(monitors: &[Monitor], choice: Option<&[String]>) -> Vec<Monitor>`, em
  `app/src/ui/mod.rs` ou num módulo pequeno `app/src/screens.rs`. Regras:
  1. Com `choice` dado e algum id presente: só os escolhidos.
  2. Sem `choice`: remove os `Power::Off`.
  3. Nunca devolve vazio: na falta de outro, fica o principal.
- Leitura de energia no Windows:
  - `GetNumberOfPhysicalMonitorsFromHMONITOR` + `GetPhysicalMonitorsFromHMONITOR` +
    `GetVCPFeatureAndVCPFeatureReply(h, 0xD6, …)`;
  - valor 1 → `On`, valores 2–5 → `Off`, chamada falhou → `Unknown`;
  - liberar com `DestroyPhysicalMonitors`.
  - Fica em `pub fn monitor_power(id: &str) -> Power`, **fora** de `monitors()`: o DDC leva dezenas de ms e
    `monitors()` é chamado a cada quadro da UI. `extend_request` chama `monitor_power` uma vez por pedido.
- Na barra da sessão:
  - "Usar só este monitor" grava `monitor_choice[fingerprint] = [id do monitor onde a barra está]`;
  - "Usar todos os monitores" apaga a entrada;
  - as duas opções reconectam a sessão (`end_control` + novo `Control` para o mesmo endereço) e mostram o toast
    "Reconectando com N tela(s)…".
- Log ao pedir telas: `monitor <id> <w>x<h> escala <s> energia <p> → usar|ignorar`.

- [ ] **Step 1: Testes que falham** (`screens_for`):
  - `off_monitor_is_skipped`: [principal On, segundo Off] → 1.
  - `unknown_power_still_counts`: [On, Unknown] → 2 (Review Focus 1).
  - `remembered_choice_wins`: [On, On] + choice [id do segundo] → só o segundo.
  - `stale_choice_ignored`: choice com id inexistente → regra 2.
  - `never_empty`: [Off, Off] → o principal.
  - `fingerprint_is_order_independent`.
- [ ] **Step 2:** testes → FAIL.
- [ ] **Step 3: Implementar** o descrito acima. No Windows, conferir com a verificação cruzada.
- [ ] **Step 4:** testes → PASS; fmt, clippy, verificação Windows; snapshot da barra com o novo item.
- [ ] **Step 5: Commit** `git commit -m "Telas: só monitores ativos, sempre estender o Mac, 'usar só este monitor'" -- crates/render app/src`

### Task 6: Vídeo do Windows — primeiro quadro, troca de codificador em sessão e probe

**Files:**
- Modify: `crates/codec/src/lib.rs`:
  - `pub fn encoder_candidates(params) -> Vec<EncoderCandidate>`;
  - `pub fn open_candidate(&EncoderCandidate, params) -> Result<Box<dyn Encoder>, CodecError>`;
  - `EncoderCandidate { pub name: String, pub hardware: bool }`, que guarda internamente o `IMFActivate` no Windows
    e um marcador no Mac.
- Modify: `crates/codec/src/win.rs`:
  - `Mft.first_input: bool`. A espera do **primeiro** `METransformNeedInput` usa 1 s em vez dos 50 ms atuais.
    Hipótese principal para o `0x80004005 "stopped requesting input"`: a inicialização do NVENC demora mais de
    50 ms antes de pedir a primeira entrada.
  - Erros com contexto: nome do MFT e evento esperado.
- Modify: `app/src/media.rs` (`encode_loop`)
- Modify: `app/src/selftest.rs` (probe `Vídeo`)

**Interfaces:**
- `encode_loop` mantém `candidates` e o índice atual. Quando `encode` dá erro:
  1. loga `encoder <nome> falhou: <erro>; trocando para <próximo>`;
  2. abre o próximo candidato e força keyframe;
  3. envia `Control::Notice` com o texto "Vídeo em modo alternativo (software): pode perder fluidez", se o próximo
     não for de hardware;
  4. só devolve erro quando acabam os candidatos.
- A troca não toca o capturador nem o espectador.
- A ordem dos candidatos é a de hoje: hardware do adaptador do desktop primeiro, depois software.
- Probe `Vídeo`: para cada monitor e cada candidato, gera 60 quadros e registra:
  - abriu ou não;
  - tempo do primeiro quadro;
  - p50 e p95 de codificação;
  - o erro, quando houver.
  - Os quadros vêm do capturador real (`capture_source()`), com fallback de padrão de teste.
- Status do probe:
  - `Ok` se algum hardware passou com p95 ≤ 4 ms;
  - `Aviso` se só o software passou;
  - `Falhou` se nenhum passou.
- O probe também testa **dois codificadores de hardware abertos ao mesmo tempo**, porque o log do usuário mostrou
  as duas telas falhando juntas.

- [ ] **Step 1: Teste que falha** em `app/src/media.rs`, com um `Encoder` falso (definido no teste) que falha na
  2ª chamada. Teste `encoder_failure_switches_to_next`: o `encode_loop` com candidatos [falso-que-falha, falso-ok]
  continua enviando. O quadro seguinte à troca tem `flags::KEYFRAME`, e o `Notice` foi emitido uma vez.
  - Para isso, `encode_loop` recebe a lista de abridores como
    `Vec<Box<dyn FnMut() -> Result<Box<dyn Encoder>, CodecError>>>`, o que permite usar os falsos.
  - O capturador e o `DatagramHandle` são substituídos por um `mpsc` e um coletor. Se o `DatagramHandle` não
    puder ser falsificado, extrair a parte "codificar + fragmentar" para
    `fn encode_step(enc, sharder, frame, key) -> Vec<Bytes>` e testar essa parte.
- [ ] **Step 2:** `~/.cargo/bin/cargo test -p tablex media` → FAIL.
- [ ] **Step 3: Implementar** os candidatos, a espera de 1 s no primeiro quadro, a troca e o probe.
- [ ] **Step 4:** testes → PASS; fmt, clippy, verificação Windows (`tablex-codec`); smoke de duas instâncias no Mac
  continua com p95 < 16 ms.
- [ ] **Step 5: Commit** `git commit -m "Vídeo: espera do primeiro quadro, troca automática de codificador e probe" -- crates/codec app/src`

### Task 7: Teclado — probe e contadores nas duas pontas

**Files:**
- Modify: `app/src/selftest.rs` (probe `Teclado`)
- Modify: `app/src/control.rs` (incrementa `summary.keys_sent`)
- Modify: `app/src/peer.rs` (incrementa `summary.keys_received` onde `Control::Input` de tecla chega)
- Modify: `crates/input/src/lib.rs`: `pub fn hook_alive() -> bool`, com o hook Windows e o tap Mac marcando um
  `AtomicU64` de "última chamada".

**Interfaces:**
- Probe `Teclado`:
  1. Abre `tablex_input::grabber()` com um `GrabSwitch` em `set(true)`, o modo usado na sessão.
  2. `Prompt::say("Pressione algumas teclas (5 s)…")`.
  3. Conta os `LocalInput::Key` recebidos e lê `stats::snapshot()`.
  4. Calcula `wants_keys(foreground_id())` com targets = [`foreground_id()`].
  5. Restaura o estado ao terminar.
- Detalhe do probe: `hook viu N teclas; seriam enviadas M; deixadas locais P; sem mapeamento U; entrada segura: <app|não>`.
- Status:
  - `Falhou` se N = 0. O detalhe diz o que pode ser: no Mac, a Acessibilidade; no Windows, o hook não instalado ou
    o processo sem foco.
  - `Aviso` se M < N.
  - `Ok` se M = N > 0.
- O resumo de sessão (Tarefa 1) mostra as teclas enviadas e recebidas nas duas pontas. É isso que fecha o
  diagnóstico do problema "0 teclas" quando o usuário manda os dois logs.

- [ ] **Step 1: Teste que falha.** `key_probe_verdicts`: a função pura `fn key_verdict(seen: u64, would_send: u64) -> Status`
  dá Falhou para (0,0), Aviso para (5,3) e Ok para (5,5).
- [ ] **Step 2:** testes → FAIL.
- [ ] **Step 3: Implementar** o probe, os contadores e `hook_alive`.
- [ ] **Step 4:** testes → PASS; rodar `~/.cargo/bin/cargo run -p tablex -- selftest` no Mac e pressionar teclas. O
  probe mostra N > 0 (o terminal precisa de Acessibilidade; sem ela, o resultado esperado é Falhou com o motivo
  certo). Rodar também a verificação Windows.
- [ ] **Step 5: Commit** `git commit -m "Teclado: probe do autoteste e contadores de teclas por sessão" -- app/src crates/input`

### Task 8: Som do sistema — causa no Mac, mudo durante a sessão e probe

**Files:**
- Modify: `crates/audio/src/macos.rs`:
  - registrar também uma saída `SCStreamOutputType::Screen` que descarta os quadros (hipótese: só áudio não entrega
    amostras);
  - logar uma vez o formato do `AudioStreamBasicDescription` e o motivo de cada `None` em `interleaved_f32`, com
    limite de 1 log por motivo.
- Modify: `app/src/media.rs` (`start_audio`):
  - o log de 10 s passa a vir de um temporizador independente das amostras: "audio: capture delivered X chunks,
    sent Y packets in 10 s";
  - "0 chunks em 10 s" vira `Notice` "O som do Mac não está chegando ao TableX".
- Create: `crates/audio/src/mute.rs`. Mac: CoreAudio `kAudioDevicePropertyMute` e
  `kAudioDevicePropertyVolumeScalar` no dispositivo de saída padrão. Windows: stub que não faz nada.
- Modify: `app/src/peer.rs`:
  - ao começar a ser controlado (Sharing) **por um Windows**, chama `mute::begin()`; ao terminar, `mute::end()`;
  - na abertura do app, chama `mute::restore_pending()`.
- Modify: `app/src/selftest.rs` (probes `Som do sistema` e `Reprodução`)

**Interfaces:**
- Produces, em `crates/audio/src/mute.rs`:
  ```rust
  pub struct Saved { pub device_uid: String, pub muted: bool, pub volume: f32 }
  pub fn begin(state_file: &Path) -> Result<(), AudioError>;   // salva Saved em JSON e muta
  pub fn end(state_file: &Path) -> Result<(), AudioError>;     // restaura e apaga o arquivo
  pub fn restore_pending(state_file: &Path);                   // abertura: se o arquivo existe, restaura
  ```
  - Arquivo: `data_dir()/som-restaurar.json`.
  - Se o dispositivo salvo não existe mais, apaga o arquivo e loga (Review Focus 3).
  - A lógica de arquivo e decisão fica separada da chamada ao CoreAudio por um trait `OutputControl`, para ser
    testável.
- Probe `Som do sistema`:
  - No Mac: inicia a captura, roda `afplay /System/Library/Sounds/Ping.aiff` três vezes durante 3 s e mede chunks
    e pico.
    - Isso se repete **com o Mac mudo**, via `begin`/`end`, para provar que a captura funciona mudo
      (objetivo 4). Se mudo dá silêncio, o status é `Falhou`, com o detalhe "captura silencia com o Mac mudo"; o
      implementador então troca o mudo por volume 0 e testa de novo.
  - No Windows: toca um tom com `Player` e mede pelo loopback.
  - Status: `Ok` com chunks > 0 e pico > 0,01; `Falhou` caso contrário, com o detalhe do formato e do motivo.
- Probe `Reprodução`: `Player::start()` toca 1 s de tom a 440 Hz e informa o nome do dispositivo. Para isso,
  `Player` ganha `pub fn device_name(&self) -> String`.

- [ ] **Step 1: Testes que falham** em `mute.rs`, com um `OutputControl` falso:
  - `begin_saves_and_mutes`;
  - `end_restores_and_removes_file`;
  - `restore_pending_after_crash`: o arquivo existe e não houve `end` → restaura;
  - `restore_pending_missing_device`: o dispositivo sumiu → o arquivo é apagado sem erro.
- [ ] **Step 2:** `~/.cargo/bin/cargo test -p tablex-audio mute` → FAIL.
- [ ] **Step 3: Implementar** o mudo, a saída de vídeo descartada, os logs de formato, o temporizador e os probes.
- [ ] **Step 4:** testes → PASS. Rodar `~/.cargo/bin/cargo run -p tablex -- selftest` pelo `dist/TableX.app`
  (`open dist/TableX.app --args selftest` ou o botão), porque o terminal não tem Gravação de Tela. O probe Som do
  sistema precisa dar Ok neste Mac, também mudo. Rodar o smoke de duas instâncias com som real e a verificação
  Windows.
- [ ] **Step 5: Commit** `git commit -m "Som: captura do Mac corrigida, mudo durante a sessão com restauração, probes" -- crates/audio app/src`

### Task 9: Driver de microfone "TableX" (Mac) e instalação

**Files:**
- Create: `mac-driver/TableXAudio.c`, um AudioServerPlugIn mínimo baseado no NullAudio da Apple:
  - 1 dispositivo "TableX", fabricante "TableX", UID `app.tablex.audio.device`;
  - 48 kHz, 2 canais, float32;
  - 1 stream de saída + 1 de entrada, com um buffer circular interno de 200 ms.
    - A saída escreve no buffer e a entrada lê dele, com o atraso de um ciclo de IO.
    - Quando ninguém escreveu, a leitura devolve zeros. O buffer é zerado ao parar o IO de saída (Review Focus 4).
  - `kAudioDevicePropertyDeviceCanBeDefaultDevice` e `…CanBeDefaultSystemDevice` = false **na saída**, para o
    TableX nunca virar o alto-falante padrão.
- Create: `mac-driver/Info.plist`:
  - `CFBundleIdentifier` `app.tablex.audio`;
  - `AudioServerPlugIn_Factories` com a UUID da factory;
  - `CFBundleVersion` = versão do driver, um inteiro que só sobe quando o driver muda.
- Modify: `scripts/bundle-macos.sh`:
  - compila com `clang -bundle -arch arm64 -arch x86_64 -framework CoreAudio -framework CoreFoundation`;
  - monta `TableXAudio.driver/Contents/{Info.plist,MacOS/TableXAudio}`;
  - assina ad hoc e copia para `TableX.app/Contents/Resources/`.
- Create: `crates/audio/src/driver.rs` (só no Mac):
  ```rust
  pub enum DriverState { Missing, Outdated { installed: u32, bundled: u32 }, Installed }
  pub fn driver_state(bundled: &Path) -> DriverState;   // lê /Library/Audio/Plug-Ins/HAL/TableXAudio.driver/Contents/Info.plist
  pub fn install(bundled: &Path) -> Result<(), AudioError>; // osascript "do shell script … with administrator privileges"
  pub fn device_present() -> bool;                      // cpal: dispositivo de entrada chamado "TableX"
  ```
  - O `install` executa num só `do shell script`, para pedir a senha uma vez só:
    `rm -rf` do destino, `cp -R` do bundle, `chown -R root:wheel`, e então
    `launchctl kickstart -k system/com.apple.audio.coreaudiod` (ou `killall coreaudiod` como alternativa).
  - Depois espera até 5 s por `device_present()`.
- Modify: `crates/audio/src/play.rs` — `pub fn start_on(device_name: &str) -> Result<Player, AudioError>` (procura a
  saída pelo nome; `start()` passa a chamar a mesma rotina com o padrão)
- Modify: `.github/workflows/ci.yml` (job macOS: passo que compila o driver com o mesmo comando do script, para o CI
  pegar erro de C)
- Modify: `app/src/selftest.rs` (probe `Microfone TableX`, só no Mac)

**Interfaces:**
- Probe `Microfone TableX`:
  - `Missing` → `Aviso` "Driver não instalado", com o botão "Instalar" na janela do autoteste.
  - Instalado → toca 1 s de tom na saída "TableX" (`Player::start_on("TableX")`) e grava a entrada
    "TableX" com cpal ao mesmo tempo. `Ok` se o pico da entrada > 0,1 e a latência medida (atraso da correlação
    cruzada) < 40 ms. O detalhe mostra a latência.
  - Também verifica o silêncio sem sessão: pico < 0,001 com nada tocando.
- Plano B (spec, Restrições): se o `coreaudiod` recusar o driver ad hoc (o dispositivo não aparece depois da
  instalação), o probe dá `Falhou` com "macOS recusou o driver; use o BlackHole provisoriamente" e o link oficial do
  BlackHole. A Tarefa 10 aceita um dispositivo "BlackHole 2ch" no lugar do "TableX".

- [ ] **Step 1: Testes que falham** em `driver.rs`, sobre o parse do `Info.plist` com textos de exemplo:
  - `missing_when_no_plist` → Missing;
  - `outdated_when_lower_version`: instalado 1 e embutido 2 → Outdated;
  - `installed_when_same`.
- [ ] **Step 2:** testes → FAIL.
- [ ] **Step 3: Implementar** o driver em C, o script, o `driver.rs` e o passo de CI.
- [ ] **Step 4: Verificar.**
  - `sh scripts/bundle-macos.sh` gera `dist/TableX.app/Contents/Resources/TableXAudio.driver`.
  - `codesign -dv` mostra a assinatura ad hoc.
  - **Pedir ao usuário** (ele está no Mac) para clicar em "Instalar" no autoteste e digitar a senha.
  - Depois disso, `system_profiler SPAudioDataType | grep -A3 TableX` mostra o dispositivo, e o probe Microfone
    TableX dá Ok.
  - Se não aparecer, registrar o caso e seguir o plano B.
- [ ] **Step 5: Commit** `git commit -m "Driver de áudio 'TableX' (microfone) e instalação" -- mac-driver scripts/bundle-macos.sh crates/audio .github/workflows/ci.yml app/src/selftest.rs`

### Task 10: Microfone Windows → Mac na sessão

**Files:**
- Modify: `crates/proto/src/audio.rs`:
  - `pub const MIC_TAG: u8 = 0xA1`;
  - `AudioPacket` ganha `pub kind: Kind` (`Kind::{System, Mic}`); `encode`/`decode` usam o tag correspondente;
  - `is_audio` aceita os dois tags.
  - O microfone usa 1 canal e quadros de 5 ms.
- Create: `crates/audio/src/mic.rs`: `pub struct MicCapture`, com `start(on_chunk)` e `stop()`. Usa o cpal no
  dispositivo de entrada padrão; é o mesmo `PcmChunk` e passa pelo `Framer` com saída mono.
- Modify: `crates/audio/src/play.rs`:
  - `pub fn start_on(device_name: &str) -> Result<Player, AudioError>` (procura pelo nome entre as saídas);
  - o alvo do buffer passa a ser parâmetro: `start_with(device, target_ms)`. Para o microfone, alvo de 15 ms e
    máximo de 40 ms.
- Modify: `app/src/media.rs`:
  - `Viewing` (controlador) inicia `MicCapture` quando o remoto é Mac e o microfone não está mudo;
  - `Sharing` ganha um laço de recepção de datagramas, no mesmo padrão do laço de `Viewing::start`, que entrega os
    pacotes `Kind::Mic` a um `Player::start_on("TableX")`, ou a "BlackHole 2ch" pelo plano B.
- Modify: `app/src/peer.rs`:
  - `Command::SetMic { muted: bool }`;
  - ao começar a ser controlado por um Windows, se `driver_state` ≠ `Installed`, envia `Event::OfferMicDriver` uma
    vez por sessão (Review Focus 5).
- Modify: `app/src/ui/floating.rs` ou `app/src/ui/mod.rs`: diálogo no Mac com o texto "Instalar o microfone TableX
  para usar o microfone de quem controla?" e os botões [Instalar] e [Agora não]. "Agora não" fica valendo até o
  fim da sessão.
- Modify: `app/src/ui/overlay.rs`: botão de microfone na barra da sessão (ícone `ph::MICROPHONE` /
  `ph::MICROPHONE_SLASH`, no estilo atual), que envia `SetMic`.
- Modify: `app/src/selftest.rs`: probe `Microfone deste computador` (Windows e Mac), que grava 3 s do microfone
  padrão e informa o dispositivo e o pico, com a mensagem "Fale algo…".

**Interfaces:**
- Consumes: `Player::start_on`, `driver_state`, `device_present` (Tarefa 9); `SessionSummary.mic_sent` e
  `mic_received` (Tarefa 1).
- Falha ao abrir o microfone no Windows (privacidade do Windows bloqueando): um `Notice` local por sessão com o
  texto "O Windows bloqueou o microfone para o TableX (Configurações › Privacidade › Microfone)". O vídeo segue.

- [ ] **Step 1: Testes que falham.**
  - `mic_packet_roundtrip`: `Kind::Mic`, mono, 240 amostras → encode e decode iguais, com `buf[0] == 0xA1`.
  - `system_and_mic_are_distinct`.
  - Em `play.rs`, `mic_buffer_targets_15ms`: um `Player` de teste em modo buffer (sem dispositivo), alimentado com
    10 pacotes, mantém nível ≤ 40 ms.
  - Na lógica de oferta do driver, uma função pura `fn should_offer(state, offered_this_session, declined) -> bool`,
    com os casos: não oferecer duas vezes; não oferecer se instalado; não oferecer depois de "Agora não".
- [ ] **Step 2:** testes → FAIL.
- [ ] **Step 3: Implementar** o descrito acima.
- [ ] **Step 4:** testes → PASS. Rodar o smoke de duas instâncias no Mac com `TABLEX_SYNTHETIC`: o sintético também
  alimenta o microfone. O log do lado que compartilha mostra `mic: received N packets` e o resumo
  `microfone env/rec` > 0. Rodar também a verificação Windows.
- [ ] **Step 5: Commit** `git commit -m "Microfone do controlador vira o microfone 'TableX' no Mac" -- crates/proto crates/audio app/src`

### Task 11: Atraso — picos com causa e indicador de conexão degradada

**Files:**
- Modify: `app/src/media.rs` (`Viewing`). Cada quadro passa a registrar três partes:
  - `rede` = chegada do último fragmento − captura (com o relógio sincronizado);
  - `decodificação`;
  - `apresentação`.
  - Esses valores vão para `SessionSummary.latency` (Tarefa 1).
- Modify: `app/src/ui/overlay.rs` (indicador "Conexão instável" na barra; `ToolbarState.degraded: bool`)
- Create: `app/src/latency.rs`

**Interfaces:**
- Produces, em `app/src/latency.rs`:
  ```rust
  pub struct FrameTiming { pub network_us: u64, pub decode_us: u64, pub present_us: u64, pub lost: bool }
  pub enum Cause { Rede, Codificador, Decodificador, Tela }
  pub struct Window { /* últimos 2 s */ }
  impl Window {
      pub fn push(&mut self, t: FrameTiming, now: Instant) -> Option<(u64, Cause)>; // Some = pico (>16 ms) e a maior parte
      pub fn degraded(&self) -> bool; // p95 > 16 ms ou perda > 2 % na janela
  }
  ```
- Log de pico, no máximo 1 por segundo: `pico de <x> ms: rede <a> decod <b> tela <c> → causa provável <Cause>`.
- `Codificador` é atribuído quando o remetente envia o tempo de codificação. Para isso, `FrameMeta` ganha
  `encode_us: u16`, em µs/10 e saturado, no **mesmo** `PROTOCOL_VERSION` 5 da Tarefa 3. Se não couber no formato do
  fragmento, `rede` absorve esse tempo e o log diz "rede+codificação".
- O indicador da barra aparece com `degraded()` verdadeiro por ≥ 1 s e some depois de 3 s normais (histerese).

- [ ] **Step 1: Testes que falham** em `latency.rs`:
  - `spike_attributed_to_largest_part`: rede 20 ms, decod 2 ms, tela 1 ms → `Some((23_000, Rede))`;
  - `no_spike_under_16ms`;
  - `degraded_on_loss`: 100 quadros com 3 perdidos → true;
  - `window_forgets_after_2s`.
- [ ] **Step 2:** testes → FAIL.
- [ ] **Step 3: Implementar.** Fazer snapshot da barra com o indicador.
- [ ] **Step 4:** testes → PASS. O smoke de duas instâncias mantém p95 < 16 ms, e o resumo de sessão aparece no log
  com p50 e p95. Rodar também a verificação Windows.
- [ ] **Step 5: Commit** `git commit -m "Atraso: picos com causa, indicador de conexão instável" -- app/src crates/proto`

### Task 12: Fechamento — build, smoke completo e roteiro para o usuário

**Files:**
- Modify: `README.md` (seção "Autoteste" e "Microfone TableX"; como desinstalar o driver:
  `sudo rm -rf /Library/Audio/Plug-Ins/HAL/TableXAudio.driver && sudo killall coreaudiod`)
- Modify: `Cargo.toml` (versão → 0.2.0; protocolo novo, incompatível com 0.1.x)

- [ ] **Step 1:** rodar `~/.cargo/bin/cargo fmt --all --check`, o clippy global, `~/.cargo/bin/cargo test --all` e a
  verificação Windows → tudo limpo.
- [ ] **Step 2:** `~/.cargo/bin/cargo app` gera `dist/TableX.app` e o DMG. Abrir o app e rodar "Testar este computador"
  no Mac. Esperado: Ok em Monitores, Vídeo, Teclado, Som do sistema, Reprodução e Microfone TableX (com o driver
  instalado).
- [ ] **Step 3:** smoke de duas instâncias com som e microfone sintéticos, nas duas direções. Uma direção de cada
  vez; tentar as duas ao mesmo tempo dá a recusa da Tarefa 3. Conferir no log: p95 < 16 ms e som/microfone
  enviados e recebidos > 0.
- [ ] **Step 4: Commit** `git commit -m "TableX 0.2.0: autoteste, microfone, telas e vídeo do Windows" -- README.md Cargo.toml Cargo.lock`
- [ ] **Step 5: Roteiro para o usuário**, como mensagem final e não como arquivo:
  1. Publicar com `cargo release 0.2.0` (instalar nos dois computadores).
  2. Rodar "Testar este computador" no Windows e no Mac e mandar os dois relatórios.
  3. Fazer uma sessão Windows → Mac de 2 minutos com uma chamada de teste no Meet e mandar os dois `tablex.log`.
  4. Fazer uma sessão Mac → Windows de 1 minuto.
