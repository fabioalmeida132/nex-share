// The app's VPS address comes from TELASHARE_SERVER at build time (injected by src-tauri/src/main.rs).
// For tests it can be overridden without rebuilding: localStorage 'telashare:server'.
const APP_SERVER_URL = localStorage.getItem('telashare:server') || window.__TELASHARE_SERVER__;

/** Desktop app (Tauri) or the web page served by the TelaShare server itself. */
export const IS_APP =
  '__TAURI_INTERNALS__' in window || location.hostname === 'tauri.localhost' || location.protocol === 'tauri:';

// The web page talks to the server it came from; the app uses the configured VPS.
export const SERVER_URL = IS_APP
  ? APP_SERVER_URL
  : `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`;

/** Public watch page on the VPS, e.g. https://exemplo.com/?sala=K7P2QX */
export const roomLink = (code) => {
  const base = SERVER_URL.replace(/^ws/, 'http').replace(/\/ws$/, '/');
  return `${base}?sala=${code}`;
};
