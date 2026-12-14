# TableX — fazer funcionar de verdade (teclado, duas direções, som, microfone, atraso)

Data: 2026-12-14 · Projeto 1 de 2 (o projeto 2, nova interface e HUD, vem depois em conversa própria)

## Intenção

O TableX é um KVM/acesso remoto em rede local entre um PC Windows e um MacBook. Uso principal: o usuário fica
no Windows (com fone) e controla o Mac, inclusive para **participar de reuniões (Meet/Teams/Zoom) abertas no
Mac usando o fone do Windows**. Hoje o app não serve para o uso diário:

- o teclado Windows → Mac não funciona (log do Mac: 0 teclas recebidas em ~3 min de sessão, com milhares de
  eventos de mouse — as teclas não saem do Windows);
- o Mac controlando o Windows não mostra imagem (log do Windows: o codificador de vídeo de hardware parou nas
  duas telas logo ao iniciar, `0x80004005 "stopped requesting input"`);
- o som do Mac não chega ao Windows (a captura inicia, mas nenhum envio é registrado);
- o microfone do Windows não existe no Mac;
- há momentos de atraso ao mexer no Mac;
- criou 2 telas extras no Mac (o Windows informou 2 monitores; o usuário pode ter só 1 em uso).

Sucesso = uma reunião inteira no Mac, operada do Windows: imagem fluida, teclado e mouse, som da reunião no fone
e voz do fone saindo como microfone no Mac. E o caminho inverso (Mac controla Windows) com imagem, teclado,
mouse e som.

## Equipamento do usuário

- Windows: NVIDIA RTX 3060, 2 monitores. Um deles fica desligado na tomada de vez em quando, **mas o cabo HDMI
  continua conectado** — para o Windows ele pode continuar "ativo" na área de trabalho.
- Mac: MacBook com M4. O usuário fica perto do Mac durante as sessões e é quem instala o driver, na frente dele.
- Rede: não informada. *(Decisão do desenvolvedor: a meta < 16 ms vale para rede cabeada ou Wi-Fi bom; em Wi-Fi
  ruim, degradar com aviso em vez de travar.)*

## Objetivos

1. **Telas (Windows controla Mac):** cada monitor **ativo** do Windows vira uma tela extra do Mac
   (tela virtual), detectado automaticamente, sem configuração; as telas somem ao encerrar. O mouse atravessa
   entre as telas extras e a tela física do MacBook (já existe). Monitores "fantasma" (não fazem parte da área
   de trabalho, desconectados, espelhados) não contam. Caso real do usuário: monitor **desligado na energia com
   o HDMI ainda conectado** — tentar detectar que ele está desligado (estado de energia do monitor / DDC/CI);
   *(decisão do desenvolvedor: se não houver como detectar com segurança, a barra da sessão oferece "usar só
   este monitor" e o TableX lembra a escolha para aquele conjunto de monitores, para que nas próximas vezes
   seja automático).*
2. **Mac controla Windows:** as telas reais do Windows aparecem espelhadas no Mac (uma janela por monitor). O
   envio de vídeo do Windows não pode falhar: se o codificador de hardware falhar, troca sozinho para um
   codificador alternativo (software) sem derrubar a sessão. O foco é fazer o hardware (NVENC da RTX 3060,
   via Media Foundation ou API da NVIDIA) funcionar; *(decisão do desenvolvedor: o alternativo em software pode
   perder resolução/fluidez, com aviso — é socorro, não o caminho normal).*
3. **Teclado nas duas direções.**
4. **Som:** o som do computador controlado toca no controlador, nas duas direções. Quando o Windows controla o
   Mac, **os alto-falantes do Mac ficam mudos durante a sessão** (o usuário fica perto do Mac; evita eco no
   microfone do fone) e o volume anterior é restaurado ao encerrar — inclusive se o app fechar de forma
   inesperada (restaurar na próxima abertura). A captura do som precisa continuar funcionando com o Mac mudo.
5. **Microfone (Windows → Mac neste projeto):** o microfone padrão do Windows (o fone) aparece no Mac como um
   dispositivo de entrada chamado **"TableX"**, selecionável em qualquer app. Implementado com **driver de áudio
   próprio** (AudioServerPlugIn), instalado pelo próprio TableX na primeira vez que for necessário (uma senha de
   administrador; reinicia o áudio do Mac por ~1 s).
6. **Atraso:** meta < 16 ms entre captura e imagem, sem picos. A barra indica quando a conexão degrada; o log
   registra picos com a causa provável (rede, codificador, decodificador/tela).
7. **Autoteste:** botão **"Testar este computador"** em Configurações; ~30 s; verifica neste computador:
   captura de teclas, codificação de vídeo (hardware e alternativo), captura e reprodução de som, existência e
   recepção do microfone "TableX" (Mac), monitores detectados. Gera um relatório em texto (arquivo + botão
   "Copiar") que o usuário envia ao desenvolvedor.
8. **Diagnóstico:** o log da execução anterior é preservado (`tablex-anterior.log` ao lado do atual); o log
   registra monitores detectados (nome, resolução, escala, ativo) e um resumo por sessão (duração, latência
   p50/p95, picos, quadros perdidos, teclas/som/microfone enviados e recebidos).
9. **Verificação de atualizações:** corrigir o `403` do GitHub (limite de consultas anônimas) — tratar como
   "tente mais tarde" sem erro visível e espaçar as consultas.

## Não-objetivos

- Nova interface/HUD (projeto 2). Mudanças visuais aqui só o mínimo para expor o autoteste e o indicador de
  conexão degradada, no estilo atual.
- Microfone Mac → Windows (exigiria driver no Windows).
- Telas extras no Windows quando o Mac controla (exigiria driver IDD).
- Assinatura Apple Developer ID / notarização.

## Anti-objetivos (falha mesmo que "funcione")

- Qualquer recurso novo que aumente a latência do vídeo acima de 16 ms (p95) ou cause travadas.
- Microfone com atraso perceptível em conversa (meta: < 80 ms fim a fim) ou com eco/cortes constantes.
- Instalar o driver sem o usuário saber, ou pedir senha repetidamente.
- Sessão que cai porque um componente auxiliar falhou (som, microfone ou codificador devem degradar sozinhos,
  com aviso, sem derrubar vídeo/teclado/mouse).

## Decisões do desenvolvedor (o usuário pode corrigir)

- Uma direção por vez: os dois computadores não se controlam simultaneamente (evita eco do som em laço).
- Os dois computadores precisam da mesma versão do TableX; versões diferentes → aviso "atualize o outro
  computador" ao conectar, sem compatibilidade com versões antigas.
- Se o macOS recusar o driver próprio, o BlackHole é aceito só como provisório; o critério de sucesso continua
  sendo o microfone "TableX".
- O codificador alternativo do Windows pode degradar (ver objetivo 2).
- Monitor desligado com HDMI conectado: detecção automática, com "usar só este monitor" lembrado como reserva.

## Restrições

- Rust, workspace atual (crates `proto`, `net`, `session`, `capture`, `codec`, `render`, `input`, `audio`,
  `clipboard`, app eframe/egui 0.38). Protocolo QUIC (quinn): controle no stream confiável, mídia em datagramas.
- O desenvolvedor só roda o Mac localmente; o Windows só é testado pelo usuário (daí o autoteste).
  CI (GitHub Actions) compila e testa nos dois sistemas, sem GPU, som ou teclado reais.
- macOS: app assinado ad hoc (identificado por `app.tablex.TableX`); permissões de Gravação de Tela e
  Acessibilidade. O driver de áudio também ficará sem certificado Apple — é preciso validar que o
  `coreaudiod` carrega um plug-in HAL assinado ad hoc; se não carregar, plano B: BlackHole (detectar e oferecer
  o instalador oficial), com o TableX escrevendo nele.
- Windows: instalação por usuário (sem admin). Codificador atual: Media Foundation de hardware.
- Licenças: o driver parte do exemplo oficial da Apple (NullAudio / "Creating an Audio Server Driver Plug-in"),
  não do código do BlackHole (GPL).

## Abordagens consideradas

1. **Corrigir + autoteste embutido** *(escolhida pelo usuário)* — cada defeito corrigido e o app ganha o
   "Testar este computador", que transforma cada rodada no Windows em "clica e manda o relatório".
2. Corrigir e validar só com sessões reais + logs — mais rápido de começar, mas cada defeito restante no
   Windows custa uma rodada de teste/log (o teclado já levou três sem conclusão).
3. Testes em Windows do GitHub Actions — descartado: sem GPU, som e teclado reais.

Microfone: **driver próprio "TableX"** (escolhido) vs BlackHole (reserva, se o macOS recusar o driver ad hoc).

## Decisões já tomadas

- Telas extras do Mac = uma por monitor ativo do Windows, automático, sem ajuste. (A opção "usar meus
  monitores como telas extras" deixa de ser opcional quando o controlado é um Mac.)
- Mac controla Windows = espelhamento das telas reais.
- Microfone por driver próprio chamado "TableX"; instalação disparada pelo app na primeira necessidade.
- Ordem: este projeto antes da nova interface.

## Pontos conhecidos (achados de investigação)

- **Teclado:** o Mac recebe mouse mas 0 teclas. O caminho no Windows: hook `WH_KEYBOARD_LL`
  (`crates/input/src/win.rs`) → decide "teclas vão para o remoto" (`GrabSwitch::wants_keys`, que agora também
  checa a janela em primeiro plano) → `RemoteControl` (`app/src/control.rs`) → `Control::Input` no stream
  confiável → no Mac, `Injection` → `CgEventInjector`. Causa raiz não confirmada; o autoteste deve dizer se o
  hook vê as teclas e se elas seriam enviadas. Correção anterior (decidir o foco em `logic()` e no próprio hook)
  ainda não foi validada pelo usuário.
- **Vídeo do Windows:** falha do MFT de hardware ao iniciar (`0x80004005`), nas duas telas ao mesmo tempo
  (`crates/codec/src/win.rs`). Precisa de causa (ex.: duas sessões de hardware simultâneas, formato de entrada,
  modo assíncrono) **e** de alternativo em software.
- **Som do Mac:** `ScreenCaptureKit` com `capturesAudio` inicia (`crates/audio/src/macos.rs`), mas o log não
  registra envio. Hipóteses: o stream só de áudio não entrega amostras sem uma saída de vídeo registrada; o
  formato do `AudioBufferList` difere do esperado (a conversão devolve `None` em silêncio). Investigar com o
  autoteste/log.
- **Telas fantasma:** `tablex_render::monitors()` no Windows usa `EnumDisplayMonitors`; precisa filtrar pelo que
  está de fato na área de trabalho e logar o que encontrou.
- **Log apagado ao abrir:** `app/src/main.rs::init_logging` trunca; a sessão do problema se perdeu.

## Microfone — como deve se comportar

- No Windows (controlador), durante uma sessão com Mac, o microfone padrão é capturado continuamente (som
  48 kHz, mono, quadros de 5–10 ms) e enviado em datagramas próprios (marcados como microfone, distintos do
  som do sistema e do vídeo). Botão de mudo na barra da sessão (o ícone de microfone existente ou novo, no
  estilo atual).
- No Mac, o app recebe e escreve num buffer circular compartilhado com o driver; o driver expõe o dispositivo de
  entrada "TableX" (48 kHz, mono ou estéreo) que lê desse buffer; sem sessão, entrega silêncio.
- Instalação (o usuário está na frente do Mac e é administrador): ao iniciar uma sessão controlada por um Windows
  (ou pelo botão no autoteste), se o driver não estiver instalado, o Mac mostra um pedido claro ("Instalar o microfone TableX para usar o microfone de quem
  controla?"); ao aceitar, pede a senha uma vez, copia o plug-in para `/Library/Audio/Plug-Ins/HAL/` e reinicia o
  `coreaudiod`. Versão do driver embutida no app; atualiza quando o app trouxer versão nova.
- Latência do microfone: alvo < 80 ms fim a fim.

## Deixado para quem constrói

- Mecanismo de comunicação app ↔ driver (memória compartilhada, socket, etc.), formato exato dos datagramas do
  microfone, tamanho dos buffers.
- Escolha do codificador alternativo de software no Windows (licença compatível, sem exigir instalação).
- Formato do relatório do autoteste e onde fica salvo, desde que seja texto legível e fácil de copiar.
- Como medir e atribuir picos de latência.
- Como espaçar/autenticar a verificação de atualizações (sem token embutido no app).
- Estrutura de testes automatizados (o que roda no CI vs ignorado/manual).
