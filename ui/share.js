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
  if (saved.pcAudio) $('pc-audio').value = saved.pcAudio;

  // Source values: "screen:<monitor index>" or "window:<HWND>".
  const source = () => {
    const [kind, id] = ($('screen').value || 'screen:0').split(':');
    return kind === 'window' ? { screen: 0, window: Number(id) } : { screen: Number(id), window: null };
  };

  const options = () => ({
    ...source(),
    quality: $('quality').value,
    fps: Number($('fps').value),
    pc_audio: $('pc-audio').value,
    mic: $('mic').value || null,
  });

  function saveSettings() {
    const o = options();
    localStorage.setItem(
      SETTINGS_KEY,
      JSON.stringify({ quality: o.quality, fps: o.fps, pcAudio: o.pc_audio, source: $('screen').value, mic: o.mic }),
    );
  }

  async function call(cmd, args) {
    try {
      await invoke(cmd, args);
    } catch (err) {
      setStatus(statusEl, String(err), 'error');
    }
  }

  const option = (value, text) => Object.assign(document.createElement('option'), { value, textContent: text });
  const short = (text, max = 60) => (text.length > max ? `${text.slice(0, max - 1)}…` : text);

  /** Monitors and open application windows in one list; keeps the current choice when possible. */
  async function loadSources() {
    const select = $('screen');
    const current = select.value || saved.source;
    let screens = [];
    let windows = [];
    try {
      screens = await invoke('share_screens');
    } catch (err) {
      setStatus(statusEl, String(err), 'error');
    }
    try {
      windows = await invoke('share_windows');
    } catch (err) {
      console.warn('[TelaShare] janelas:', err);
    }
    const monitors = Object.assign(document.createElement('optgroup'), { label: 'Monitores' });
    monitors.append(
      ...(screens.length ? screens : [{ index: 0, name: 'Tela principal', width: 0 }]).map((s) =>
        option(
          `screen:${s.index}`,
          [s.primary && s.width ? `${s.name} (principal)` : s.name, s.width && `${s.width}×${s.height}`].filter(Boolean).join(' · '),
        ),
      ),
    );
    const groups = [monitors];
    if (windows.length) {
      const apps = Object.assign(document.createElement('optgroup'), { label: 'Janelas' });
      apps.append(...windows.map((w) => option(`window:${w.id}`, short(w.exe ? `${w.title} · ${w.exe}` : w.title))));
      groups.push(apps);
    }
    select.replaceChildren(...groups);
    if (current && [...select.options].some((o) => o.value === current)) select.value = current;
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
    $('pc-audio').disabled = live;
    $('mic').disabled = live; // audio sources are fixed while live
    // "Only the shared app" needs a window; with a monitor it would mean all PC sound.
    const sharingWindow = $('screen').value.startsWith('window:');
    $('pc-audio').querySelector('option[value="app"]').disabled = !sharingWindow;
    if (!sharingWindow && $('pc-audio').value === 'app' && !live) $('pc-audio').value = 'no-discord';

    if (status) setStatus(statusEl, status.text, status.kind);
    else if (live) setStatus(statusEl, room ? 'Ao vivo' : 'Criando a transmissão…', room ? 'live' : '');
    else if (room) setStatus(statusEl, 'Pausado: quem está assistindo continua esperando.', 'warn');
    else setStatus(statusEl, '');

    const screenName = $('screen').selectedOptions[0]?.textContent ?? '';
    $('stage-info').textContent = live
      ? `Transmitindo: ${screenName}`
      : 'Escolha ao lado o monitor ou a janela e clique em “Compartilhar tela”.';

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
  $('pc-audio').addEventListener('change', saveSettings);
  // Switching the source while live restarts only the video (like Discord's "change screen").
  $('screen').addEventListener('change', () => {
    saveSettings();
    if (state.live) call('share_update', { options: options() });
    render();
  });
  $('refresh-sources').addEventListener('click', loadSources);
  $('mic').addEventListener('change', saveSettings);
  $('copy-code-btn').addEventListener('click', copy('copy-code-btn', 'code', () => formatCode(state.room.code)));
  $('copy-link-btn').addEventListener('click', copy('copy-link-btn', 'room-link', () => roomLink(state.room.code)));

  await tauri().event.listen('share-state', (event) => {
    state = event.payload;
    render();
  });
  render();
  await Promise.all([loadSources(), loadMics()]);
  state = await invoke('share_state').catch(() => state);
  render();
}
