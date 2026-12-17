import type { RecordingNotification } from './types.ts';
import { api } from './ipc.ts';
import { isValidTheme } from './pure/theme.ts';

const root = document.getElementById('recording-toast') as HTMLElement | null;
const title = document.getElementById('recording-toast-title') as HTMLElement | null;
const message = document.getElementById('recording-toast-message') as HTMLElement | null;

// The host appends ?theme=<stored theme> when it creates the toast window;
// every known theme now has a palette block (classic/red/yellow included).
const theme = new URLSearchParams(window.location.search).get('theme');
if (isValidTheme(theme)) {
  document.documentElement.dataset.theme = theme;
}

api.onRecordingNotification((notification: RecordingNotification) => {
  if (!root || !title || !message) return;
  root.dataset.variant = notification.variant;
  title.textContent = notification.title;
  message.textContent = notification.message;
  root.hidden = false;
});
