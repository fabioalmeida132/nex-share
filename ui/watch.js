import { $, codeFromInput, connect, formatCode, setStatus } from './common.js';
import { IS_APP, SERVER_URL } from './config.js';

const NAME_KEY = 'nexshare:name';

export function initWatch() {
  const video = $('remote');
  const overlayEl = $('watch-status');
  let target = null;
  let iceServers = [];
  let channel = null;
  let pc = null;
  let offerId = null;
  let leaving = false;
  let connectedOnce = false;
  let retryTimer = null;
  let statsTimer = null;

  $('name-input').value = localStorage.getItem(NAME_KEY) ?? '';

  function overlay(text) {
    overlayEl.textContent = text ?? '';
    overlayEl.hidden = !text;
  }

  function open() {
    channel = connect(SERVER_URL, { type: 'viewer', code: target.code, name: target.name }, {
      onMessage: handle,
      onClose: () => {
        closePeer();
        if (leaving) return;
        overlay(connectedOnce ? 'Conexão perdida. Tentando de novo…' : 'Não consegui falar com o servidor. Tentando de novo…');
        retryTimer = setTimeout(open, 3000);
      },
    });
  }

  async function handle(msg) {
    switch (msg.type) {
      case 'welcome':
        connectedOnce = true;
        iceServers = msg.iceServers ?? [];
        overlay(msg.hostOnline ? 'Aguardando a transmissão começar…' : 'Quem compartilha está offline. Aguardando…');
        break;
      case 'host-offline':
        // Only the signaling dropped: if video is still arriving, keep watching.
        if (pc?.connectionState === 'connected') break;
        closePeer();
        overlay('Quem compartilha desconectou. Aguardando…');
        break;
      case 'signal':
        await onSignal(msg.data ?? {});
        break;
      case 'ended':
        if (!connectedOnce) {
          // Wrong code, full room, rate limit: back to the form with the reason.
          leave();
          setStatus($('join-error'), msg.reason, 'error');
          return;
        }
        leaving = true;
        closePeer();
        overlay(msg.reason ?? 'A transmissão terminou.');
        break;
    }
  }

  async function onSignal(data) {
    if (data.stop) {
      closePeer();
      overlay('A transmissão foi pausada.');
      return;
    }
    if (data.description?.type === 'offer') {
      closePeer();
      const id = (offerId = data.offerId);
      const peer = (pc = new RTCPeerConnection({ iceServers }));
      peer.ontrack = (e) => {
        const stream = e.streams[0] ?? new MediaStream([e.track]);
        if (video.srcObject !== stream) {
          video.srcObject = stream;
          play();
        }
        updateSound(); // the audio track may arrive after the video one
      };
      peer.onicecandidate = (e) =>
        e.candidate && channel.send({ type: 'signal', data: { candidate: e.candidate.toJSON(), offerId: id } });
      peer.onconnectionstatechange = () => {
        if (peer !== pc) return;
        if (peer.connectionState === 'connected') overlay(null);
        if (peer.connectionState === 'failed')
          overlay('Não deu para conectar direto ao computador de quem compartilha: a rede de um de vocês está bloqueando.');
      };
      await peer.setRemoteDescription(data.description);
      await peer.setLocalDescription();
      channel.send({ type: 'signal', data: { description: peer.localDescription.toJSON(), offerId: id } });
      startStats(peer);
    } else if (data.candidate && pc && data.offerId === offerId) {
      await pc.addIceCandidate(data.candidate);
    }
  }

  /** Browsers block autoplay with sound without a click (e.g. when opening a room link): start muted then. */
  function play() {
    video.muted = false;
    video
      .play()
      .catch(() => {
        video.muted = true;
        return video.play().catch(() => {});
      })
      .finally(updateSound);
  }

  function unmute() {
    video.muted = false;
    video.play().catch(() => {});
    updateSound();
  }

  /** Persistent button instead of an overlay, so connection messages can't hide it. */
  function updateSound() {
    const hasAudio = Boolean(video.srcObject?.getAudioTracks().length);
    $('unmute-btn').hidden = !(hasAudio && video.muted);
  }

  function startStats(peer) {
    let last = null;
    statsTimer = setInterval(async () => {
      if (peer.connectionState !== 'connected') return;
      const report = await peer.getStats();
      report.forEach((s) => {
        if (s.type !== 'inbound-rtp' || s.kind !== 'video' || !s.frameWidth) return;
        const mbps = last && ((s.bytesReceived - last.bytes) * 8) / ((s.timestamp - last.time) * 1000);
        last = { bytes: s.bytesReceived, time: s.timestamp };
        const codec = report.get(s.codecId)?.mimeType?.split('/')[1] ?? '';
        const hasAudio = Boolean(video.srcObject?.getAudioTracks().length);
        $('stats').textContent = [
          `${s.frameWidth}×${s.frameHeight}`,
          `${Math.round(s.framesPerSecond ?? 0)} fps`,
          mbps != null && `${mbps.toFixed(1).replace('.', ',')} Mbps`,
          codec,
          hasAudio ? (video.muted ? 'som mudo' : 'com som') : 'transmissão sem som',
        ]
          .filter(Boolean)
          .join(' · ');
      });
    }, 1000);
  }

  function closePeer() {
    clearInterval(statsTimer);
    pc?.close();
    pc = null;
    video.srcObject = null;
    $('stats').textContent = '';
    updateSound();
  }

  function leave() {
    leaving = true;
    clearTimeout(retryTimer);
    channel?.close();
    closePeer();
    if (document.fullscreenElement) document.exitFullscreen();
    $('player').hidden = true;
    $('join-form').hidden = false;
  }

  function toggleFullscreen() {
    if (document.fullscreenElement) document.exitFullscreen();
    else $('player-video').requestFullscreen().catch(() => {});
  }

  $('join-form').addEventListener('submit', (e) => {
    e.preventDefault();
    const code = codeFromInput($('code-input').value);
    if (!code) {
      setStatus($('join-error'), 'Cole o código (6 letras/números, ex.: K7P-2QX) ou o link da sala.', 'error');
      return;
    }
    $('code-input').value = formatCode(code);
    setStatus($('join-error'), '');
    const name = $('name-input').value.trim();
    localStorage.setItem(NAME_KEY, name);
    target = { code, name };
    leaving = false;
    connectedOnce = false;
    $('join-form').hidden = true;
    $('player').hidden = false;
    overlay('Conectando…');
    open();
  });
  $('leave-btn').addEventListener('click', leave);
  $('fullscreen-btn').addEventListener('click', toggleFullscreen);
  video.addEventListener('dblclick', toggleFullscreen);
  $('volume').addEventListener('input', (e) => {
    video.volume = Number(e.target.value);
    if (video.volume > 0 && video.muted) unmute();
  });
  $('unmute-btn').addEventListener('click', unmute);
  video.addEventListener('click', () => video.muted && unmute());

  // Controls fade out after a moment without mouse movement (kept while sound needs a click).
  const playerBox = $('player-video');
  let idleTimer = null;
  const wake = () => {
    playerBox.classList.remove('idle');
    clearTimeout(idleTimer);
    idleTimer = setTimeout(() => $('unmute-btn').hidden && playerBox.classList.add('idle'), 2500);
  };
  playerBox.addEventListener('mousemove', wake);
  playerBox.addEventListener('mouseleave', () => $('unmute-btn').hidden && playerBox.classList.add('idle'));

  // Opening a room link on the website joins right away.
  const linkedCode = !IS_APP && codeFromInput(new URLSearchParams(location.search).get('sala') ?? '');
  if (linkedCode) {
    $('code-input').value = formatCode(linkedCode);
    $('join-form').requestSubmit();
  }
}
