import { $ } from './common.js';
import { IS_APP } from './config.js';
import { initShare } from './share.js';
import { initWatch } from './watch.js';

const tabs = { share: $('tab-share'), watch: $('tab-watch') };

function show(name) {
  for (const [key, tab] of Object.entries(tabs)) {
    const active = key === name;
    tab.setAttribute('aria-selected', String(active));
    $(`panel-${key}`).hidden = !active;
  }
}

function warn(text) {
  $('unsupported').textContent = text;
  $('unsupported').hidden = false;
}

for (const [key, tab] of Object.entries(tabs)) tab.addEventListener('click', () => show(key));

const hasWebRTC = 'RTCPeerConnection' in window;
const canCapture = Boolean(navigator.mediaDevices?.getDisplayMedia);

if (!hasWebRTC) {
  warn(
    IS_APP
      ? 'O navegador interno deste sistema não tem WebRTC (comum no Linux). Abra o link da sala em um navegador como Chrome ou Firefox para assistir.'
      : 'Este navegador não suporta WebRTC. Use Chrome, Edge ou Firefox atualizados.',
  );
}

// Sharing is only available in the desktop app; the web page is watch-only.
if (IS_APP) {
  initShare();
  if (hasWebRTC && !canCapture) warn('Este sistema não permite capturar a tela pelo app. Você ainda pode assistir.');
  $('share-btn').disabled = !hasWebRTC || !canCapture;
} else {
  $('tabs').hidden = true;
  show('watch');
}
initWatch();
