(function () {
  'use strict';
  var root = document.documentElement;
  var burger = document.getElementById('burger');
  var sheet = document.getElementById('sheet');
  function setOpen(open) {
    sheet.hidden = !open;
    burger.setAttribute('aria-expanded', open ? 'true' : 'false');
  }
  burger.addEventListener('click', function () { setOpen(sheet.hidden); });
  document.addEventListener('keydown', function (e) {
    if (e.key === 'Escape' && !sheet.hidden) { setOpen(false); burger.focus(); }
  });
  sheet.addEventListener('click', function (e) { if (e.target.closest('a')) setOpen(false); });

  var THEMES = ['classic', 'midnight', 'light', 'red', 'yellow'];
  var THEME_LABELS = { classic: 'Arc Classic', midnight: 'Midnight', light: 'Arctic Light', red: 'Red', yellow: 'Yellow' };
  var SHOTS = {
    dashboard: { file: 'dashboard', alt: 'Arc Power 1.4.2 Dashboard in the {theme} theme: the Live Monitoring card with GPU art on the left, a four-metric rail with GPU utilization selected, and one large GPU utilization graph on the right.' },
    tuning: { file: 'tuning', alt: 'Arc Power 1.4.2 Tuning page in the {theme} theme: Core clock, VRAM clock, Power limit, Voltage offset and Temperature limit controls, with the Fan Curve and Arc Hibernation Fix cards below.' },
    profiles: { file: 'profiles', alt: 'Arc Power 1.4.2 Profiles page in the {theme} theme: the Start at boot card and the Profiles card with Balanced Daily active and Max Performance saved, with GPU badges and profile actions.' },
    overlay: { file: 'overlay', alt: 'Arc Power 1.4.2 Overlay page in the {theme} theme: the Overlay Editor with the Layouts card showing the Stock HUD layout, plus Shortcuts, HUD Behavior and Overlay Monitors cards.' }
  };
  var RESULT_PANEL = { alt: "The Auto Tune Result panel in the {theme} theme: a table with Setting, Before test, Tested and Safer step columns for the VF curve and VRAM clock, a “Safer step not re-tested” note, and Apply tested, Apply safer step and Reset to Defaults buttons." };
  var tabs = Array.prototype.slice.call(document.querySelectorAll('[role="tab"]'));
  var shot = document.getElementById('hero-shot');
  var panel = document.getElementById('hero-shot-panel');
  var resultPanel = document.getElementById('result-panel-shot');
  var currentTab = 0;
  var currentTheme = 'classic';
  panel.tabIndex = 0;
  function shotSrc(file, theme) { return 'assets/shots/' + theme + '-' + file + '.png?v=1.4.2'; }
  function renderShot() {
    var tab = tabs[currentTab];
    var data = SHOTS[tab.dataset.shot];
    shot.src = shotSrc(data.file, currentTheme);
    shot.alt = data.alt.replace('{theme}', THEME_LABELS[currentTheme]);
  }
  function select(i) {
    currentTab = i;
    tabs.forEach(function (t, j) {
      var on = j === i;
      t.setAttribute('aria-selected', on ? 'true' : 'false');
      t.tabIndex = on ? 0 : -1;
    });
    panel.setAttribute('aria-labelledby', tabs[i].id);
    renderShot();
  }
  tabs.forEach(function (tab, i) {
    tab.addEventListener('click', function () { select(i); });
    tab.addEventListener('keydown', function (e) {
      var next = -1;
      if (e.key === 'ArrowRight') next = (i + 1) % tabs.length;
      else if (e.key === 'ArrowLeft') next = (i - 1 + tabs.length) % tabs.length;
      else if (e.key === 'Home') next = 0;
      else if (e.key === 'End') next = tabs.length - 1;
      if (next < 0) return;
      e.preventDefault();
      select(next);
      tabs[next].focus();
    });
  });

  var sw = Array.prototype.slice.call(document.querySelectorAll('[data-set-theme]'));
  function applyTheme(name) {
    if (THEMES.indexOf(name) < 0) name = 'classic';
    currentTheme = name;
    if (name === 'classic') root.removeAttribute('data-theme'); else root.setAttribute('data-theme', name);
    sw.forEach(function (b) { b.setAttribute('aria-pressed', b.dataset.setTheme === name ? 'true' : 'false'); });
    renderShot();
    if (resultPanel) {
      resultPanel.src = 'assets/shots/' + currentTheme + '-result-panel.png?v=1.4.2';
      resultPanel.alt = RESULT_PANEL.alt.replace('{theme}', THEME_LABELS[currentTheme]);
    }
    try { localStorage.setItem('arcpower-theme-142', name); } catch (err) {}
  }
  sw.forEach(function (b) { b.addEventListener('click', function () { applyTheme(b.dataset.setTheme); }); });
  try {
    var saved = localStorage.getItem('arcpower-theme-142');
    if (saved) applyTheme(THEMES.indexOf(saved) < 0 ? 'classic' : saved);
  } catch (err) {}
})();
