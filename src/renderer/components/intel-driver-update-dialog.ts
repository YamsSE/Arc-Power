import { el } from '../dom.ts';
import { modalRootEl, showConfirmModal } from './modal-dialog.ts';
import type { IntelDriverKind, IntelDriverRelease } from '../pure/intel-driver-updates.ts';
import { api } from '../ipc.ts';
import { formatDriverSize } from '../pure/driver.ts';
import { renderIntelDriverChangelog } from './intel-driver-changelog.ts';
import {
  cancelDriverDownload,
  getDriverDownload,
  isDriverDownloadActive,
  isDriverDownloadReady,
  markDriverDownloadInstalled,
  startDriverDownload,
  subscribeDriverDownloads,
  type DriverDownloadState,
} from '../driver-downloads.ts';

export function confirmIntelDriverInstall(): Promise<boolean> {
  // Shell extracted to showConfirmModal; the MutationObserver settle is
  // preserved via settleOnRemoval (observer on root childList watching
  // removal of THIS overlay node, settling false) - replacing root
  // children (e.g. opening the update dialog) resolves false promptly.
  // The dashboard transition state machine above this shell is unchanged.
  return showConfirmModal({
    title: 'Install Intel Driver?',
    titleId: 'intel-driver-install-confirm-title',
    body: 'The Intel interactive installer will open. Arc Power will close after it launches.',
    bodyId: 'intel-driver-install-confirm-description',
    describedById: 'intel-driver-install-confirm-description',
    confirmLabel: 'Install Driver',
    confirmClass: 'btn btn-primary',
    cancelClass: 'btn',
    modalClass: 'intel-driver-dialog',
    actionsClass: 'intel-driver-dialog-actions',
    settleOnRemoval: true,
  });
}

function downloadErrorMessage(error: unknown): string {
  if (error instanceof Error && error.message.trim()) return error.message.trim();
  if (typeof error === 'string' && error.trim()) return error.trim();
  return 'The Intel driver download failed. Try again.';
}

export function showIntelDriverUpdateDialog(
  kind: IntelDriverKind,
  installed: string,
  release: IntelDriverRelease,
  initiallyDownloaded = false,
  onDownloaded: () => void = () => undefined,
): void {
  const root = modalRootEl();
  root.replaceChildren();
  let closed = false;
  let downloading = false;
  let downloaded = initiallyDownloaded;
  let notifiedDownloaded = initiallyDownloaded;
  let unsubscribe: (() => void) | null = null;
  const status = el('p', { class: 'modal-text intel-driver-dialog-status', role: 'status', 'aria-live': 'polite' });
  const actions = el('div', { class: 'modal-actions intel-driver-dialog-actions' });
  const downloadPanel = el('section', { class: 'intel-driver-tab-panel', id: 'intel-driver-download-panel', role: 'tabpanel', 'aria-labelledby': 'intel-driver-download-tab' });
  const changelogPanel = el('section', { class: 'intel-driver-tab-panel', id: 'intel-driver-changelog-panel', role: 'tabpanel', 'aria-labelledby': 'intel-driver-changelog-tab', hidden: true });
  const progressBar = el('progress', { class: 'intel-driver-progress', max: 100, value: 0, 'aria-label': 'Driver download progress' }) as HTMLProgressElement;
  const progressLabel = el('span', { class: 'intel-driver-progress-label', text: '0%' });
  const license = el('input', { type: 'checkbox', class: 'intel-driver-license-checkbox', 'aria-label': "I accept Intel's Software License Agreement" }) as HTMLInputElement;
  const stopListening = () => {
    unsubscribe?.();
    unsubscribe = null;
  };
  const closeDialog = () => {
    if (closed) return;
    closed = true;
    stopListening();
    root.replaceChildren();
  };
  const setButtonsDisabled = (disabled: boolean) => {
    for (const child of actions.children) {
      if ('disabled' in child) (child as HTMLButtonElement).disabled = disabled;
    }
  };
  const install = async () => {
    status.textContent = "Launching Intel's interactive installer...";
    setButtonsDisabled(true);
    try {
      await api.intelDriverInstall(kind, release.version);
      markDriverDownloadInstalled(kind, release.version);
      closeDialog();
    } catch {
      status.textContent = 'Could not launch the Intel driver installer. Try again.';
      setButtonsDisabled(false);
    }
  };
  const renderReadyActions = () => {
    const later = el('button', { class: 'btn', type: 'button', text: 'Install Later', onClick: closeDialog });
    const now = el('button', { class: 'btn btn-primary', type: 'button', text: 'Install Now', onClick: () => install() });
    actions.replaceChildren(later, now);
    later.focus();
  };
  const download = el('button', {
    class: 'btn btn-primary', type: 'button', text: 'Download', disabled: true,
    onClick: () => beginDownload(),
  }) as HTMLButtonElement;
  const cancel = el('button', { class: 'btn', type: 'button', text: 'Cancel', onClick: closeDialog });
  const continueBackground = el('button', { class: 'btn', type: 'button', text: 'Continue in background', onClick: closeDialog });
  const cancelDownload = el('button', {
    class: 'btn', type: 'button', text: 'Cancel download',
    onClick: () => cancelActiveDownload(),
  });
  const syncDownloadEnabled = () => {
    download.disabled = !license.checked || downloaded || downloading;
  };
  const renderIdleActions = () => {
    actions.replaceChildren(cancel, download);
    syncDownloadEnabled();
  };
  const renderActiveActions = () => {
    actions.replaceChildren(continueBackground, cancelDownload);
    continueBackground.focus();
  };
  const renderProgress = (state: DriverDownloadState) => {
    const percent = Math.max(0, Math.min(100, Math.round(Number.isFinite(state.percent) ? state.percent : 0)));
    progressBar.value = percent;
    progressLabel.textContent = `${percent}%`;
    if (state.status === 'preparing' && !(state.totalBytes > 0)) status.textContent = 'Starting driver download...';
    else status.textContent = `Downloading Intel driver... ${percent}%`;
  };
  const syncFromState = (state: DriverDownloadState | null | undefined) => {
    if (closed || !state || state.version !== release.version) return;
    switch (state.status) {
      case 'preparing':
      case 'downloading': {
        if (downloaded) return;
        const entering = !downloading;
        downloading = true;
        license.checked = true;
        license.disabled = true;
        if (entering) renderActiveActions();
        renderProgress(state);
        return;
      }
      case 'ready': {
        if (downloaded) return;
        downloading = false;
        downloaded = true;
        license.checked = true;
        license.disabled = true;
        status.textContent = 'Driver download verified and ready to install.';
        renderReadyActions();
        if (!notifiedDownloaded) {
          notifiedDownloaded = true;
          onDownloaded();
        }
        return;
      }
      case 'error': {
        if (downloaded) return;
        downloading = false;
        license.disabled = false;
        status.textContent = state.error || 'The Intel driver download failed. Try again.';
        renderIdleActions();
        return;
      }
      case 'cancelled': {
        if (downloaded || !downloading) return;
        downloading = false;
        license.disabled = false;
        status.textContent = 'Download cancelled.';
        renderIdleActions();
        return;
      }
      default:
        return;
    }
  };
  const beginDownload = async () => {
    if (closed || downloaded || downloading || !license.checked) return;
    downloading = true;
    license.disabled = true;
    renderActiveActions();
    status.textContent = 'Starting driver download...';
    progressBar.value = 0;
    progressLabel.textContent = '0%';
    try {
      const pending = startDriverDownload(kind, release.version, {
        installed,
        release,
        acceptedIntelLicense: true,
      });
      const currentState = getDriverDownload(kind);
      syncFromState(currentState);
      const finalState = await pending;
      syncFromState(finalState);
    } catch (error) {
      if (closed) return;
      downloading = false;
      license.disabled = false;
      status.textContent = downloadErrorMessage(error);
      renderIdleActions();
    }
  };
  const cancelActiveDownload = async () => {
    const pending = cancelDriverDownload(kind).catch(() => false);
    closeDialog();
    await pending;
  };
  license.addEventListener('change', () => { download.disabled = !license.checked || downloaded || downloading; });
  const intelPageLink = el('a', {
    class: 'intel-driver-license-link', href: '#intel-driver-page',
    text: "Review Intel's official driver page",
    onClick: async (event: MouseEvent) => {
      event.preventDefault();
      try { await api.openIntelDriverDownloadPage(kind, release.version); }
      catch { status.textContent = "Could not open Intel's driver page. Try again."; }
    },
  });

  const downloadTab = el('button', {
    class: 'intel-driver-tab is-active', id: 'intel-driver-download-tab', type: 'button', role: 'tab',
    'aria-controls': 'intel-driver-download-panel', 'aria-selected': 'true', tabindex: 0, text: 'Download',
  });
  const changelogTab = el('button', {
    class: 'intel-driver-tab', id: 'intel-driver-changelog-tab', type: 'button', role: 'tab',
    'aria-controls': 'intel-driver-changelog-panel', 'aria-selected': 'false', tabindex: -1, text: 'Changelog',
  });
  const selectTab = (showChangelog: boolean, moveFocus = false) => {
    downloadTab.setAttribute('aria-selected', String(!showChangelog));
    downloadTab.setAttribute('tabindex', showChangelog ? '-1' : '0');
    downloadTab.classList.toggle('is-active', !showChangelog);
    changelogTab.setAttribute('aria-selected', String(showChangelog));
    changelogTab.setAttribute('tabindex', showChangelog ? '0' : '-1');
    changelogTab.classList.toggle('is-active', showChangelog);
    downloadPanel.hidden = showChangelog;
    changelogPanel.hidden = !showChangelog;
    if (moveFocus) (showChangelog ? changelogTab : downloadTab).focus();
  };
  const handleTabKeydown = (event: KeyboardEvent) => {
    let showChangelog: boolean;
    switch (event.key) {
      case 'ArrowRight': showChangelog = event.currentTarget === downloadTab; break;
      case 'ArrowLeft': showChangelog = event.currentTarget === downloadTab; break;
      case 'Home': showChangelog = false; break;
      case 'End': showChangelog = true; break;
      default: return;
    }
    event.preventDefault();
    selectTab(showChangelog, true);
  };
  downloadTab.addEventListener('click', () => selectTab(false));
  changelogTab.addEventListener('click', () => selectTab(true));
  downloadTab.addEventListener('keydown', handleTabKeydown);
  changelogTab.addEventListener('keydown', handleTabKeydown);
  changelogPanel.append((release.changelogSections?.length || release.changelog.length)
    ? renderIntelDriverChangelog(release)
    : el('p', { class: 'modal-text intel-driver-changelog-empty', text: 'No release highlights are available.' }));

  root.append(el('div', { class: 'modal-overlay' }, [
    el('div', { class: 'modal intel-driver-dialog', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'intel-driver-dialog-title', 'aria-describedby': 'intel-driver-dialog-description' }, [
      el('h2', { class: 'modal-title', id: 'intel-driver-dialog-title', text: 'Intel Driver Update' }),
      el('p', { class: 'modal-text intel-driver-dialog-question', id: 'intel-driver-dialog-description', text: 'Review and download the Intel driver update.' }),
      el('dl', { class: 'intel-driver-dialog-versions' }, [
        el('div', {}, [el('dt', { text: 'Installed version' }), el('dd', { text: installed })]),
        el('div', {}, [el('dt', { text: 'Selected Intel version' }), el('dd', { text: release.version })]),
        ...(release.releaseDate ? [el('div', {}, [el('dt', { text: 'Release date' }), el('dd', { text: release.releaseDate })])] : []),
        ...(release.sizeBytes ? [el('div', {}, [el('dt', { text: 'Package size' }), el('dd', { text: formatDriverSize(release.sizeBytes) })])] : []),
      ]),
      el('div', { class: 'intel-driver-tabs', role: 'tablist', 'aria-label': 'Intel driver details' }, [downloadTab, changelogTab]),
      downloadPanel,
      changelogPanel,
    ]),
  ]));
  downloadPanel.append(
    intelPageLink,
    el('label', { class: 'intel-driver-license-label' }, [license, " I accept Intel's Software License Agreement"]),
    el('div', { class: 'intel-driver-progress-row' }, [progressBar, progressLabel]),
    el('p', { class: 'modal-text intel-driver-dialog-note', text: 'Your PC manufacturer (OEM) may offer a driver tailored to your system. Installation is interactive; Arc Power will not install silently.' }),
    status,
    actions,
  );

  unsubscribe = subscribeDriverDownloads((downloads) => syncFromState(downloads[kind]));
  const initial = getDriverDownload(kind);
  const initialMatch = initial.version === release.version ? initial : null;
  if (initialMatch && isDriverDownloadActive(initialMatch)) {
    downloaded = false;
    notifiedDownloaded = false;
    syncFromState(initialMatch);
  } else if ((initialMatch && isDriverDownloadReady(initialMatch)) || downloaded) {
    downloaded = true;
    notifiedDownloaded = true;
    license.checked = true;
    license.disabled = true;
    status.textContent = 'Driver download verified and ready to install.';
    renderReadyActions();
  } else {
    renderIdleActions();
    cancel.focus();
  }
}
