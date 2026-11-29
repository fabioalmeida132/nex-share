// Runs before first paint: marks the desktop app so the splash only shows there
// (the website is watch-only and opens straight into the player).
if ('__TAURI_INTERNALS__' in window) document.documentElement.classList.add('is-app');
