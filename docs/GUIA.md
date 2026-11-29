# NexShare: guia completo

Este guia explica como o NexShare funciona, como colocar o servidor na sua VPS com Docker e como configurar e gerar o app para Windows e Linux.

- [1. O que é](#1-o-que-é)
- [2. Como funciona](#2-como-funciona)
- [3. O que vai rodar na VPS](#3-o-que-vai-rodar-na-vps)
- [4. Deploy na VPS](#4-deploy-na-vps)
  - [4.1 Preparar a VPS](#41-preparar-a-vps)
  - [4.2 Opção A: Dockerfile (docker build + docker run)](#42-opção-a-dockerfile-docker-build--docker-run)
  - [4.3 Opção B: tudo com docker compose](#43-opção-b-tudo-com-docker-compose)
  - [4.4 Conferir se está funcionando](#44-conferir-se-está-funcionando)
- [5. Configurar e gerar o app](#5-configurar-e-gerar-o-app)
- [6. Usando](#6-usando)
- [7. Atualizar, logs e manutenção](#7-atualizar-logs-e-manutenção)
- [8. Problemas comuns](#8-problemas-comuns)
- [9. Limites e segurança](#9-limites-e-segurança)

---

## 1. O que é

| Onde | O que dá para fazer |
|---|---|
| **App NexShare** (Windows e Linux) | Compartilhar a tela e assistir transmissões colando o **código** (`K7P-2QX`) ou o **link da sala** |
| **Site na sua VPS** (`https://seu-dominio/`) | Só **assistir**. Abrir `https://seu-dominio/?sala=K7P2QX` já entra direto na transmissão |

## 2. Como funciona

```
        ┌──────────────── VPS ────────────────┐
        │  Caddy/nginx (HTTPS)                │
        │     └─ tela-server  (salas, códigos,│
        │                      sinalização,   │
        │                      página web)    │
        │  coturn (TURN: repasse de vídeo     │
        │          só quando necessário)      │
        └───────▲──────────────────▲──────────┘
     sinalização│(WebSocket)       │sinalização
                │                  │
   ┌────────────┴──┐   vídeo    ┌──┴─────────────┐
   │ App de quem   │═══════════▶│ App ou navegador│
   │ transmite     │  WebRTC    │ de quem assiste │
   └───────────────┘  direto    └─────────────────┘
```

Passo a passo de uma transmissão:

1. **Você escolhe o monitor no app e clica em "Compartilhar tela".** A transmissão é toda **nativa** (pasta `native/`), sem passar pelo navegador:
   - **Windows:** o FFmpeg embutido captura o monitor pelo *Desktop Duplication* (o mesmo recurso do OBS) e comprime em H.264 **na placa de vídeo** (NVENC, AMF ou QuickSync; o app testa qual funciona; sem nenhuma, usa o Media Foundation do Windows). O som do PC vem do **WASAPI loopback**, comprimido em Opus.
   - **Linux (X11):** FFmpeg do sistema com `x11grab` e o monitor do PulseAudio/PipeWire.
   - O vídeo e o áudio são enviados por WebRTC em Rust (`webrtc-rs`).
2. O app abre um WebSocket com o servidor da VPS e **cria uma sala**. O servidor responde com:
   - o **código** de 6 caracteres (`K7P-2QX`; sem `0/O` e `1/I`, para não confundir);
   - um **segredo da sala**, que só o seu app conhece e que serve para reconectar caso a internet oscile;
   - **credenciais TURN temporárias** (válidas por 12 h).
3. Você envia o **código** ou o **link** (`https://seu-dominio/?sala=K7P2QX`) para quem vai assistir.
4. **Quem assiste** cola o código no app, ou abre o link no navegador. O servidor coloca essa pessoa na sala e avisa o seu app.
5. Seu app e o espectador trocam, **através do servidor**, as informações de conexão WebRTC (oferta/resposta SDP e candidatos ICE). Isso é a "sinalização" e são poucos kB.
6. **O vídeo vai direto do seu PC para o espectador** (ponto a ponto). O servidor não vê nem grava o vídeo.
7. Se a rede de alguém bloquear conexão direta (4G, rede corporativa, alguns roteadores), o vídeo passa pelo **TURN** da VPS, que só repassa os pacotes, já criptografados pelo WebRTC.

Detalhes:

- **Qualidade:** o vídeo é comprimido **uma vez** e a mesma transmissão vai para todos os espectadores. Dá para escolher resolução (720p a "Original") e FPS (30/60); as duas mudam **ao vivo** (a captura reinicia em menos de um segundo). A taxa é fixa (CBR): não diminui sozinha se a internet de alguém não aguentar; nesse caso, baixe a qualidade.
- **Keyframe a cada 1 s:** quem entra no meio começa a ver em até 1 segundo, e uma perda de pacotes some em até 1 segundo.
- **Perfil H.264 *constrained baseline*:** é o único que o Firefox decodifica em WebRTC, então funciona em qualquer navegador.
- **Pausar** para a captura, mas mantém a sala: quem está assistindo fica esperando você voltar, com o mesmo código.
- **Encerrar transmissão** apaga a sala: o código para de funcionar e a próxima transmissão ganha um código novo.
- **Fechou o app ou caiu a internet?** A sala espera **2 minutos**. Se o app voltar nesse tempo, continua com o mesmo código. Se não voltar, a sala é apagada.
- **A sinalização caiu, mas o vídeo continua?** O vídeo não depende do servidor depois de conectado, então continua passando enquanto o app reconecta sozinho.

## 3. O que vai rodar na VPS

| Serviço | Para quê | Portas |
|---|---|---|
| `tela-server` (`Dockerfile` na raiz do projeto) | salas, códigos, sinalização, credenciais TURN e a página web de assistir | 8080 (interna, atrás do proxy) |
| Proxy HTTPS (Caddy ou nginx) | HTTPS/WSS para o site e para o app | 80 e 443 TCP |
| `coturn` | TURN/STUN | 3478 UDP+TCP, 49160–49200 UDP |

O servidor **não guarda nada em disco**: as salas ficam só na memória. Reiniciar o container encerra as transmissões em andamento, e não há banco de dados nem backup.

Consumo: o `tela-server` usa poucos MB de RAM e quase nada de CPU. A banda da VPS só é usada de verdade quando o TURN entra em ação (cerca de 5 Mbps por espectador que precisar dele).

### Variáveis de ambiente do `tela-server`

| Variável | Obrigatória | Exemplo | O que faz |
|---|---|---|---|
| `PORT` | não (8080) | `8080` | porta HTTP interna |
| `TURN_URLS` | para usar TURN | `turn:exemplo.com:3478?transport=udp,turn:exemplo.com:3478?transport=tcp` | endereços do coturn, separados por vírgula |
| `TURN_SECRET` | para usar TURN | `9f2c…` (64 hex) | **o mesmo** `static-auth-secret` do coturn |
| `STUN_URLS` | não | `stun:exemplo.com:3478` | STUN (padrão: STUN público do Google) |
| `TRUST_PROXY` | **sim, atrás de proxy** | `1` | usa o IP real do cliente (`X-Forwarded-For`) no limite de tentativas. **Só ligue se a porta 8080 não estiver exposta para a internet** |

---

## 4. Deploy na VPS

### 4.1 Preparar a VPS

**1. Domínio.** Crie um registro DNS `A` apontando para o IP da VPS (por exemplo `tela.seudominio.com`).
Se não tiver domínio, use o **sslip.io**, que não precisa de cadastro: para o IP `203.0.113.10`, o domínio é `203-0-113-10.sslip.io` e funciona com HTTPS.

**2. Docker.** Se ainda não tiver:

```bash
curl -fsSL https://get.docker.com | sh
```

**3. Firewall.** Exemplo com `ufw` (libere as mesmas portas no painel do provedor, se ele tiver firewall próprio):

```bash
sudo ufw allow 22/tcp            # não se tranque fora do SSH
sudo ufw allow 80/tcp
sudo ufw allow 443/tcp
sudo ufw allow 3478/tcp
sudo ufw allow 3478/udp
sudo ufw allow 49160:49200/udp
sudo ufw enable
```

**4. Enviar o projeto para a VPS.** Com git, ou copiando do seu PC:

```bash
# do seu PC (WSL), na pasta acima de tela-share/
rsync -av --exclude target --exclude node_modules tela-share/ usuario@IP-DA-VPS:~/nexshare/
```

**5. Gerar o segredo do TURN** (guarde-o, ele é usado em dois lugares):

```bash
openssl rand -hex 32
```

### 4.2 Opção A: Dockerfile (docker build + docker run)

Use esta opção se você quer controlar cada container, ou se **a VPS já tem um nginx/Caddy** nas portas 80/443.

**1. Gerar a imagem.** Rode na raiz do projeto, porque o build precisa das pastas `server/` e `ui/`:

```bash
cd ~/nexshare
docker build -t nexshare .
```

**2. Rodar o servidor**, publicado **só no localhost** (o proxy é quem fica exposto):

```bash
DOMAIN=tela.seudominio.com
TURN_SECRET=cole-o-segredo-aqui

docker run -d --name nexshare --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -e TRUST_PROXY=1 \
  -e STUN_URLS="stun:$DOMAIN:3478" \
  -e TURN_URLS="turn:$DOMAIN:3478?transport=udp,turn:$DOMAIN:3478?transport=tcp" \
  -e TURN_SECRET="$TURN_SECRET" \
  nexshare
```

**3. Rodar o TURN (coturn):**

```bash
PUBLIC_IP=203.0.113.10   # IP público da VPS

docker run -d --name nexshare-turn --restart unless-stopped --network host \
  coturn/coturn:4 -n --log-file=stdout \
  --listening-port=3478 --min-port=49160 --max-port=49200 \
  --use-auth-secret --static-auth-secret="$TURN_SECRET" \
  --realm="$DOMAIN" --external-ip="$PUBLIC_IP" \
  --fingerprint --no-cli --no-multicast-peers --no-tls --no-dtls \
  --denied-peer-ip=0.0.0.0-0.255.255.255 \
  --denied-peer-ip=10.0.0.0-10.255.255.255 \
  --denied-peer-ip=100.64.0.0-100.127.255.255 \
  --denied-peer-ip=127.0.0.0-127.255.255.255 \
  --denied-peer-ip=169.254.0.0-169.254.255.255 \
  --denied-peer-ip=172.16.0.0-172.31.255.255 \
  --denied-peer-ip=192.168.0.0-192.168.255.255
```

> As linhas `--denied-peer-ip` impedem que alguém use o seu TURN para acessar a rede interna da VPS. Não remova.

**4. HTTPS na frente do servidor.** Escolha **um** dos três:

**a) Já tem Caddy:** adicione ao Caddyfile e recarregue.

```caddyfile
tela.seudominio.com {
	encode gzip
	reverse_proxy 127.0.0.1:8080
}
```

**b) Já tem nginx** (certificado via certbot). O bloco precisa repassar o WebSocket:

```nginx
server {
    listen 443 ssl;
    server_name tela.seudominio.com;
    # ssl_certificate / ssl_certificate_key do certbot aqui

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        # Substitui (não acrescenta): o servidor confia no primeiro IP desta lista.
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_read_timeout 1h;
    }
}
```

**c) Não tem proxy nenhum:** suba um Caddy em container, que emite o certificado sozinho:

```bash
mkdir -p ~/nexshare-caddy && cat > ~/nexshare-caddy/Caddyfile <<EOF
$DOMAIN {
	encode gzip
	reverse_proxy 127.0.0.1:8080
}
EOF

docker run -d --name nexshare-caddy --restart unless-stopped --network host \
  -v ~/nexshare-caddy/Caddyfile:/etc/caddy/Caddyfile:ro \
  -v nexshare-caddy-data:/data \
  caddy:2
```

### 4.3 Opção B: tudo com docker compose

Sobe servidor + Caddy + coturn de uma vez. Use se as portas 80/443 da VPS estiverem livres.

```bash
cd ~/nexshare/deploy
cp .env.example .env
nano .env        # DOMAIN, PUBLIC_IP e TURN_SECRET
docker compose up -d --build
```

O arquivo é o `deploy/docker-compose.yml`. Ele usa o mesmo `Dockerfile` da raiz, como na opção A.

### 4.4 Conferir se está funcionando

1. **Site:** abra `https://tela.seudominio.com/`. Deve aparecer "Assistir uma transmissão" com cadeado de HTTPS válido.
2. **Logs do servidor:** `docker logs nexshare` deve mostrar `ouvindo na porta 8080`. Se aparecer `TURN desativado`, faltou `TURN_URLS` ou `TURN_SECRET`.
3. **TURN:** gere uma credencial de teste na VPS:

   ```bash
   u="$(( $(date +%s) + 3600 )):teste"
   p=$(printf %s "$u" | openssl dgst -sha1 -hmac "$TURN_SECRET" -binary | base64)
   echo "usuário: $u"; echo "senha:   $p"
   ```

   Abra <https://webrtc.github.io/samples/src/content/peerconnection/trickle-ice/>, adicione `turn:tela.seudominio.com:3478` com esse usuário e essa senha e clique em *Gather candidates*. Se aparecer um candidato do tipo **`relay`**, o TURN está funcionando.

---

## 5. Configurar e gerar o app

### 5.1 Apontar para a sua VPS

O endereço da VPS vem da variável **`NEXSHARE_SERVER`** na hora de compilar e não fica no código nem no git. Crie um `.env` na raiz do projeto (ele está no `.gitignore`):

```bash
cp .env.example .env
# edite: NEXSHARE_SERVER=wss://tela.seudominio.com/ws
```

Ou passe a variável direto no comando: `NEXSHARE_SERVER=wss://tela.seudominio.com/ws npm run build` (no PowerShell: `$env:NEXSHARE_SERVER="wss://..."; npm run build`). A variável tem prioridade sobre o `.env`.

Sem ela, a compilação para com uma mensagem explicando o que falta. Depois de trocar o domínio, **gere o app de novo**: o endereço fica embutido nele. A página web da VPS não precisa disso, porque sempre usa o próprio domínio.

> O domínio não é um segredo: ele fica dentro do `.exe` e aparece nos links das salas. Tirá-lo do git só evita expô-lo no repositório.

### 5.2 Ferramentas

| Ferramenta | Versão | Onde baixar |
|---|---|---|
| Rust | 1.77 ou mais nova | <https://rustup.rs> |
| Node.js | 18 ou mais novo | <https://nodejs.org> |

Na pasta do projeto, uma vez só:

```bash
npm install
```

### 5.3 Windows

O instalador leva junto o **FFmpeg** (build LGPL, com os codificadores de hardware e Opus, ~45 MB comprimido). Baixe-o uma vez antes de compilar:

```bash
npm run fetch-ffmpeg     # salva em src-tauri/bin/ (fora do git)
```

**Compilando pelo Linux/WSL (é como este projeto é gerado hoje).** Uma vez só:

```bash
sudo apt update && sudo apt install -y nsis lld llvm clang
ln -sf /usr/bin/clang ~/.local/bin/clang-cl          # o Ubuntu não cria esse atalho
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin
```

O NSIS 3.08 do Ubuntu 22.04 não tem `Win/RestartManager.nsh`, que o Tauri exige. Monte uma cópia com ele:

```bash
cp -r /usr/share/nsis ~/.local/share/nsis-tauri/root
node -e 'fetch("https://raw.githubusercontent.com/kichik/nsis/master/Include/Win/RestartManager.nsh").then(r=>r.text()).then(t=>require("fs").writeFileSync(process.env.HOME+"/.local/share/nsis-tauri/root/Include/Win/RestartManager.nsh",t))'
```

Para gerar:

```bash
PATH="$HOME/.local/bin:$PATH" NSISDIR="$HOME/.local/share/nsis-tauri/root" npm run build:windows
```

O instalador sai em `src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/NexShare_0.1.0_x64-setup.exe`.

**Compilando no próprio Windows:** precisa do *Microsoft C++ Build Tools* ("Desenvolvimento para desktop com C++"). Depois `npm run fetch-ffmpeg` e `npm run build`; o instalador sai em `src-tauri\target\release\bundle\nsis\`.

Distribua o `-setup.exe` para os amigos. Na primeira execução, o Windows SmartScreen pode avisar que o app é de "editor desconhecido", porque não tem assinatura de código: clique em *Mais informações → Executar assim mesmo*.

### 5.4 Linux

Dependências (Ubuntu/Debian):

```bash
sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file \
  libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
npm run build
```

Os instaladores ficam em `src-tauri/target/release/bundle/`: `deb/`, `rpm/` e `appimage/`.

No Linux o app usa o `ffmpeg` do sistema (`sudo apt install ffmpeg`) para transmitir, capturando a tela X11 inteira (`x11grab`) e o som pelo PulseAudio/PipeWire. Wayland puro não é suportado: use uma sessão X11.

> ⚠️ **Assistir pelo app no Linux:** a reprodução usa o **WebKitGTK** da distribuição, que muitas vezes vem **sem WebRTC**. Nesse caso aparece um aviso no topo do app; transmitir continua funcionando, e para assistir use o link no Chrome ou no Firefox.

### 5.5 Rodar em modo desenvolvimento

```bash
npm run dev
```

Para apontar o app para outro servidor sem recompilar (por exemplo um servidor local de testes), abra o console do app (botão direito → Inspecionar, só em modo dev) e rode:

```js
localStorage.setItem('nexshare:server', 'ws://127.0.0.1:8090/ws'); location.reload();
```

Servidor local de testes: `cd server && PORT=8090 cargo run` (a página web fica em `http://127.0.0.1:8090/`).

---

## 6. Usando

**Transmitir (app → aba *Compartilhar*):**

1. Em **O que compartilhar**, escolha um **monitor** ou uma **janela** (ex.: *Counter-Strike 2 · cs2.exe*). Escolha também a **Qualidade**, a **Taxa de quadros**, o **Som do PC** e, se quiser narrar, o **Microfone** ("Nenhum" por padrão).
2. Clique em **Compartilhar tela**. Não aparece seletor do navegador: a captura começa direto no que foi escolhido.
3. Copie o **código** ou o **link** e envie.
4. A lista *Assistindo* mostra quem está conectado. Abaixo de "Ao vivo" aparece o que está saindo: resolução · fps · Mbps · codificador (ex.: *NVIDIA NVENC*) · o que vai no áudio (ex.: *som do PC sem o Discord + microfone*) · prioridade de GPU.

**Monitor ou janela:**

- **Janela** (Windows Graphics Capture): só aquela janela vai, mesmo coberta por outras; notificações e o resto da área de trabalho ficam de fora. Se você redimensionar a janela, a imagem é reescalada mantendo a proporção.
- **Monitor** (Desktop Duplication): vai tudo o que aparece naquela tela.
- Abriu um programa depois? Clique em **↻** para atualizar a lista. Janelas minimizadas não aparecem (o Windows não as captura).
- Dá para **trocar ao vivo**: escolha outro monitor ou outra janela durante a transmissão. Só o vídeo reinicia (menos de 1 s); o código e os espectadores continuam.
- Se a janela transmitida for fechada, a transmissão de vídeo para com um aviso; escolha outra fonte e clique em **Voltar a compartilhar**.
- No Linux só existe a opção de tela inteira.

**Som do PC:**

| Opção | O que vai na transmissão |
|---|---|
| **Só o aplicativo compartilhado** (padrão ao compartilhar uma janela) | só o som do programa da janela escolhida (ex.: só o CS). O Discord e qualquer outro programa ficam de fora, então quem está na call **não se ouve duas vezes**. Se trocar de janela ao vivo, o áudio acompanha. |
| **Só o som de outro aplicativo** | escolha na lista qualquer programa aberto (ex.: transmitir o monitor com o som só do Spotify). |
| **Todo o som do PC** (padrão ao compartilhar um monitor) | tudo o que toca, **inclusive a call do Discord**; o app mostra um aviso amarelo. |
| **Nenhum** | sem som do PC (o microfone, se escolhido, continua indo). |

- Separar o som por aplicativo usa um recurso do **Windows 10 (versão 2004 ou mais nova) ou 11**. Em Windows mais antigo, o app transmite todo o som e mostra um aviso amarelo.
- No Linux, qualquer opção diferente de *Nenhum* envia todo o som do PC.

**Microfone:**

- É misturado ao som do PC no próprio app (no Linux, pelo FFmpeg). A lista mostra os microfones conectados quando o app abriu; o padrão do Windows aparece como *(padrão)*. Conectou um microfone depois? Reabra o app.
- As opções de áudio ficam travadas durante a transmissão. Para trocar, clique em **Pausar**, mude e compartilhe de novo (o código continua o mesmo).

**Webcam (estilo Twitch):**

- Em **Webcam → Câmera**, escolha a câmera. Aparecem as opções de **posição** (um dos quatro cantos), **formato** (quadrada, arredondada ou redonda) e **tamanho** (P, M, G = 18%, 25% ou 33% da altura do vídeo).
- A prévia no palco mostra exatamente onde a câmera vai ficar.
- Dá para mudar tudo **ao vivo**; o vídeo reinicia em cerca de 1 segundo (a câmera é reaberta).
- A câmera é **misturada no próprio vídeo** (FFmpeg): quem assiste vê tudo junto, no app ou no site.
- Com webcam ligada, a imagem passa pela CPU para a montagem (sem webcam, fica toda na GPU). Em PCs mais fracos, se o jogo pesar, use a webcam no tamanho P ou 30 fps.
- Se a câmera estiver em uso por outro programa (Discord, OBS…), a transmissão continua **sem** ela e aparece um aviso amarelo. Feche a câmera no outro programa e escolha de novo.
- No Linux, as câmeras V4L2 (`/dev/video*`) aparecem na lista.

**Assistir:**

- **No app:** aba *Assistir*, cole o código ou o link e clique em *Assistir*.
- **No navegador:** abra o link (`https://seu-dominio/?sala=...`), ou abra o site e cole o código.
- Controles: volume, tela cheia (ou duplo clique no vídeo) e *Sair*. No canto aparece resolução · FPS · Mbps · codec.

**Configurações recomendadas:**

| Uso | Qualidade | FPS |
|---|---|---|
| Jogo (CS2, Valorant…) | 1080p | 60 |
| Código, planilhas, slides | 1080p ou Original | 30 |
| Internet de upload fraca | 720p | 30 |

**CS2 e outros jogos:**

- Prefira **Tela cheia em janela** ou **Janela sem bordas**. O Desktop Duplication costuma capturar até tela cheia exclusiva, mas a janela sem bordas é a opção mais garantida.
- A captura só lê a imagem do monitor (como o OBS); não toca no jogo nem interage com o anti-cheat.
- A compressão roda na placa de vídeo, então o impacto no FPS do jogo é pequeno.

**Quanto de internet precisa (upload de quem transmite):**

| Qualidade | 60 fps, por espectador | 3 espectadores |
|---|---|---|
| 720p | 3 Mbps | 9 Mbps |
| 1080p | 6 Mbps | 18 Mbps |
| 1440p | 10 Mbps | 30 Mbps |

Em 30 fps, cerca de 60% disso. A taxa é fixa: se o upload não aguentar, o vídeo dos espectadores trava e se recupera a cada segundo. Nesse caso, baixe a qualidade.

---

## 7. Atualizar, logs e manutenção

**Atualizar o servidor (opção A):**

```bash
cd ~/nexshare && git pull     # ou rsync de novo
docker build -t nexshare .
docker rm -f nexshare
# rode de novo o mesmo "docker run" do passo 4.2.2
```

**Atualizar o servidor (opção B):** `cd ~/nexshare/deploy && docker compose up -d --build`

> Atualizar o servidor encerra as transmissões em andamento (as salas ficam na memória).

**Logs:**

```bash
docker logs -f nexshare
docker logs -f nexshare-turn
```

**Mudou a interface (`ui/`)?** A página web vem embutida no servidor, então gere a imagem de novo. O app também precisa ser gerado de novo.

---

## 8. Problemas comuns

| Sintoma | Causa provável | Solução |
|---|---|---|
| App: "Não foi possível conectar ao servidor" | `NEXSHARE_SERVER` errado no `.env`, ou o proxy não repassa WebSocket | confira o domínio e gere o app de novo; no nginx, confira `Upgrade`/`Connection` |
| Espectador fica em "Conectando…" e depois "Não deu para conectar direto…" | rede bloqueando conexão direta e o TURN não está funcionando | faça o teste do TURN (4.4); confira as portas 3478 e 49160–49200/UDP no firewall **e** no painel do provedor; confira se o `TURN_SECRET` é o mesmo nos dois containers |
| "Código não encontrado" | sala encerrada, o app de quem transmite ficou mais de 2 min fechado, ou o servidor reiniciou | peça um código novo |
| "Muitos códigos errados. Aguarde um minuto" | mais de 10 códigos errados em 1 minuto vindos do mesmo IP | aguarde 1 minuto |
| Todos os espectadores contam como o mesmo IP no limite de tentativas | `TRUST_PROXY` desligado atrás do proxy, ou o nginx sem o `X-Forwarded-For` | `-e TRUST_PROXY=1` e o header do exemplo |
| Vídeo preto ao transmitir um jogo | jogo em tela cheia exclusiva | use tela cheia em janela ou janela sem bordas |
| Vídeo travando ou com resolução baixa | pouco upload para o número de espectadores | baixe a qualidade ou o FPS |
| Transmissão lenta só com o jogo aberto | GPU a 100%: o jogo sem limite de FPS deixa pouco para a captura | o app já pede prioridade alta de GPU (veja "GPU: prioridade alta" na linha de "Ao vivo"); se aparecer "normal", rode o NexShare como administrador; limitar o FPS do jogo (`fps_max` no CS2) também resolve |
| Aviso de WebRTC no topo do app (Linux) | WebKitGTK sem WebRTC | assista pelo link no navegador e transmita pelo Windows (veja 5.4) |
| Sem som na transmissão | "Som do PC" em *Nenhum*, ou a captura de áudio falhou (aparece um aviso amarelo no app) | escolha outra opção antes de compartilhar; confira se há uma saída de som padrão no Windows |
| Espectadores ouvem a call do Discord / se ouvem duas vezes | "Som do PC" em *Todo o som do PC* | escolha **Só o aplicativo compartilhado** ou o aplicativo na lista |
| Com "Só o aplicativo compartilhado", o jogo fica mudo | o som daquele jogo sai por outro processo (alguns launchers/anti-cheats) | escolha na lista o processo que toca o som, ou **Todo o som do PC** |
| Espectador vê o vídeo, mas sem som | o navegador bloqueou som automático | clique em **🔊 Ativar som** na barra do player |
| "Nenhum codificador H.264 funcionou" | driver de vídeo desatualizado ou ausente | atualize o driver da NVIDIA/AMD/Intel |
| "FFmpeg não encontrado" | instalação incompleta | reinstale o app (o `ffmpeg.exe` fica ao lado do `NexShare.exe`) |
| Monitor que não aparece na lista | monitor ligado a outra placa de vídeo (notebook com duas GPUs) | por enquanto só os monitores da placa principal aparecem; escolha a **janela** do programa em vez do monitor |
| Janela que não aparece na lista | estava minimizada ou abriu depois | restaure a janela e clique em **↻** |
| Janela com imagem preta | alguns programas bloqueiam captura (players com DRM, como Netflix no navegador) | não há como contornar; compartilhe outra coisa |

---

## 9. Limites e segurança

- **Espectadores por sala:** até 10 no servidor. Na prática, o limite é o upload de quem transmite (veja a tabela da seção 6).
- **Quem tem o código assiste.** O código é o único segredo de uma transmissão. Para dificultar adivinhar códigos, o servidor aceita no máximo **10 códigos errados por minuto por IP** e **5 salas criadas por minuto por IP**.
- **Encerrar transmissão** invalida o código na hora. Use se o código vazou.
- **Só o app que criou a sala consegue transmitir nela.** O segredo da sala fica só no app, e o site não tem a opção de transmitir.
- **O servidor não vê o vídeo.** O WebRTC criptografa a mídia de ponta a ponta (DTLS-SRTP), mesmo quando ela passa pelo TURN.
- **As credenciais TURN são temporárias** (12 h) e derivadas do `TURN_SECRET`, que nunca sai da VPS.
- O TURN **não repassa para IPs privados** (`--denied-peer-ip`), para não virar uma porta para a rede interna da VPS.
- Nada é gravado em disco: nem salas, nem nomes, nem vídeo.
