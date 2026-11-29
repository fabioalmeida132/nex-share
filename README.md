# TelaShare

Compartilhamento de tela por código.

- **App (Windows e Linux):** compartilha a tela e assiste transmissões, colando o **código** (`K7P-2QX`) ou o **link da sala**.
- **Site na sua VPS:** só assiste. Abrir `https://seu-dominio/?sala=K7P2QX` já entra na transmissão.

O vídeo vai direto de quem transmite para cada espectador (WebRTC). A VPS só conecta as pessoas e, quando uma rede bloqueia conexão direta, repassa o vídeo pelo TURN.

📘 **Guia completo** (como funciona, deploy com Dockerfile, gerar o app, problemas comuns): [docs/GUIA.md](docs/GUIA.md)

## Resumo rápido

```bash
# VPS: servidor (veja o guia para o TURN e o HTTPS)
docker build -f server/Dockerfile -t telashare .
docker run -d --name telashare --restart unless-stopped -p 127.0.0.1:8080:8080 \
  -e TRUST_PROXY=1 -e TURN_URLS="turn:SEU-DOMINIO:3478?transport=udp" -e TURN_SECRET="..." telashare

# App: aponte ui/config.js para wss://SEU-DOMINIO/ws e gere
npm install
npm run build
```

## Estrutura

```
ui/          interface (usada pelo app e servida pela VPS)
server/      servidor da VPS (Rust) + Dockerfile
src-tauri/   app desktop (Tauri 2)
deploy/      docker-compose opcional: servidor + Caddy (HTTPS) + coturn (TURN)
docs/        guia completo
```
