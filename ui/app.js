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

/** The splash plays its intro (≈2.3 s) and fades out; a click skips it. */
function runSplash() {
  const splash = $('splash');
  if (!IS_APP || !splash) return;
  const finish = (skipped) => {
    if (splash.classList.contains('done')) return;
    // Skipped early: bring the app in now instead of at the end of the intro.
    if (skipped) document.documentElement.classList.add('skip-splash');
    splash.classList.add('done');
    setTimeout(() => splash.remove(), 600);
  };
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
  setTimeout(() => finish(reduced), reduced ? 300 : 2350);
  splash.addEventListener('click', () => finish(true));
}
runSplash();

// Watching needs WebRTC in the page; sharing runs natively in the app and doesn't.
if (!('RTCPeerConnection' in window)) {
  warn(
    IS_APP
      ? 'O navegador interno deste sistema não tem WebRTC (comum no Linux): dá para transmitir, mas para assistir abra o link da sala no Chrome ou Firefox.'
      : 'Este navegador não suporta WebRTC. Use Chrome, Edge ou Firefox atualizados.',
  );
}

// Sharing is only available in the desktop app; the web page is watch-only.
if (IS_APP) {
  initShare().catch((err) => warn(`Não foi possível iniciar a transmissão nativa: ${err}`));
} else {
  $('tabs').hidden = true;
  show('watch');
}
initWatch();
