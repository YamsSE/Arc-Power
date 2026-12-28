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

  var SHOTS = {
    dashboard: { src: 'assets/shots/dashboard.png?v=1.4.2', alt: 'Arc Power 1.4.2 Dashboard in the Arc Classic theme: the Live Monitoring card with GPU art on the left, a four-metric rail with GPU utilization selected, and one large GPU utilization graph on the right.' },
    temperature: { src: 'assets/shots/dashboard-temp.png?v=1.4.2', alt: 'Arc Power 1.4.2 Dashboard after choosing GPU temperature in the metric rail: the GPU temperature button is highlighted and the single graph shows GPU temperature.' },
    tuning: { src: 'assets/shots/tuning.png?v=1.4.2', alt: 'Arc Power 1.4.2 Tuning page: Core clock, VRAM clock, Power limit, Voltage offset and Temperature limit controls, with the Fan Curve and Arc Hibernation Fix cards below.' },
    overlay: { src: 'assets/shots/overlay.png?v=1.4.2', alt: 'Arc Power 1.4.2 Overlay page: the Overlay Editor with the Layouts card showing the Stock HUD layout, plus Shortcuts, HUD Behavior and Overlay Monitors cards.' }
  };
  var tabs = Array.prototype.slice.call(document.querySelectorAll('[role="tab"]'));
  var shot = document.getElementById('hero-shot');
  var panel = document.getElementById('hero-shot-panel');
  panel.tabIndex = 0;
  function select(i) {
    tabs.forEach(function (t, j) {
      var on = j === i;
      t.setAttribute('aria-selected', on ? 'true' : 'false');
      t.tabIndex = on ? 0 : -1;
    });
    var data = SHOTS[tabs[i].dataset.shot];
    shot.src = data.src;
    shot.alt = data.alt;
    panel.setAttribute('aria-labelledby', tabs[i].id);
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

  var THEMES = ['classic', 'midnight', 'light', 'red', 'yellow'];
  var sw = Array.prototype.slice.call(document.querySelectorAll('[data-set-theme]'));
  function applyTheme(name) {
    if (THEMES.indexOf(name) < 0) name = 'classic';
    if (name === 'classic') root.removeAttribute('data-theme'); else root.setAttribute('data-theme', name);
    sw.forEach(function (b) { b.setAttribute('aria-pressed', b.dataset.setTheme === name ? 'true' : 'false'); });
    try { localStorage.setItem('arcpower-theme-142', name); } catch (err) {}
  }
  sw.forEach(function (b) { b.addEventListener('click', function () { applyTheme(b.dataset.setTheme); }); });
  try { var saved = localStorage.getItem('arcpower-theme-142'); if (saved) applyTheme(THEMES.indexOf(saved) < 0 ? 'classic' : saved); } catch (err) {}
})();
