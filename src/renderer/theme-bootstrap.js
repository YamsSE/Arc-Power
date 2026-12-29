// Pre-CSS theme bootstrap. Keep this deliberately self-contained: it runs
// before stylesheets under the renderer CSP and owns no persistence or IPC.
(() => {
  // keep in sync with DEFAULT_THEME (pure/theme.ts); enforced by test/theme-mirror.test.js
  const THEMES = ['classic', 'dark', 'midnight', 'light', 'red', 'yellow'];
  const value = new URLSearchParams(window.location.search).get('theme');
  document.documentElement.dataset.theme = THEMES.includes(value) ? value : 'classic';
})();
