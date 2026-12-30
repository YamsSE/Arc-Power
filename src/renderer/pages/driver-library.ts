import { el, clear, resetScrollPositions } from '../dom.ts';
import type { Page, PageContext } from '../router.ts';
import { api } from '../ipc.ts';
import { intelDriverKind, type IntelDriverKind, type IntelDriverRelease } from '../pure/intel-driver-updates.ts';
import { decodeDriverVersion, formatDriverSize } from '../pure/driver.ts';
import {
  catalogRollbackTarget, parseDriverTransitions, rollbackErrorCopy, rollbackTargetFor, shouldOfferRollback,
  type DriverVersionTransition,
} from '../pure/driver-rollback.ts';
import { showIntelDriverUpdateDialog } from '../components/intel-driver-update-dialog.ts';
import { showIntelDriverDownloadDeleteConfirm } from '../components/intel-driver-download-delete-dialog.ts';
import { renderIntelDriverChangelog } from '../components/intel-driver-changelog.ts';
import { buildDropdown } from '../components/dropdown.ts';
import { pageHero } from '../components/page-hero.ts';
import {
  clearDriverDownload,
  driverDownloadActiveLabel,
  getDriverDownload,
  isDriverDownloadActive,
  isDriverDownloadReady,
  subscribeDriverDownloads,
} from '../driver-downloads.ts';

type DriverLibraryApi = {
  intelDriverLibrary(kind: IntelDriverKind): Promise<{ versions: string[]; partial: boolean }>;
  intelDriverRelease(kind: IntelDriverKind, version: string): Promise<IntelDriverRelease>;
  openIntelDriverDownloadPage(kind: IntelDriverKind, version?: string): Promise<void>;
  intelDriverDownloadStatus(kind: IntelDriverKind, version: string): Promise<{ downloaded: boolean; sizeBytes: number | null }>;
  intelDriverDownloadDelete(kind: IntelDriverKind, version: string): Promise<{ deleted: true }>;
};
const libraryApi = api as typeof api & DriverLibraryApi;
let driverLibraryDownloadUnsubscribe: (() => void) | null = null;

function sizeLabel(bytes: number | null | undefined): string {
  if (!Number.isFinite(bytes) || !bytes || bytes <= 0) return 'Size unavailable';
  return formatDriverSize(bytes);
}

function releaseDate(value: string | null): string {
  if (!value) return 'Date unavailable';
  const parsed = new Date(value);
  return Number.isNaN(parsed.getTime()) ? value : parsed.toLocaleDateString(undefined, { timeZone: 'UTC' });
}

function driverLibraryDeviceId(devices: Array<{ id: number }>, activeId: number | null, hash: string): number | null {
  const requested = new URLSearchParams(hash.split('?')[1] ?? '').get('deviceId');
  if (requested !== null && /^\d+$/.test(requested)) {
    const id = Number(requested);
    if (Number.isSafeInteger(id) && devices.some((device) => device.id === id)) return id;
  }
  return activeId;
}

export const driverLibraryPage: Page = {
  id: 'driver-library',
  render(container, ctx) {
    driverLibraryDownloadUnsubscribe?.();
    driverLibraryDownloadUnsubscribe = null;
    let kind: IntelDriverKind | null = null;
    let versions: string[] = [];
    let selected: IntelDriverRelease | null = null;
    let selectedVersion: string | null = null;
    let downloaded = false;
    let downloadStatusLoaded = false;
    let deletingDownloadVersion: string | null = null;
    let deleteErrorVersion: string | null = null;
    let requestId = 0;
    let detailsLoading = false;
    let detailsError = false;
    let detailsErrorCopy: string | null = null;
    const releaseCache = new Map<string, IntelDriverRelease>();
    let catalogError = false;
    let catalogOpenError = false;
    let catalogPartial = false;
    let catalogLoading = true;
    let searchQuery = '';
    let transitions: DriverVersionTransition[] = [];
    let transitionsLoaded = false;
    let rollbackBusy = false;
    let rollbackError: string | null = null;
    let catalogPickerOpen = false;
    let catalogChoice: string | null = null;
    let lastControllerStatus = '';
    const root = el('div', { class: 'driver-library-page arc-page-shell' });
    container.replaceChildren(root);

    const selectedDevice = () => {
      const state = ctx.store.get();
      const deviceId = driverLibraryDeviceId(state.devices, state.deviceId, window.location.hash);
      return state.devices.find((item) => item.id === deviceId) ?? null;
    };

    const selectedDeviceKind = (): IntelDriverKind | null => {
      const device = selectedDevice();
      return device ? intelDriverKind(device.gpuVendor, device.name, device.pciVendorId) : null;
    };

    const selectedInstalledVersion = (): string => {
      const device = selectedDevice();
      return decodeDriverVersion(device?.osController?.driverVersion ?? device?.driverVersion) ?? '-';
    };

    const updateDownloaded = (release: IntelDriverRelease) => {
      downloaded = false;
      downloadStatusLoaded = false;
      deleteErrorVersion = null;
      renderDetails();
      void libraryApi.intelDriverDownloadStatus(kind!, release.version).then((status) => {
        if (selected !== release) return;
        downloaded = status.downloaded;
        downloadStatusLoaded = true;
        renderDetails();
      }).catch(() => {
        if (selected !== release) return;
        downloaded = false;
        downloadStatusLoaded = true;
        renderDetails();
      });
    };

    const loadRelease = (version: string) => {
      selectedVersion = version;
      selected = releaseCache.get(version) ?? null;
      downloaded = false;
      downloadStatusLoaded = false;
      deleteErrorVersion = null;
      detailsLoading = !selected;
      detailsError = false;
      detailsErrorCopy = null;
      const request = ++requestId;
      render();
      if (selected) {
        updateDownloaded(selected);
        return;
      }
      void libraryApi.intelDriverRelease(kind!, version).then((release) => {
        if (!root.isConnected || request !== requestId || selectedVersion !== version) return;
        if (!release || release.version !== version) throw new Error('Intel returned unexpected release details');
        releaseCache.set(version, release);
        // The catalog is bounded to the versions Intel currently exposes, but a
        // long-lived session can still cycle through many releases. Keep only
        // the most recently viewed ones so the cache cannot grow without limit.
        const RELEASE_CACHE_LIMIT = 64;
        while (releaseCache.size > RELEASE_CACHE_LIMIT) {
          const oldest = releaseCache.keys().next().value as string | undefined;
          if (oldest === undefined || oldest === version) break;
          releaseCache.delete(oldest);
        }
        selected = release;
        detailsLoading = false;
        render();
        updateDownloaded(release);
      }).catch((err) => {
        if (!root.isConnected || request !== requestId || selectedVersion !== version) return;
        detailsLoading = false;
        detailsError = true;
        detailsErrorCopy = rollbackErrorCopy(version, err);
        render();
      });
    };

    const startRollback = (version: string, installed: string) => {
      const releaseKind = kind;
      if (!releaseKind || rollbackBusy || !shouldOfferRollback(installed, version)) return;
      rollbackBusy = true;
      rollbackError = null;
      render();
      void libraryApi.intelDriverRelease(releaseKind, version).then((release) => {
        if (!root.isConnected) return;
        if (kind !== releaseKind || selectedInstalledVersion() !== installed) {
          rollbackBusy = false;
          render();
          return;
        }
        if (!release || release.version !== version) throw new Error('Intel returned unexpected release details');
        rollbackBusy = false;
        render();
        showIntelDriverUpdateDialog(releaseKind, installed, release, false, () => {
          if (root.isConnected) render();
        });
      }).catch((err) => {
        if (!root.isConnected) return;
        if (kind !== releaseKind || selectedInstalledVersion() !== installed) {
          rollbackBusy = false;
          render();
          return;
        }
        rollbackBusy = false;
        rollbackError = rollbackErrorCopy(version, err);
        render();
      });
    };

    /** Downgrade entry point: an observed transition first, the catalogue only after an explicit click. */
    const renderRollback = (installed: string, deviceKey: string): HTMLElement | null => {
      if (!transitionsLoaded) return null;
      const transition = rollbackTargetFor(transitions, deviceKey, installed);
      const older = catalogRollbackTarget(installed, versions);
      if (!transition && !older) return null;
      const row = el('div', { class: 'driver-library-rollback-row' });
      if (transition) {
        row.append(
          el('span', { class: 'driver-library-rollback-hint', text: `Arc Power detected driver ${transition.version} on this GPU before ${installed}.` }),
          el('button', {
            class: 'btn btn-ghost btn-sm driver-library-rollback-action',
            type: 'button', disabled: rollbackBusy,
            text: rollbackBusy ? 'Preparing rollback...' : `Roll back to ${transition.version}`,
            onClick: () => startRollback(transition.version, installed),
          }),
        );
      } else if (older) {
        if (!catalogPickerOpen) {
          row.append(
            el('span', { class: 'driver-library-rollback-hint', text: 'No previous version was detected on this GPU.' }),
            el('button', {
              class: 'btn btn-ghost btn-sm driver-library-rollback-choose',
              type: 'button', disabled: rollbackBusy, text: 'Choose a previous version',
              onClick: () => {
                catalogPickerOpen = true;
                catalogChoice = older;
                render();
              },
            }),
          );
        } else {
          const choice = catalogChoice && shouldOfferRollback(installed, catalogChoice) ? catalogChoice : older;
          const select = buildDropdown(choice, versions
            .filter((version) => shouldOfferRollback(installed, version))
            .map((version) => ({ value: version, label: version })), {
            className: 'driver-library-rollback-select',
            ariaLabel: 'Previous driver version',
            onChange: (next) => {
              catalogChoice = next;
              const button = row.querySelector<HTMLButtonElement>('.driver-library-rollback-action');
              if (button && shouldOfferRollback(installed, next)) button.textContent = `Roll back to ${next}`;
            },
          });
          row.append(
            el('span', { class: 'driver-library-rollback-hint', text: 'This installs an older Intel catalogue package: a normal installer downgrade, not a Windows rollback.' }),
            select,
            el('button', {
              class: 'btn btn-ghost btn-sm driver-library-rollback-action',
              type: 'button', disabled: rollbackBusy,
              text: `Roll back to ${choice}`,
              onClick: () => {
                if (!shouldOfferRollback(installed, select.value)) return;
                startRollback(select.value, installed);
              },
            }),
          );
        }
      }
      if (rollbackError) {
        row.append(el('p', { class: 'driver-library-rollback-error text-error', role: 'status', text: rollbackError }));
      }
      return row;
    };

    const openReleaseDialog = (release: IntelDriverRelease, initiallyDownloaded: boolean) => {
      const releaseKind = kind;
      if (!releaseKind) return;
      showIntelDriverUpdateDialog(releaseKind, selectedInstalledVersion(), release, initiallyDownloaded, () => {
        if (!root.isConnected) return;
        if (selected === release) {
          downloaded = true;
          downloadStatusLoaded = true;
          renderDetails();
        }
      });
    };

    const refreshSelectedDownload = () => {
      if (!selected || !kind) return;
      const state = getDriverDownload(kind);
      const matches = state.version === selected.version;
      const active = matches && isDriverDownloadActive(state);
      const statusKey = `${selected.version}:${matches ? state.status : 'idle'}`;
      if (active) {
        const button = root.querySelector<HTMLButtonElement>('.driver-library-download-action');
        if (button && button.dataset.downloadState === 'active') {
          button.textContent = driverDownloadActiveLabel(state.percent);
          lastControllerStatus = statusKey;
          return;
        }
        lastControllerStatus = statusKey;
        renderDetails();
        return;
      }
      if (statusKey === lastControllerStatus) return;
      lastControllerStatus = statusKey;
      renderDetails();
    };

    const renderDetails = () => {
      const details = root.querySelector<HTMLElement>('.driver-library-details');
      if (!details) return;
      clear(details);
      if (!selected) {
        details.append(el('p', { class: 'driver-library-empty', text: selectedVersion
          ? (detailsLoading ? 'Loading this release from Intel...' : detailsError ? (detailsErrorCopy ?? 'Could not load this release. Select it again to retry.') : 'Select a driver version to review its release notes and download options.')
          : 'Select a driver version to review its release notes and download options.' }));
        return;
      }
      const release = selected;
      const releaseKind = kind;
      const controllerState = releaseKind ? getDriverDownload(releaseKind) : null;
      const matchingController = controllerState && controllerState.version === release.version ? controllerState : null;
      const activeDownload = matchingController && isDriverDownloadActive(matchingController) ? matchingController : null;
      const controllerReady = matchingController !== null && isDriverDownloadReady(matchingController);
      lastControllerStatus = `${release.version}:${matchingController ? matchingController.status : 'idle'}`;
      const readyDownload = downloaded || controllerReady;
      const deleting = deletingDownloadVersion === release.version;
      const deleteBusy = deletingDownloadVersion !== null;
      const actions = el('div', { class: 'driver-library-release-actions' });
      if (!downloadStatusLoaded) {
        actions.append(el('button', {
          class: 'btn btn-primary', type: 'button', disabled: true, text: 'Checking download...',
        }));
      } else if (activeDownload) {
        actions.append(el('button', {
          class: 'btn btn-primary driver-library-download-action', type: 'button',
          disabled: deleteBusy,
          dataset: { downloadState: 'active' },
          text: driverDownloadActiveLabel(activeDownload.percent),
          'aria-label': `View Intel driver download for version ${release.version}`,
          title: 'View download',
          onClick: () => openReleaseDialog(release, false),
        }));
      } else {
        actions.append(el('button', {
          class: 'btn btn-primary driver-library-download-action', type: 'button',
          disabled: deleteBusy,
          dataset: { downloadState: readyDownload ? 'ready' : 'idle' },
          text: readyDownload ? 'Install downloaded driver' : 'Download and Install',
          onClick: () => openReleaseDialog(release, readyDownload),
        }));
        if (readyDownload) {
          actions.append(el('button', {
            class: 'btn btn-ghost btn-sm btn-danger-text driver-library-delete-download',
            type: 'button', disabled: deleteBusy,
            title: 'Delete the downloaded installer file. This does not uninstall the driver.',
            'aria-label': `Delete the downloaded installer file for Intel driver ${release.version}`,
            text: deleting ? 'Deleting...' : 'Delete Download',
            onClick: () => {
              if (!releaseKind || deletingDownloadVersion) return;
              void (async () => {
                const confirmed = await showIntelDriverDownloadDeleteConfirm(release.version);
                if (!confirmed || !root.isConnected || selected !== release || selectedVersion !== release.version || kind !== releaseKind || deletingDownloadVersion) return;
                deletingDownloadVersion = release.version;
                deleteErrorVersion = null;
                renderDetails();
                try {
                  const result = await libraryApi.intelDriverDownloadDelete(releaseKind, release.version);
                  if (result?.deleted !== true) throw new Error('The downloaded driver was not deleted');
                  clearDriverDownload(releaseKind, release.version);
                  if (root.isConnected && selected === release && selectedVersion === release.version && kind === releaseKind) {
                    downloaded = false;
                    downloadStatusLoaded = true;
                  }
                } catch {
                  if (root.isConnected && selected === release && selectedVersion === release.version && kind === releaseKind) deleteErrorVersion = release.version;
                } finally {
                  if (deletingDownloadVersion === release.version) deletingDownloadVersion = null;
                  if (root.isConnected) renderDetails();
                }
              })();
            },
          }));
        }
      }
      details.append(
        el('div', { class: 'driver-library-release-heading' }, [
          el('div', {}, [el('h2', { text: `Intel Graphics Driver ${release.version}` }), el('p', { class: 'page-subtitle', text: `${releaseDate(release.releaseDate)} · ${sizeLabel(release.sizeBytes)}` })]),
          actions,
        ]),
        ...(deleteErrorVersion === release.version
          ? [el('p', { class: 'driver-library-delete-error text-error', role: 'status', text: 'Could not delete the downloaded file. Try again.' })]
          : []),
        el('section', { class: 'driver-library-changelog' }, [
          el('h3', { text: 'Intel highlights and changelog' }),
          (release.changelogSections?.length || release.changelog.length)
            ? renderIntelDriverChangelog(release)
            : el('p', { class: 'driver-library-empty', text: 'Intel has not published release highlights for this version.' }),
        ]),
      );
    };

    const render = (restoreSearchFocus = false, caret = 0) => {
      kind = selectedDeviceKind();
      clear(root);
      root.setAttribute('data-kind', String(kind));
      root.setAttribute('data-device-id', String(selectedDevice()?.id ?? ''));
      const device = selectedDevice();
      const installedVersion = selectedInstalledVersion();
      root.append(el('div', { class: 'driver-library-hero-block' }, [
        pageHero({
          kicker: 'INTEL DRIVER CATALOG',
          title: 'Driver Library',
          subtitle: 'Browse Intel releases for this GPU, read release details, and download an installer.',
          heroClass: 'arc-page-hero driver-library-hero',
          sideClass: 'arc-page-hero-status',
          sideAttrs: { role: 'status' },
          side: [
            el('span', { class: 'arc-status-dot', 'aria-hidden': 'true' }),
            el('span', { class: 'arc-status-copy' }, [
              el('strong', { text: kind ? device?.name ?? 'Selected Intel GPU' : 'No supported Intel GPU selected' }),
              el('small', { text: kind ? `Installed driver ${installedVersion}` : 'Select an Intel Arc or Arc Pro GPU' }),
            ]),
          ],
        }),
        el('div', { class: 'driver-library-hero-notes' }, [
          el('p', { class: 'driver-library-catalog-note', text: 'The catalog lists the versions Intel currently exposes on its current and historical driver pages.' }),
          el('p', { class: 'driver-library-catalog-note driver-rollback-guidance', text: 'Rollback guidance: if Arc Power detected a previous driver version on this GPU, it can download and launch that older official Intel installer from its catalog. This is a normal installer downgrade, not a Windows Device Manager rollback. Compatibility is not guaranteed, and the version must still be listed by Intel. Arc Power does not roll back drivers automatically.' }),
        ]),
      ]));
      const rollback = renderRollback(installedVersion, device?.deviceKey ?? '');
      if (rollback) root.append(rollback);
      const layout = el('div', { class: 'driver-library-layout' });
      const list = el('section', { class: 'driver-library-list card arc-surface-card', 'aria-label': 'Available Intel drivers' });
      const details = el('section', { class: 'driver-library-details card arc-surface-card', 'aria-live': 'polite' });
      layout.append(list, details);
      root.append(layout);
      if (!kind) {
        list.append(el('h2', { class: 'card-title', text: 'Available versions' }), el('p', { class: 'driver-library-empty', text: 'Driver Library is available for Intel Arc and Intel Arc Pro GPUs. Select a supported Intel GPU to browse its drivers.' }));
        details.append(el('p', { class: 'driver-library-empty', text: 'No supported Intel GPU is selected.' }));
        return;
      }
      list.append(el('h2', { class: 'card-title', text: kind === 'pro' ? 'Intel Arc Pro drivers' : 'Intel Arc drivers' }));
      const search = el('input', {
        class: 'driver-library-search', type: 'search', placeholder: 'Search driver versions',
        'aria-label': 'Search driver versions', value: searchQuery,
        onInput: (event: Event) => {
          const input = event.currentTarget as HTMLInputElement;
          searchQuery = input.value;
          render(true, input.selectionStart ?? searchQuery.length);
          // A new query should show the first matching release, even though
          // ordinary list rerenders preserve the reader's current position.
          queueMicrotask(() => {
            const releaseList = root.querySelector<HTMLElement>('.driver-library-release-list');
            if (releaseList) resetScrollPositions(releaseList);
          });
        },
      }) as HTMLInputElement;
      list.append(search);
      const versionScroller = el('div', {
        class: 'driver-library-release-list', role: 'region', tabindex: 0,
        'aria-label': 'Available driver versions',
      });
      list.append(versionScroller);
      if (restoreSearchFocus) {
        search.focus();
        search.setSelectionRange(caret, caret);
      }
      if (catalogError) {
        versionScroller.append(
          el('p', { class: 'driver-library-empty text-error', text: "Could not load Intel's release catalog. Try again later, check your connection or proxy, or open Intel's official download page." }),
          el('button', {
            class: 'btn btn-ghost btn-sm driver-library-open-official', type: 'button', text: 'Open Intel download page',
            onClick: () => {
              if (!kind) return;
              void libraryApi.openIntelDriverDownloadPage(kind).catch(() => {
                if (!root.isConnected) return;
                catalogOpenError = true;
                render();
              });
            },
          }),
        );
        if (catalogOpenError) {
          versionScroller.append(el('p', { class: 'driver-library-empty text-error', role: 'status', text: "Could not open Intel's page automatically. Open Intel's official download page in your browser." }));
        }
        details.append(el('p', { class: 'driver-library-empty', text: 'Release details are unavailable.' }));
        return;
      }
      if (catalogLoading) {
        versionScroller.append(el('p', { class: 'driver-library-empty', text: 'Loading Intel driver releases...' }));
        details.append(el('p', { class: 'driver-library-empty', text: 'Release details will appear when the catalog loads.' }));
        return;
      }
      if (catalogPartial) {
        versionScroller.append(el('p', { class: 'driver-library-empty text-error', text: 'Some Intel version entries could not be read. This list may be incomplete.' }));
      }
      if (!versions.length) {
        versionScroller.append(el('p', { class: 'driver-library-empty', text: 'No driver releases are currently available for this GPU family.' }));
        details.append(el('p', { class: 'driver-library-empty', text: 'No release is available to select.' }));
        return;
      }
      const filteredVersions = versions.filter((version) => version.toLowerCase().includes(searchQuery.trim().toLowerCase()));
      if (!filteredVersions.length && searchQuery.trim()) {
        versionScroller.append(el('p', { class: 'driver-library-empty', text: 'No driver versions match your search.' }));
      }
      for (const version of filteredVersions) {
        const isSelected = selectedVersion === version;
        versionScroller.append(el('button', {
          class: `driver-library-release${isSelected ? ' is-selected' : ''}`,
          type: 'button', 'aria-pressed': String(isSelected),
          onClick: () => loadRelease(version),
        }, [el('strong', { text: version }), ...(isSelected
          ? [el('span', { text: selected ? `${releaseDate(selected.releaseDate)} · ${sizeLabel(selected.sizeBytes)}` : (detailsLoading ? 'Loading release details...' : 'Release details unavailable') })]
          : [])]));
      }
      renderDetails();
    };

    render();
    driverLibraryDownloadUnsubscribe = subscribeDriverDownloads(() => {
      if (!root.isConnected) return;
      refreshSelectedDownload();
    });
    void libraryApi.driverMonitorStatus().then((status) => {
      if (!root.isConnected) return;
      transitions = parseDriverTransitions(status);
      transitionsLoaded = true;
      render();
    }).catch(() => {
      if (!root.isConnected) return;
      transitionsLoaded = true;
      render();
    });
    if (kind) void libraryApi.intelDriverLibrary(kind).then((catalog) => {
      if (!root.isConnected) return;
      catalogLoading = false;
      catalogPartial = catalog.partial === true;
      versions = (catalog.versions ?? []).filter((version) => typeof version === 'string' && /^\d{1,5}(?:\.\d{1,5}){3}$/.test(version));
      selectedVersion = versions[0] ?? null;
      render();
      if (selectedVersion) loadRelease(selectedVersion);
    }).catch(() => {
      if (!root.isConnected) return;
      catalogLoading = false;
      catalogError = true;
      render();
    });
  },
  leave() {
    driverLibraryDownloadUnsubscribe?.();
    driverLibraryDownloadUnsubscribe = null;
  },
  onUpdate(container, ctx) {
    const state = ctx.store.get();
    const selectedId = driverLibraryDeviceId(state.devices, state.deviceId, window.location.hash);
    const currentKind = (() => {
      const device = state.devices.find((item) => item.id === selectedId);
        return device ? intelDriverKind(device.gpuVendor, device.name, device.pciVendorId) : null;
    })();
    const page = container.querySelector('.driver-library-page');
    const deviceId = String(state.devices.find((item) => item.id === selectedId)?.id ?? '');
    if (page && (page.getAttribute('data-kind') !== String(currentKind) || page.getAttribute('data-device-id') !== deviceId)) {
      page.setAttribute('data-kind', String(currentKind));
      page.setAttribute('data-device-id', deviceId);
      driverLibraryPage.render(container, ctx);
    }
  },
};
