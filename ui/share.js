import { $, connect, formatCode, setStatus } from './common.js';
import { SERVER_URL, roomLink } from './config.js';

const QUALITIES = {
  720: { width: 1280, height: 720, bitrate: 2_500_000 },
  1080: { width: 1920, height: 1080, bitrate: 5_000_000 },
  1440: { width: 2560, height: 1440, bitrate: 8_000_000 },
  source: { width: 3840, height: 2160, bitrate: 12_000_000 },
};
const SETTINGS_KEY = 'telashare:settings';
const SETTING_IDS = ['quality', 'fps', 'mode', 'codec'];

/** Puts `mime` first in the codec list so the negotiation picks it when both sides support it. */
function preferCodec(transceiver, mime) {
  if (mime === 'auto' || !transceiver.setCodecPreferences) return;
  const same = (c) => c.mimeType.toLowerCase() === mime.toLowerCase();
  for (const api of [RTCRtpSender, RTCRtpReceiver]) {
    const codecs = api.getCapabilities?.('video')?.codecs ?? [];
    if (!codecs.some(same)) continue;
    try {
      transceiver.setCodecPreferences([...codecs.filter(same), ...codecs.filter((c) => !same(c))]);
      return;
    } catch {
      // Some engines only accept one of the two capability lists; try the other.
    }
  }
}

/**
 * Chromium starts every call at ~300 kbps and takes ~15 s to ramp up to HD. This hint makes the
 * video start close to the chosen quality; other engines ignore it.
 */
function withStartBitrate(sdp, kbps) {
  let inVideo = false;
  return sdp
    .split('\r\n')
    .map((line) => {
      if (line.startsWith('m=')) inVideo = line.startsWith('m=video');
      if (!inVideo || !line.startsWith('a=fmtp:') || line.includes('x-google-start-bitrate')) return line;
      return `${line};x-google-start-bitrate=${kbps}`;
    })
    .join('\r\n');
}

export function initShare() {
  const viewers = new Map(); // id -> { name, pc, offerId }
  const statusEl = $('share-status');
  let channel = null;
  let room = null; // { code, secret } while the room exists on the server
  let iceServers = [];
  let stream = null;
  let offerSeq = 0;

  const saved = JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? '{}');
  for (const id of SETTING_IDS) if (saved[id]) $(id).value = saved[id];
  $('audio').checked = Boolean(saved.audio);

  const settings = () => ({
    ...QUALITIES[$('quality').value],
    fps: Number($('fps').value),
    mode: $('mode').value,
    codec: $('codec').value,
    audio: $('audio').checked,
  });

  function saveSettings() {
    const values = Object.fromEntries(SETTING_IDS.map((id) => [id, $(id).value]));
    localStorage.setItem(SETTINGS_KEY, JSON.stringify({ ...values, audio: $('audio').checked }));
  }

  /** Creates the room on first use; after a dropped connection reattaches with the room secret. */
  function openChannel() {
    let welcomed = false;
    channel = connect(SERVER_URL, { type: 'host', ...room }, {
      onMessage: (msg) => {
        if (msg.type === 'welcome') welcomed = true;
        return handle(msg);
      },
      onClose: () => {
        if (!channel) return; // closed on purpose
        if (!welcomed && !room) {
          channel = null;
          stopSharing();
          setStatus(statusEl, 'Não foi possível conectar ao servidor. Verifique sua internet.', 'error');
          return;
        }
        setStatus(statusEl, 'Reconectando ao servidor…', 'warn');
        setTimeout(() => channel && openChannel(), 2000);
      },
    });
  }

  async function handle(msg) {
    switch (msg.type) {
      case 'welcome':
        room = { code: msg.code, secret: msg.secret };
        iceServers = msg.iceServers ?? [];
        {
          // After a signaling reconnect the video keeps flowing peer to peer: keep healthy
          // connections and only (re)offer to viewers without one.
          const listed = new Set(msg.viewers.map((v) => v.id));
          for (const [id, v] of viewers) {
            if (!listed.has(id)) {
              v.pc?.close();
              viewers.delete(id);
            }
          }
          for (const v of msg.viewers) {
            if (!viewers.has(v.id)) viewers.set(v.id, { name: v.name, pc: null, offerId: 0 });
          }
          render();
          const needOffer = [...viewers].filter(([, v]) => v.pc?.connectionState !== 'connected');
          if (stream) await Promise.all(needOffer.map(([id]) => offerTo(id)));
        }
        break;
      case 'viewer-joined':
        viewers.set(msg.id, { name: msg.name, pc: null, offerId: 0 });
        render();
        if (stream) await offerTo(msg.id);
        break;
      case 'viewer-left':
        viewers.get(msg.id)?.pc?.close();
        viewers.delete(msg.id);
        render();
        break;
      case 'signal':
        await onSignal(viewers.get(msg.from), msg.data ?? {});
        break;
      case 'ended':
        closeRoom({ notifyServer: false }); // the server already closed it (or gave it to another window)
        setStatus(statusEl, msg.reason, 'error');
        break;
    }
  }

  async function onSignal(viewer, data) {
    const pc = viewer?.pc;
    if (!pc || data.offerId !== viewer.offerId) return; // reply to an offer we already replaced
    if (data.description?.type === 'answer' && pc.signalingState === 'have-local-offer') {
      const startKbps = Math.round((settings().bitrate * 0.6) / 1000);
      await pc.setRemoteDescription({ type: 'answer', sdp: withStartBitrate(data.description.sdp, startKbps) });
      await tuneSender(pc);
    } else if (data.candidate) {
      await pc.addIceCandidate(data.candidate);
    }
  }

  async function offerTo(id) {
    const viewer = viewers.get(id);
    if (!viewer || !stream) return;
    viewer.pc?.close();
    const pc = new RTCPeerConnection({ iceServers });
    const offerId = ++offerSeq;
    Object.assign(viewer, { pc, offerId });
    const s = settings();
    for (const track of stream.getTracks()) {
      const isVideo = track.kind === 'video';
      const transceiver = pc.addTransceiver(track, {
        direction: 'sendonly',
        streams: [stream],
        ...(isVideo && { sendEncodings: [{ maxBitrate: s.bitrate, maxFramerate: s.fps }] }),
      });
      if (isVideo) preferCodec(transceiver, s.codec);
    }
    pc.onicecandidate = (e) =>
      e.candidate && channel?.send({ type: 'signal', to: id, data: { candidate: e.candidate.toJSON(), offerId } });
    pc.onconnectionstatechange = render;
    await pc.setLocalDescription();
    channel?.send({ type: 'signal', to: id, data: { description: pc.localDescription.toJSON(), offerId } });
    render();
  }

  /** Applies bitrate, frame rate and what to sacrifice under congestion (resolution vs. smoothness). */
  async function tuneSender(pc) {
    const s = settings();
    const sender = pc.getSenders().find((x) => x.track?.kind === 'video');
    if (!sender) return;
    const params = sender.getParameters();
    if (!params.encodings?.length) return;
    params.encodings[0].maxBitrate = s.bitrate;
    params.encodings[0].maxFramerate = s.fps;
    params.degradationPreference = s.mode === 'motion' ? 'maintain-framerate' : 'maintain-resolution';
    try {
      await sender.setParameters(params);
    } catch {
      delete params.degradationPreference; // not supported by every engine
      await sender.setParameters(params).catch((err) => console.warn('[TelaShare]', err));
    }
  }

  async function startSharing() {
    const s = settings();
    saveSettings();
    if (!navigator.mediaDevices?.getDisplayMedia) {
      setStatus(statusEl, 'Captura de tela indisponível nesta janela.', 'error');
      return;
    }
    try {
      stream = await navigator.mediaDevices.getDisplayMedia({
        video: { width: { max: s.width }, height: { max: s.height }, frameRate: { ideal: s.fps, max: s.fps } },
        audio: s.audio,
        systemAudio: s.audio ? 'include' : 'exclude',
        selfBrowserSurface: 'exclude',
        surfaceSwitching: 'include',
      });
    } catch (err) {
      if (err.name !== 'NotAllowedError') setStatus(statusEl, `Não foi possível capturar a tela: ${err.message}`, 'error');
      return;
    }
    const [video] = stream.getVideoTracks();
    video.contentHint = s.mode === 'motion' ? 'motion' : 'detail';
    video.addEventListener('ended', stopSharing);
    $('preview').srcObject = stream;
    setStatus(statusEl, '');
    if (channel) await Promise.all([...viewers.keys()].map(offerTo));
    else openChannel();
    render();
  }

  /** Pauses: viewers stay connected to the room and resume when sharing starts again. */
  function stopSharing() {
    if (!stream) return;
    for (const track of stream.getTracks()) track.stop();
    stream = null;
    $('preview').srcObject = null;
    for (const [id, viewer] of viewers) {
      viewer.pc?.close();
      viewer.pc = null;
      channel?.send({ type: 'signal', to: id, data: { stop: true } });
    }
    render();
  }

  /** Ends the room: the code stops working and the next share gets a new one. */
  function closeRoom({ notifyServer = true } = {}) {
    stopSharing();
    if (notifyServer) channel?.send({ type: 'end' });
    const old = channel;
    channel = null;
    old?.close();
    room = null;
    for (const v of viewers.values()) v.pc?.close();
    viewers.clear();
    render();
  }

  async function applyLive() {
    saveSettings();
    if (!stream) return;
    const s = settings();
    const [video] = stream.getVideoTracks();
    video.contentHint = s.mode === 'motion' ? 'motion' : 'detail';
    await video
      .applyConstraints({ width: { max: s.width }, height: { max: s.height }, frameRate: { max: s.fps } })
      .catch((err) => console.warn('[TelaShare]', err));
    await Promise.all([...viewers.values()].filter((v) => v.pc).map((v) => tuneSender(v.pc)));
  }

  function render() {
    const live = Boolean(stream);
    $('share-btn').hidden = live;
    $('share-btn').textContent = room ? 'Voltar a compartilhar' : 'Compartilhar tela';
    $('stop-btn').hidden = !live;
    $('end-btn').hidden = !room;
    $('codec').disabled = live; // changing codec needs a new negotiation
    $('audio').disabled = live;
    $('preview-empty').hidden = live;
    if (live) setStatus(statusEl, room ? 'Ao vivo' : 'Criando a transmissão…', room ? 'live' : '');
    else if (room) setStatus(statusEl, 'Pausado: quem está assistindo continua esperando.', 'warn');

    $('code-card').hidden = !(live || room);
    $('code').textContent = room ? formatCode(room.code) : '…';
    $('room-link').textContent = room ? roomLink(room.code) : '…';
    $('copy-code-btn').disabled = $('copy-link-btn').disabled = !room;
    renderViewers();
  }

  function renderViewers() {
    const list = $('viewers');
    $('viewer-count').textContent = String(viewers.size);
    if (!viewers.size) {
      list.replaceChildren(Object.assign(document.createElement('li'), { className: 'muted', textContent: 'Ninguém ainda.' }));
      return;
    }
    list.replaceChildren(
      ...[...viewers.values()].map(({ name, pc }) => {
        const state = !stream ? 'aguardando' : pc?.connectionState === 'connected' ? 'assistindo' : 'conectando';
        const li = document.createElement('li');
        li.append(
          Object.assign(document.createElement('span'), { textContent: name }),
          Object.assign(document.createElement('span'), { className: `pill ${state}`, textContent: state }),
        );
        return li;
      }),
    );
  }

  $('share-btn').addEventListener('click', startSharing);
  $('stop-btn').addEventListener('click', stopSharing);
  $('end-btn').addEventListener('click', () => {
    closeRoom();
    setStatus(statusEl, 'Transmissão encerrada. O código antigo não funciona mais.');
  });
  for (const id of ['quality', 'fps', 'mode']) $(id).addEventListener('change', applyLive);
  for (const id of ['codec', 'audio']) $(id).addEventListener('change', saveSettings);
  const copy = (buttonId, nodeId, text) => async () => {
    const button = $(buttonId);
    const label = button.textContent;
    try {
      await navigator.clipboard.writeText(text());
      button.textContent = 'Copiado!';
    } catch {
      getSelection().selectAllChildren($(nodeId));
      button.textContent = 'Use Ctrl+C';
    }
    setTimeout(() => (button.textContent = label), 1500);
  };
  $('copy-code-btn').addEventListener('click', copy('copy-code-btn', 'code', () => formatCode(room.code)));
  $('copy-link-btn').addEventListener('click', copy('copy-link-btn', 'room-link', () => roomLink(room.code)));

  render();
}
