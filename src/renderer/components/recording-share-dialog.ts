import { el, clear } from '../dom.ts';
import { toast } from './toast.ts';
import { modalRootEl } from './modal-dialog.ts';
import { buildRecordingPlayerTransport } from './recording-player-transport.ts';

type RecordingShareDialogOptions = {
  fileName: string;
  previewUrl?: string | null;
  loading?: boolean;
  onCopy: () => Promise<unknown>;
  onOpenFolder: () => Promise<unknown>;
};

export type RecordingShareDialogHandle = {
  setProgress: (progress: number, state?: 'queued' | 'running') => void;
  setReady: (previewUrl: string | null, fileName?: string) => void;
  setError: (message: string) => void;
};

function renderClipPreview(previewUrl: string | null | undefined): HTMLElement {
  if (!previewUrl) return el('div', { class: 'recording-share-preview-empty', text: 'Preview is available after opening the clip.' });
  return buildRecordingPlayerTransport({
    src: previewUrl,
    stageClassName: 'recording-share-preview-player',
    videoClassName: 'recording-share-preview-video',
    seekClassName: 'recording-player-seek recording-share-preview-seek',
    seekAriaLabel: 'Seek clip preview',
    timeClassName: 'recording-player-time recording-share-preview-time',
    volumeClassName: 'recording-player-volume recording-share-preview-volume',
    volumeAriaLabel: 'Preview volume',
    iconButtonClassName: 'recording-share-player-icon-button',
    speedPopoverClassName: 'recording-player-speed-popover recording-share-preview-speed-popover',
    speedPopoverAriaLabel: 'Preview playback speed',
    overlayClassName: 'recording-player-overlay recording-share-player-overlay',
    controlsClassName: 'recording-player-controls recording-share-player-controls',
  }).stage;
}

/** Local clip actions styled like the capture workflow: preview, name, then
 * copy the finished file or reveal its containing folder. No upload occurs. */
export function showRecordingShareDialog(options: RecordingShareDialogOptions): RecordingShareDialogHandle {
  const root = modalRootEl();
  clear(root);
  let actionBusy = false;
  let isLoading = options.loading === true;
  let currentFileName = options.fileName;
  const close = () => clear(root);
  const closeButton = el('button', {
    class: 'recording-share-close',
    type: 'button',
    'aria-label': 'Close clip actions',
    title: 'Close',
    text: '×',
    onClick: close,
  });
  const copyButton = el('button', { class: 'btn btn-primary recording-share-copy', type: 'button' }, [
    el('span', { class: 'recording-share-action-icon recording-share-action-icon-copy', 'aria-hidden': 'true' }),
    el('span', { text: 'Copy to Clipboard' }),
  ]) as HTMLButtonElement;
  const folderButton = el('button', { class: 'btn btn-secondary recording-share-folder', type: 'button' }, [
    el('span', { class: 'recording-share-action-icon recording-share-action-icon-folder', 'aria-hidden': 'true' }),
    el('span', { text: 'Open Folder' }),
  ]) as HTMLButtonElement;
  const titleNode = el('div', {
    class: 'recording-share-title-value',
    text: currentFileName.replace(/\.[^.]+$/, ''),
    'aria-label': 'Clip title',
  });
  const previewSlot = el('div', { class: 'recording-share-preview' });
  const progressBar = el('progress', { class: 'recording-share-export-progress', max: 100, value: 0, 'aria-label': 'Clip export progress' }) as HTMLProgressElement;
  const progressLabel = el('span', { class: 'recording-share-export-progress-label', text: 'Preparing export...' });
  const loadingState = el('div', { class: 'recording-share-loading', role: 'status', 'aria-live': 'polite' }, [
    el('span', { class: 'recording-share-spinner', 'aria-hidden': 'true' }),
    el('strong', { text: 'Creating your clip' }),
    progressBar,
    progressLabel,
  ]);
  const renderPreview = (previewUrl: string | null | undefined) => {
    clear(previewSlot);
    previewSlot.append(isLoading ? loadingState : renderClipPreview(previewUrl));
  };
  const setBusy = (value: boolean) => {
    actionBusy = value;
    copyButton.disabled = value;
    folderButton.disabled = value;
    closeButton.disabled = value;
  };
  const runAction = async (action: 'copy' | 'folder') => {
    if (actionBusy || isLoading) return;
    setBusy(true);
    try {
      if (action === 'copy') {
        await options.onCopy();
        toast('success', 'Clip copied', `${currentFileName} is ready to paste.`);
      } else {
        await options.onOpenFolder();
      }
      close();
    } catch (error) {
      setBusy(false);
      toast('error', action === 'copy' ? 'Copy clip' : 'Open clip folder', error instanceof Error ? error.message : String(error));
    }
  };
  copyButton.addEventListener('click', () => { void runAction('copy'); });
  folderButton.addEventListener('click', () => { void runAction('folder'); });
  const handle: RecordingShareDialogHandle = {
    setProgress: (value, state = 'running') => {
      const percent = Math.max(0, Math.min(100, Number.isFinite(value) ? Math.round(value) : 0));
      progressBar.value = percent;
      progressLabel.textContent = state === 'queued' ? 'Waiting for the export worker...' : `Creating clip · ${percent}%`;
    },
    setReady: (previewUrl, fileName) => {
      isLoading = false;
      if (fileName) currentFileName = fileName;
      titleNode.textContent = currentFileName.replace(/\.[^.]+$/, '');
      copyButton.disabled = false;
      folderButton.disabled = false;
      renderPreview(previewUrl);
    },
    setError: (message) => {
      isLoading = false;
      copyButton.disabled = true;
      folderButton.disabled = true;
      clear(previewSlot);
      previewSlot.append(el('div', { class: 'recording-share-loading recording-share-loading-error', role: 'alert' }, [
        el('strong', { text: 'Clip creation failed' }),
        el('span', { text: message }),
      ]));
    },
  };
  // The backdrop is intentionally inert. Closing a clip action dialog should
  // be an explicit decision through its dedicated X button, especially while
  // the encoder is still creating the file.
  root.append(el('div', { class: 'modal-overlay recording-share-overlay' }, [
    el('div', { class: 'modal recording-share-modal', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'recording-share-title' }, [
      el('div', { class: 'recording-share-heading' }, [
        el('h2', { class: 'modal-title', id: 'recording-share-title', text: 'Share clip' }),
        closeButton,
      ]),
      previewSlot,
      el('div', { class: 'recording-share-title-row' }, [
        el('div', { class: 'recording-share-field' }, [el('span', { text: 'Clip name' }), titleNode]),
      ]),
      el('div', { class: 'recording-share-actions' }, [folderButton, copyButton]),
    ]),
  ]));
  renderPreview(options.previewUrl);
  if (isLoading) {
    copyButton.disabled = true;
    folderButton.disabled = true;
    closeButton.focus();
  } else copyButton.focus();
  return handle;
}
