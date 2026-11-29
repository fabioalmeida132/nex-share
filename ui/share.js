// Sharing UI. Capture, encoding and WebRTC sending run natively in the app (src-tauri/src/share);
// this page only shows the controls and the state the app reports.
import { $, formatCode, setStatus } from './common.js';
import { roomLink } from './config.js';

const SETTINGS_KEY = 'telashare:native-settings';
const SETTING_IDS = ['quality', 'fps'];

const tauri = () => window.__TAURI__;
const invoke = (cmd, args) => tauri().core.invoke(cmd, args);

export async function initShare() {
  const statusEl = $('share-status');
  let state = { room: null, live: false, viewers: [], stats: null, status: null };

  const saved = JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? '{}');
  for (const id of SETTING_IDS) if (saved[id]) $(id).value = saved[id];
  if (saved.audio !== undefined) $('audio').checked = saved.audio;

  const options = () => ({
    screen: Number($('screen').value),
    quality: $('quality').value,
    fps: Number($('fps').value),
    audio: $('audio').checked,
    mic: $('mic').value || null,
  });

  function saveSettings() {
    const o = options();
    localStorage.setItem(
      SETTINGS_KEY,
      JSON.stringify({ quality: o.quality, fps: o.fps, audio: o.audio, screen: o.screen, mic: o.mic }),
    );
  }

  async function call(cmd, args) {
    try {
      await invoke(cmd, args);
    } catch (err) {
      setStatus(statusEl, String(err), 'error');
    }
  }

  async function loadScreens() {
    try {
      const screens = await invoke('share_screens');
      $('screen').replaceChildren(
        ...screens.map((s) =>
          Object.assign(document.createElement('option'), {
            value: String(s.index),
            textContent: [s.name, s.width && `${s.width}×${s.height}`, s.primary && s.width && '(principal)']
              .filter(Boolean)
              .join(' · '),
          }),
        ),
      );
      if (saved.screen !== undefined && screens.some((s) => s.index === saved.screen)) $('screen').value = String(saved.screen);
    } catch (err) {
      $('screen').replaceChildren(Object.assign(document.createElement('option'), { value: '0', textContent: 'Tela principal' }));
      setStatus(statusEl, String(err), 'error');
    }
  }

  async function loadMics() {
    try {
      const mics = await invoke('share_mics');
      $('mic').replaceChildren(
        Object.assign(document.createElement('option'), { value: '', textContent: 'Nenhum' }),
        ...mics.map((m) =>
          Object.assign(document.createElement('option'), {
            value: m.id,
            textContent: m.default ? `${m.name} (padrão)` : m.name,
          }),
        ),
      );
      // Keep the last choice only if that microphone is still connected.
      if (saved.mic && mics.some((m) => m.id === saved.mic)) $('mic').value = saved.mic;
    } catch (err) {
      console.warn('[TelaShare] microfones:', err);
    }
  }

  function render() {
    const { room, live, viewers, stats, status } = state;
    $('share-btn').hidden = live;
    $('share-btn').textContent = room ? 'Voltar a compartilhar' : 'Compartilhar tela';
    $('stop-btn').hidden = !live;
    $('end-btn').hidden = !room;
    $('screen').disabled = live;
    $('audio').disabled = live;
    $('mic').disabled = live; // audio sources are fixed while live

    if (status) setStatus(statusEl, status.text, status.kind);
    else if (live) setStatus(statusEl, room ? 'Ao vivo' : 'Criando a transmissão…', room ? 'live' : '');
    else if (room) setStatus(statusEl, 'Pausado: quem está assistindo continua esperando.', 'warn');
    else setStatus(statusEl, '');

    const screenName = $('screen').selectedOptions[0]?.textContent ?? '';
    $('stage-info').textContent = live
      ? `Transmitindo: ${screenName}`
      : 'Escolha a tela ao lado e clique em “Compartilhar tela”.';

    $('send-stats').hidden = !live;
    $('send-stats').textContent = stats
      ? [
          stats.width && `${stats.width}×${stats.height}`,
          `${Math.round(stats.fps)} fps`,
          `${(stats.kbps / 1000).toFixed(1).replace('.', ',')} Mbps`,
          stats.encoder,
          stats.sound,
          stats.gpu_priority,
        ]
          .filter(Boolean)
          .join(' · ')
      : live
        ? 'Iniciando a captura…'
        : '';

    $('code-card').hidden = !room;
    $('code').textContent = room ? formatCode(room.code) : '…';
    $('room-link').textContent = room ? roomLink(room.code) : '…';
    $('copy-code-btn').disabled = $('copy-link-btn').disabled = !room;

    $('viewer-count').textContent = String(viewers.length);
    const list = $('viewers');
    if (!viewers.length) {
      list.replaceChildren(Object.assign(document.createElement('li'), { className: 'muted', textContent: 'Ninguém ainda.' }));
    } else {
      list.replaceChildren(
        ...viewers.map(({ name, state: s }) => {
          const label = !live ? 'aguardando' : s === 'connected' ? 'assistindo' : 'conectando';
          const li = document.createElement('li');
          li.append(
            Object.assign(document.createElement('span'), { textContent: name }),
            Object.assign(document.createElement('span'), { className: `pill ${label}`, textContent: label }),
          );
          return li;
        }),
      );
    }
  }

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

  $('share-btn').addEventListener('click', () => {
    saveSettings();
    call('share_start', { options: options() });
  });
  $('stop-btn').addEventListener('click', () => call('share_pause'));
  $('end-btn').addEventListener('click', () => call('share_end'));
  for (const id of SETTING_IDS) {
    $(id).addEventListener('change', () => {
      saveSettings();
      if (state.live) call('share_update', { options: options() });
    });
  }
  $('audio').addEventListener('change', saveSettings);
  $('screen').addEventListener('change', saveSettings);
  $('mic').addEventListener('change', saveSettings);
  $('copy-code-btn').addEventListener('click', copy('copy-code-btn', 'code', () => formatCode(state.room.code)));
  $('copy-link-btn').addEventListener('click', copy('copy-link-btn', 'room-link', () => roomLink(state.room.code)));

  await tauri().event.listen('share-state', (event) => {
    state = event.payload;
    render();
  });
  render();
  await Promise.all([loadScreens(), loadMics()]);
  state = await invoke('share_state').catch(() => state);
  render();
}
