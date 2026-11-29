// Sharing UI. Capture, encoding and WebRTC sending run natively in the app (native/);
// this page only shows the controls and the state the app reports.
import { $, formatCode, setStatus } from './common.js';
import { roomLink } from './config.js';

const SETTINGS_KEY = 'nexshare:settings';

const tauri = () => window.__TAURI__;
const invoke = (cmd, args) => tauri().core.invoke(cmd, args);

const radio = (name) => document.querySelector(`input[name="${name}"]:checked`)?.value;
const setRadio = (name, value) => {
  const input = document.querySelector(`input[name="${name}"][value="${value}"]`);
  if (input) input.checked = true;
};
const option = (value, text) => Object.assign(document.createElement('option'), { value, textContent: text });
const short = (text, max = 56) => (text.length > max ? `${text.slice(0, max - 1)}…` : text);

export async function initShare() {
  const statusEl = $('share-status');
  let state = { room: null, live: false, viewers: [], stats: null, status: null };

  const saved = JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? '{}');
  let savedAudioUsed = false;
  if (saved.quality) $('quality').value = saved.quality;
  if (saved.fps) setRadio('fps', saved.fps);
  for (const key of ['position', 'shape', 'size']) if (saved.cam?.[key]) setRadio(`cam-${key}`, saved.cam[key]);

  // Source values: "screen:<monitor index>" or "window:<HWND>".
  const source = () => {
    const [kind, id] = ($('screen').value || 'screen:0').split(':');
    return kind === 'window' ? { screen: 0, window: Number(id) } : { screen: Number(id), window: null };
  };

  const webcam = () =>
    $('cam').value
      ? { device: $('cam').value, position: radio('cam-position'), shape: radio('cam-shape'), size: radio('cam-size') }
      : null;

  // PC sound: "app" (the shared window's app), "window:<HWND>" (another app), "all" or "none".
  const pcAudio = () => {
    const [kind, id] = $('pc-audio').value.split(':');
    return kind === 'window' ? { pc_audio: 'window', audio_window: Number(id) } : { pc_audio: kind, audio_window: null };
  };

  const options = () => ({
    ...source(),
    ...pcAudio(),
    quality: $('quality').value,
    fps: Number(radio('fps')),
    mic: $('mic').value || null,
    webcam: webcam(),
  });

  function saveSettings() {
    const o = options();
    const cam = o.webcam ?? { device: '', position: radio('cam-position'), shape: radio('cam-shape'), size: radio('cam-size') };
    localStorage.setItem(
      SETTINGS_KEY,
      JSON.stringify({ quality: o.quality, fps: o.fps, pcAudio: $('pc-audio').value, source: $('screen').value, mic: o.mic, cam }),
    );
  }

  async function call(cmd, args) {
    try {
      await invoke(cmd, args);
    } catch (err) {
      setStatus(statusEl, String(err), 'error');
    }
  }

  /** Monitors and open application windows in one list; keeps the current choice when possible. */
  async function loadSources() {
    const select = $('screen');
    const current = select.value || saved.source;
    const [screens, windows] = await Promise.all([
      invoke('share_screens').catch((err) => (setStatus(statusEl, String(err), 'error'), [])),
      invoke('share_windows').catch(() => []),
    ]);
    const monitors = Object.assign(document.createElement('optgroup'), { label: 'Monitores' });
    monitors.append(
      ...(screens.length ? screens : [{ index: 0, name: 'Tela principal', width: 0 }]).map((s) =>
        option(
          `screen:${s.index}`,
          [s.name, s.width && `${s.width}×${s.height}`, s.primary && s.width && 'principal'].filter(Boolean).join(' · '),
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
    fillAudioApps(windows);
    render();
  }

  /** "Som do PC" offers every open app, so its sound can go alone (no Discord, no echo). */
  function fillAudioApps(windows) {
    const select = $('pc-audio');
    const current = select.value === 'app' && saved.pcAudio && !savedAudioUsed ? saved.pcAudio : select.value;
    savedAudioUsed = true;
    const others = Object.assign(document.createElement('optgroup'), { label: 'Só o som de outro aplicativo' });
    others.append(...windows.map((w) => option(`window:${w.id}`, short(w.title, 44))));
    select.replaceChildren(
      option('app', 'Só o aplicativo compartilhado'),
      ...(windows.length ? [others] : []),
      option('all', 'Todo o som do PC'),
      option('none', 'Nenhum'),
    );
    if ([...select.options].some((o) => o.value === current)) select.value = current;
  }

  /** Fills a device list, keeping the saved choice only if that device is still there. */
  async function loadDevices(command, selectId, none, savedId, label = (d) => d.name) {
    try {
      const devices = await invoke(command);
      $(selectId).replaceChildren(option('', none), ...devices.map((d) => option(d.id, label(d))));
      if (savedId && devices.some((d) => d.id === savedId)) $(selectId).value = savedId;
    } catch (err) {
      console.warn(`[NexShare] ${command}:`, err);
    }
  }

  function renderPreview() {
    const cam = webcam();
    $('cam-options').hidden = !cam;
    const preview = $('preview-cam');
    preview.hidden = !cam;
    if (cam) Object.assign(preview.dataset, { position: cam.position, shape: cam.shape, size: cam.size });
  }

  function render() {
    const { room, live, viewers, stats, status } = state;
    $('panel-share').classList.toggle('is-live', live);
    $('live-badge').hidden = !live;
    $('share-btn').hidden = live;
    $('share-btn').querySelector('.btn-label').textContent = room ? 'Voltar a transmitir' : 'Compartilhar tela';
    $('stop-btn').hidden = !live;
    $('end-btn').hidden = !room;
    // Audio sources are fixed while live; source, quality and webcam can change on the fly.
    $('pc-audio').disabled = live;
    $('mic').disabled = live;
    // "Only the shared app" needs a window; with a monitor, pick an app or all the sound.
    const sharingWindow = $('screen').value.startsWith('window:');
    $('pc-audio').querySelector('option[value="app"]').disabled = !sharingWindow;
    if (!sharingWindow && $('pc-audio').value === 'app' && !live) $('pc-audio').value = 'all';
    $('audio-hint').hidden = $('pc-audio').value !== 'all';

    if (status) setStatus(statusEl, status.text, status.kind);
    else if (live && !room) setStatus(statusEl, 'Criando a sala…');
    else if (!live && room) setStatus(statusEl, 'Pausado. Quem está assistindo continua na sala esperando você voltar.', 'warn');
    else setStatus(statusEl, '');

    const sourceName = ($('screen').selectedOptions[0]?.textContent ?? '').split(' · ')[0];
    $('stage-kicker').textContent = live ? 'Transmitindo agora' : room ? 'Transmissão pausada' : 'Pronto para transmitir';
    $('stage-info').textContent = live
      ? sourceName
      : room
        ? 'Volte quando quiser, o código continua valendo.'
        : 'Escolha o que mostrar e clique em Compartilhar tela.';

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
          .join('  ·  ')
      : 'Iniciando a captura…';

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
    renderPreview();
  }

  const copy = (buttonId, nodeId, text) => async () => {
    const label = $(buttonId).querySelector('.btn-label');
    const original = label.textContent;
    try {
      await navigator.clipboard.writeText(text());
      label.textContent = 'Copiado';
    } catch {
      getSelection().selectAllChildren($(nodeId));
      label.textContent = 'Use Ctrl+C';
    }
    setTimeout(() => (label.textContent = original), 1500);
  };

  /** Settings that apply live: saved, and while sharing the video restarts with them. */
  const applyLive = () => {
    saveSettings();
    if (state.live) call('share_update', { options: options() });
    render();
  };

  $('share-btn').addEventListener('click', () => {
    saveSettings();
    call('share_start', { options: options() });
  });
  $('stop-btn').addEventListener('click', () => call('share_pause'));
  $('end-btn').addEventListener('click', () => call('share_end'));
  $('screen').addEventListener('change', applyLive);
  $('quality').addEventListener('change', applyLive);
  $('cam').addEventListener('change', applyLive);
  for (const name of ['fps', 'cam-position', 'cam-shape', 'cam-size']) {
    for (const input of document.querySelectorAll(`input[name="${name}"]`)) input.addEventListener('change', applyLive);
  }
  $('pc-audio').addEventListener('change', () => {
    saveSettings();
    render();
  });
  $('mic').addEventListener('change', saveSettings);
  $('refresh-sources').addEventListener('click', loadSources);
  $('copy-code-btn').addEventListener('click', copy('copy-code-btn', 'code', () => formatCode(state.room.code)));
  $('copy-link-btn').addEventListener('click', copy('copy-link-btn', 'room-link', () => roomLink(state.room.code)));

  await tauri().event.listen('share-state', (event) => {
    state = event.payload;
    render();
  });
  render();
  await Promise.all([
    loadSources(),
    loadDevices('share_mics', 'mic', 'Nenhum', saved.mic, (m) => (m.default ? `${m.name} (padrão)` : m.name)),
    loadDevices('share_webcams', 'cam', 'Nenhuma', saved.cam?.device),
  ]);
  state = await invoke('share_state').catch(() => state);
  render();
}
