const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const $ = (id) => document.getElementById(id);
const mode = window.__arcSetupMode === 'uninstall' ? 'uninstall' : 'install';
let busy = false;
let completed = false;
let handedOff = false;
let uninstallRefused = false;
let ready = false;
let rtssInstalled = false;
let installPathEdited = false;

function setError(message) {
  $('error').textContent = message;
  $('error').hidden = !message;
}
function close() {
  if (!busy) void invoke('setup_close').catch((error) => setError(String(error)));
}
function setBusy(value) {
  busy = value;
  document.body.dataset.state = value ? 'busy' : completed ? 'complete' : 'idle';
  $('actions').hidden = value;
  $('close-button').disabled = value;
  $('progress-area').hidden = !value;
}
function complete(detail) {
  completed = true;
  setBusy(false);
  $('install-form').hidden = true;
  $('status-card').hidden = false;
  $('status-title').textContent = 'Arc Power is ready';
  $('status-detail').textContent = detail;
  $('primary-button').textContent = 'CLOSE SETUP';
  $('cancel-button').hidden = true;
}
function allowHandoffPaint() {
  return new Promise((resolve) => {
    let frame;
    const done = () => {
      clearTimeout(timer);
      if (frame !== undefined) cancelAnimationFrame(frame);
      resolve();
    };
    // Two frames give the browser a paint between callbacks; the timeout
    // bounds the delay if the window is hidden or frames are throttled.
    const timer = setTimeout(done, 150);
    if (typeof requestAnimationFrame === 'function') {
      frame = requestAnimationFrame(() => { frame = requestAnimationFrame(done); });
    }
  });
}
async function run() {
  if (busy || !ready) return;
  if (completed || handedOff || uninstallRefused) { close(); return; }
  const path = $('install-directory').value.trim();
  if (mode === 'install' && !path) { setError('Choose an install folder.'); return; }
  setError('');
  $('install-form').hidden = true;
  $('progress-message').textContent = mode === 'install' ? 'Installing Arc Power...' : 'Removing Arc Power...';
  setBusy(true);
  try {
    if (mode === 'install') {
      const result = await invoke('setup_install', {
        path, desktop: $('desktop-shortcut').checked,
        launch: $('launch-after').checked,
        rtss: $('install-rtss').checked && !rtssInstalled,
      });
      complete(`Setup completed.${result && result.rtss ? ` ${result.rtss}` : ''}`);
    } else {
      await invoke('setup_uninstall');
      // The detached helper waits for this process to exit before deleting files.
      // A successful command acknowledges handoff, not completed removal.
      handedOff = true;
      $('progress-message').textContent = 'Removal is continuing after setup closes...';
      try {
        await allowHandoffPaint();
        await invoke('setup_close');
      } catch (error) {
        setBusy(false);
        $('primary-button').textContent = 'CLOSE';
        $('cancel-button').hidden = true;
        setError(`Removal was handed off, but setup could not close. Close this window to allow removal to continue. ${error}`);
      }
    }
  } catch (error) {
    setBusy(false);
    $('install-form').hidden = mode === 'uninstall';
    if (mode === 'uninstall') {
      uninstallRefused = true;
      $('primary-button').textContent = 'CLOSE';
      $('cancel-button').hidden = true;
    }
    setError(String(error));
  }
}

$('close-button').addEventListener('click', close);
$('cancel-button').addEventListener('click', close);
$('primary-button').addEventListener('click', () => void run());
$('install-directory').addEventListener('input', () => { installPathEdited = true; });
$('browse-button').addEventListener('click', async () => {
  if (busy || !ready) return;
  try {
    const chosen = await invoke('setup_pick_folder', { current: $('install-directory').value });
    if (chosen) $('install-directory').value = chosen;
  } catch (error) { setError(String(error)); }
});
document.querySelector('.titlebar').addEventListener('pointerdown', (event) => {
  if (event.button === 0 && !event.target.closest('button')) void invoke('setup_start_dragging').catch(() => {});
});
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape') { event.preventDefault(); close(); }
  if (event.key === 'Enter' && event.target.tagName === 'INPUT' && event.target.type === 'text') {
    event.preventDefault(); void run();
  }
});
if (mode === 'uninstall') {
  $('eyebrow').textContent = 'ARC POWER / UNINSTALL';
  $('headline').innerHTML = 'Clear the<br><span>runway.</span>';
  $('lede').textContent = 'Automatic removal is unavailable. This attempt will retain Arc Power files, Windows uninstall registration, profiles and recordings. Previous attempts may have changed them. Keep remaining items; do not run old removal scripts or delete folders. Contact Arc Power support for help identifying verified Arc Power files.';
  $('install-form').hidden = true;
  $('primary-button').textContent = 'CHECK REMOVAL';
  $('cancel-button').textContent = 'KEEP ARC POWER';
}
document.body.dataset.state = 'idle';
$('primary-button').disabled = true;
void invoke('setup_state').then((state) => {
  if (!installPathEdited) $('install-directory').value = state.currentDir || state.defaultDir || '';
  $('version-label').textContent = `VERSION ${state.version}`;
  rtssInstalled = !!state.rtssInstalled;
  if (rtssInstalled) {
    $('rtss-row').hidden = true;
    $('rtss-note').hidden = true;
    $('rtss-installed-note').hidden = false;
  }
  ready = true;
  $('primary-button').disabled = false;
}).catch((error) => setError(String(error)));
