// Overlay Editor - one surface for layouts, metrics, preview and visuals.
//
// The three old cards (Layouts, Stats, Appearance) collapse here:
//   renderer picker -> saved layouts -> selected layout editor
//   (name, truthful preview, sections, visual options).
//
// Capability gating is intentionally mechanical: every control asks
// overlayCapability()/overlayCapabilityState() for its renderer and renders
// applied/not-applied/hidden. There is no parallel renderer-name control
// logic outside the capability table.
//
// Repaint model:
//   - value edits (gap/offset/slider/name) update the draft and the preview
//     only; the controls are never rebuilt, so focus survives;
//   - structural edits (add/remove/move a stat or section, renderer change)
//     rebuild just the section list (or visual block) and restore focus by
//     data-focus-key.

import { el, clear } from '../dom.ts';
import { api } from '../ipc.ts';
import { toast } from './toast.ts';
import { buildDropdown, type DropdownElement } from './dropdown.ts';
import { createNumberStepper } from './number-stepper.ts';
import { createSegmentedControl, alignmentIcon } from './segmented-control.ts';
import { createMetricPicker } from './metric-picker.ts';
import {
  OVERLAY_COLOR_LABELS,
  OVERLAY_COLOR_PRESETS,
  OVERLAY_POSITION_LABELS,
  OVERLAY_POSITIONS,
  OVERLAY_ROW_LABEL_MAX,
  OVERLAY_STAT_LABELS,
  overlayCategoryOfStat,
  overlayRowLabels,
  overlayStatChipLabel,
  clampOverlayScale,
  isValidOverlayColor,
  type OverlayRow,
  type OverlayRowAlign,
  type OverlayRowCategory,
  type OverlayTemperatureUnit,
} from '../pure/overlay.ts';
import {
  OVERLAY_OFFSET_LIMIT,
  OVERLAY_ROW_DEFAULT_STATS,
  addOverlayRow,
  addOverlayRowStat,
  dedupeOverlayStats,
  moveOverlayRow,
  moveOverlayRowTo,
  overlayDraftFingerprint,
  overlayRowCategories,
  removeOverlayRow,
  removeOverlayRowStat,
  rowsFromStats,
  setOverlayRowAlign,
  setOverlayRowGap,
  setOverlayRowLabel,
  setOverlayRowOffset,
} from '../pure/overlay-layout-editor.ts';
import {
  OVERLAY_RENDERER_META,
  overlayCapability,
  overlayPreviewSurface,
  overlayRendererOptionLabel,
} from '../pure/overlay-capabilities.ts';
import { overlayCapabilityReason } from '../pure/overlay-capability-notes.ts';
import type { OverlayCapability } from '../pure/overlay-capabilities.ts';
import { arcpowerLayout } from '../pure/overlay-sizing.ts';
import { errorText } from '../pure/error-text.ts';
import {
  arcpowerPanelModel,
  arcpowerPanelSectionVisible,
  type ArcPowerPanelGpuEntry,
  type ArcPowerPanelModel,
  type ArcPowerPanelSample,
} from '../pure/arcpower-panel.ts';
import { overlayRtssPreviewLines } from '../pure/overlay-preview.ts';
import { chipLabelCpu } from '../pure/chip-label.ts';
import { OVERLAY_STOCK_ROWS } from '../../shared/overlay-stock-layout.js';
import { resolveArcPowerPresentation } from '../pure/arcpower-presentation.ts';
import { applyArcPowerPresentation } from './arcpower-presentation.ts';
import { applyArcPowerSectionFlow, type ArcPowerSectionFlowEntry } from './arcpower-section-flow.ts';
import type { OverlayGpuAvailability } from '../pure/overlay-metric-groups.ts';
import { OVERLAY_RENDERERS, type OverlayRenderer } from '../pure/overlay.ts';
import type { OverlayLayout, OverlayLayoutsEnvelope, OverlayPosition } from '../types.ts';

export interface OverlayEditorVisuals {
  position: OverlayPosition;
  scale: number;
  color: string;
  labelColor: string;
  valueColor: string;
  temperatureUnit: OverlayTemperatureUnit;
  backgroundColor: string;
  backgroundOpacity: number;
  monitoredDeviceKeys: string[] | null;
}

export interface OverlayEditorDeviceOption {
  key: string;
  name: string;
  integrated: boolean;
  mobile: boolean;
  displayActive: boolean;
}

export interface OverlayEditorFps {
  fps: number | null;
  avgFps: number | null;
  low1Pct: number | null;
  low01Pct: number | null;
  p99: number | null;
  frameTimeMs: number | null;
  api: string | null;
}

export interface OverlayEditorTelemetry {
  /** True only when a real pushed telemetry sample is present. */
  live: boolean;
  sample: (ArcPowerPanelSample & { deviceName?: string | null }) | null;
  cpuSample: ArcPowerPanelSample | null;
  fps: OverlayEditorFps;
  gpuEntries: Array<ArcPowerPanelGpuEntry & { key?: string | null }>;
  gpuCount: number;
  cpuName: string | null;
  ramTotalBytes: number | null;
}

export interface OverlayEditorHost {
  renderer: OverlayRenderer;
  /** Persisted flat stats used to seed a brand-new layout. */
  stats: string[];
  visuals: OverlayEditorVisuals;
  devices: OverlayEditorDeviceOption[];
  /** The adapter whose sensors the metric picker annotates. */
  gpu: OverlayGpuAvailability | null;
  telemetry: () => OverlayEditorTelemetry;
  /** Telemetry/store subscription; fires on each real push. */
  subscribe: (cb: () => void) => () => void;
  saveRenderer: (renderer: OverlayRenderer) => Promise<void>;
  saveVisuals: (patch: Partial<OverlayEditorVisuals>) => Promise<void>;
  saveDeviceKeys: (keys: string[] | null) => Promise<void>;
  /** Mirror a layout's applied visuals into the page without another save. */
  mirrorVisuals: (patch: Partial<OverlayEditorVisuals>) => void;
  /** HUD applies immediately; the page uses this only to refresh its pill. */
  onApplied: () => void;
  /** The one Shortcuts card; re-parented by editor state. */
  shortcuts?: HTMLElement;
}

export interface OverlayEditorCard {
  element: HTMLElement;
  destroy: () => void;
}

const CATEGORY_LABELS: Record<OverlayRowCategory, string> = {
  fps: 'FPS', cpu: 'CPU', ram: 'RAM', gpu: 'GPU', vram: 'VRAM', api: 'API', frametime: 'Frametime',
};

const ALIGNMENTS: ReadonlyArray<{ value: OverlayRowAlign; label: string }> = [
  { value: 'left', label: 'Align left' },
  { value: 'center', label: 'Align center' },
  { value: 'right', label: 'Align right' },
];

const SAMPLE_TELEMETRY: OverlayEditorTelemetry = {
  live: false,
  sample: {
    cpuUtilPct: 42, cpuFreqMhz: 4300, cpuTempC: 61, cpuPowerW: 88,
    memoryUsedBytes: 12.4e9, gpuUtilPct: 97, gpuClockMhz: 2650,
    gpuVoltageV: 0.95, tempC: 68, powerW: 165, gpuMemUsedBytes: 9.1e9,
    memClockMhz: 9500, vramTempC: 74, fanRpm: [1800],
    deviceName: 'Intel Arc B580',
  },
  cpuSample: {
    cpuUtilPct: 42, cpuFreqMhz: 4300, cpuTempC: 61, cpuPowerW: 88,
    memoryUsedBytes: 12.4e9,
  },
  fps: {
    fps: 144, avgFps: 141, low1Pct: 120, low01Pct: 101, p99: 180,
    frameTimeMs: 6.94, api: 'dx12',
  },
  gpuEntries: [{
    sample: {
      gpuUtilPct: 97, gpuClockMhz: 2650, gpuVoltageV: 0.95, tempC: 68,
      powerW: 165, gpuMemUsedBytes: 9.1e9, memClockMhz: 9500,
      vramTempC: 74, fanRpm: [1800],
    },
    name: 'Intel Arc B580',
    ordinal: 1,
  }],
  gpuCount: 1,
  cpuName: 'Intel Core i5',
  ramTotalBytes: 32e9,
};

function cloneRows(rows: readonly OverlayRow[]): OverlayRow[] {
  return rows.map((row) => ({
    ...row,
    stats: [...row.stats],
    offset: { x: row.offset.x, y: row.offset.y },
  }));
}

function cloneLayout(layout: OverlayLayout): OverlayLayout {
  return {
    ...layout,
    stats: [...layout.stats],
    rows: Array.isArray(layout.rows) ? cloneRows(layout.rows) : [],
    deviceKeys: Array.isArray(layout.deviceKeys) ? [...layout.deviceKeys] : null,
    background: { ...layout.background },
  };
}

function disableInteractive(node: HTMLElement): void {
  node.querySelectorAll<HTMLInputElement | HTMLButtonElement | HTMLSelectElement>('input, button, select').forEach((control) => {
    control.disabled = true;
  });
  node.querySelectorAll<HTMLElement>('.shared-dropdown').forEach((control) => {
    (control as DropdownElement).disabled = true;
  });
  node.querySelectorAll<HTMLElement>('.overlay-stepper').forEach((control) => {
    control.classList.add('is-disabled');
  });
}

export function createOverlayEditorCard(host: OverlayEditorHost): OverlayEditorCard {
  const root = el('section', {
    class: 'card settings-card overlay-editor-card',
    dataset: { overlayEditor: '1' },
  });

  let doc: OverlayLayoutsEnvelope | null = null;
  let loadError: string | null = null;
  let busy = false;
  let renderer: OverlayRenderer = host.renderer;
  let visuals: OverlayEditorVisuals = { ...host.visuals };
  let baseStats: string[] = [...host.stats];
  let editing: OverlayLayout | null = null;
  let draftName = '';
  let draftRows: OverlayRow[] = [];
  /** Rows removed from this draft, with their original slot (UI undo). */
  let removedRows: Array<{ row: OverlayRow; index: number }> = [];
  let originalFingerprint = '';
  let confirmDiscard = false;
  let saveError: string | null = null;
  let pendingDelete: string | null = null;
  let telemetry: OverlayEditorTelemetry = host.telemetry();

  let listHost: HTMLElement | null = null;
  let editorHost: HTMLElement | null = null;
  let rowsHost: HTMLElement | null = null;
  let visualsHost: HTMLElement | null = null;
  let previewStage: HTMLElement | null = null;
  let previewBadge: HTMLElement | null = null;
  let previewCaption: HTMLElement | null = null;
  let dirtyBadge: HTMLElement | null = null;
  let dirtyStatus: HTMLElement | null = null;
  let errorEl: HTMLElement | null = null;
  let saveButton: HTMLButtonElement | null = null;
  let cancelButton: HTMLButtonElement | null = null;
  let resetButton: HTMLButtonElement | null = null;

  // Coalesce store/telemetry pushes into one preview paint per frame.
  let previewFrame: number | null = null;
  let lastPreviewSignature = '';
  const unsubscribe = host.subscribe(() => {
    telemetry = host.telemetry();
    if (editing) schedulePreview();
  });

  function currentTelemetry(): OverlayEditorTelemetry {
    return telemetry.live ? telemetry : { ...SAMPLE_TELEMETRY, live: false };
  }

  function isDirty(): boolean {
    return editing !== null && overlayDraftFingerprint(draftName, draftRows) !== originalFingerprint;
  }

  function updateDirty(): void {
    const dirty = isDirty();
    if (dirtyBadge) {
      dirtyBadge.textContent = dirty ? 'UNSAVED' : 'SAVED';
      dirtyBadge.dataset.state = dirty ? 'dirty' : 'clean';
    }
    if (dirtyStatus) {
      dirtyStatus.textContent = dirty
        ? 'Unsaved layout changes.'
        : editing ? 'Layout matches the saved version.' : '';
    }
    if (cancelButton) {
      cancelButton.textContent = dirty && confirmDiscard ? 'Confirm discard' : 'Cancel';
      cancelButton.dataset.confirm = dirty && confirmDiscard ? 'true' : 'false';
    }
    if (resetButton) resetButton.hidden = !dirty;
  }

  function updateFooter(): void {
    if (saveButton) {
      saveButton.textContent = busy ? 'Saving…' : 'Save layout';
      saveButton.disabled = busy || !editing;
    }
    if (cancelButton) cancelButton.disabled = busy;
    if (errorEl) {
      errorEl.textContent = saveError ?? '';
      errorEl.title = saveError ?? '';
      errorEl.hidden = !saveError;
    }
  }

  function syncVisualSelection(): void {
    if (!visualsHost) return;
    visualsHost.querySelectorAll<HTMLElement>('.overlay-color-option').forEach((button) => {
      button.classList.toggle('active', (button.dataset.colorOption ?? '').toLowerCase() === visuals.color.toLowerCase());
    });
    const custom = visualsHost.querySelector<HTMLInputElement>('.settings-color-input.overlay-custom-color-input');
    if (custom && custom.value.toLowerCase() !== visuals.color.toLowerCase()) custom.value = visuals.color;
    const scaleValue = visualsHost.querySelector<HTMLElement>('.overlay-scale-value');
    if (scaleValue) scaleValue.textContent = `${Number(visuals.scale.toFixed(2))}x`;
    const opacityValue = visualsHost.querySelector<HTMLElement>('.overlay-background-opacity-value');
    if (opacityValue) opacityValue.textContent = `${Math.round(visuals.backgroundOpacity * 100)}%`;
    const scaleSlider = visualsHost.querySelector<HTMLInputElement>('.overlay-scale-slider');
    if (scaleSlider && Number(scaleSlider.value) !== visuals.scale) scaleSlider.value = String(visuals.scale);
    const opacitySlider = visualsHost.querySelector<HTMLInputElement>('.overlay-background-opacity-slider');
    if (opacitySlider && Number(opacitySlider.value) !== Math.round(visuals.backgroundOpacity * 100)) {
      opacitySlider.value = String(Math.round(visuals.backgroundOpacity * 100));
    }
  }

  async function commitVisual(patch: Partial<OverlayEditorVisuals>): Promise<void> {
    const previous = { ...visuals };
    visuals = { ...visuals, ...patch };
    syncVisualSelection();
    updatePreview();
    try {
      await host.saveVisuals(patch);
    } catch (error) {
      visuals = previous;
      syncVisualSelection();
      paintVisuals();
      updatePreview();
      toast('error', 'Overlay appearance could not be changed', errorText(error));
    }
  }

  function adoptLayoutVisuals(layout: OverlayLayout): void {
    const patch: Partial<OverlayEditorVisuals> = {
      position: layout.position,
      scale: layout.scale,
      backgroundColor: layout.background.color,
      backgroundOpacity: layout.background.opacity,
      monitoredDeviceKeys: Array.isArray(layout.deviceKeys) ? [...layout.deviceKeys] : null,
    };
    visuals = { ...visuals, ...patch };
    host.mirrorVisuals(patch);
    if (editing) {
      paintVisuals();
      updatePreview();
    }
  }

  async function commitDeviceKeys(next: string[]): Promise<void> {
    const previous = visuals.monitoredDeviceKeys;
    visuals = { ...visuals, monitoredDeviceKeys: [...next] };
    updatePreview();
    try {
      await host.saveDeviceKeys([...next]);
    } catch (error) {
      visuals = { ...visuals, monitoredDeviceKeys: previous };
      paintVisuals();
      updatePreview();
      toast('error', 'Overlay GPU monitoring could not be changed', errorText(error));
    }
  }

  function applyRows(rows: OverlayRow[], focusKey?: string): void {
    draftRows = rows;
    paintRows(focusKey);
    updatePreview();
    updateDirty();
  }

  function removeSection(id: string): void {
    const index = draftRows.findIndex((row) => row.id === id);
    if (index < 0 || draftRows.length <= 1) return;
    const [removed] = cloneRows([draftRows[index]]);
    removedRows.push({ row: removed, index });
    applyRows(draftRows.filter((row) => row.id !== id));
  }

  function editRowValue(mutate: (rows: OverlayRow[]) => OverlayRow[]): void {
    draftRows = mutate(cloneRows(draftRows));
    updatePreview();
    updateDirty();
  }

  function closeEditor(): void {
    editing = null;
    draftName = '';
    draftRows = [];
    removedRows = [];
    originalFingerprint = '';
    confirmDiscard = false;
    saveError = null;
    paintEditor();
    paintList();
  }

  function beginEdit(layout: OverlayLayout): void {
    if (isDirty()) {
      saveError = 'Save or discard your current changes before opening another layout.';
      updateFooter();
      return;
    }
    editing = cloneLayout(layout);
    editing.rows = Array.isArray(editing.rows) && editing.rows.length > 0
      ? cloneRows(editing.rows)
      : rowsFromStats(editing.stats ?? []);
    draftName = editing.name;
    draftRows = cloneRows(editing.rows);
    removedRows = [];
    originalFingerprint = overlayDraftFingerprint(draftName, draftRows);
    confirmDiscard = false;
    saveError = null;
    paintEditor();
    paintList();
  }

  function draftFromBasis(): OverlayLayout {
    const count = doc?.layouts.length ?? 0;
    // A new layout starts from the stock plan, not the legacy flat stat set.
    const stockRows = OVERLAY_STOCK_ROWS.map((row) => ({
      ...row,
      stats: [...row.stats],
      offset: { ...row.offset },
    }));
    return {
      id: 'custom-' + Date.now().toString(36),
      name: 'Layout ' + (count + 1),
      layoutVersion: 2,
      position: visuals.position,
      scale: visuals.scale,
      theme: 'classic',
      stats: dedupeOverlayStats(stockRows),
      rows: stockRows,
      deviceKeys: visuals.monitoredDeviceKeys,
      background: {
        enabled: true,
        color: visuals.backgroundColor,
        opacity: visuals.backgroundOpacity,
      },
      advancedPosition: 'right',
    };
  }

  function layoutPayload(): OverlayLayout | null {
    if (!editing) return null;
    return {
      ...editing,
      name: draftName.trim() || editing.name,
      layoutVersion: 2,
      stats: dedupeOverlayStats(draftRows),
      rows: cloneRows(draftRows),
      position: visuals.position,
      scale: visuals.scale,
      theme: 'classic',
      deviceKeys: visuals.monitoredDeviceKeys,
      background: {
        enabled: true,
        color: visuals.backgroundColor,
        opacity: visuals.backgroundOpacity,
      },
      advancedPosition: editing.advancedPosition ?? 'right',
    };
  }

  async function load(): Promise<void> {
    loadError = null;
    busy = true;
    paintShell();
    try {
      if (typeof api.overlayLayoutsList !== 'function') throw new Error('Overlay layouts are unavailable in this build.');
      doc = await api.overlayLayoutsList();
    } catch (error) {
      loadError = errorText(error);
    } finally {
      // Every async shell path clears the in-flight flag before repainting.
      busy = false;
      paintShell();
    }
  }

  async function save(): Promise<void> {
    const payload = layoutPayload();
    if (!payload || busy) return;
    busy = true;
    saveError = null;
    updateFooter();
    let saved = false;
    try {
      doc = await api.overlayLayoutSave(payload);
      // The saved layout is the one the HUD is now showing; select it so the
      // list's ACTIVE marker and the editor's return state agree. A select
      // failure does not undo a successful save.
      try {
        doc = await api.overlayLayoutSelect(payload.id);
      } catch { /* the saved layout is still on disk and applied */ }
      baseStats = [...payload.stats];
      // The owner's flow: save commits and returns to the layout list. The
      // failure path below deliberately keeps the draft open.
      editing = null;
      draftName = '';
      draftRows = [];
      removedRows = [];
      originalFingerprint = '';
      confirmDiscard = false;
      saveError = null;
      saved = true;
      toast('success', 'Overlay layout saved', 'The layout is active for the HUD.');
      host.onApplied();
    } catch (error) {
      saveError = errorText(error);
      toast('error', 'Overlay layout could not be saved', saveError);
    } finally {
      // Clear the in-flight flag BEFORE repainting. paintShell()/paintList()
      // build every layout action with disabled: busy; painting while busy was
      // still true left New/Use/Edit/Delete permanently disabled after a
      // successful save.
      busy = false;
      if (saved) {
        paintShell();
      } else {
        paintList();
        updateFooter();
      }
    }
  }

  async function use(id: string): Promise<void> {
    if (busy) return;
    if (isDirty()) {
      saveError = 'Save or discard your current changes before applying another layout.';
      updateFooter();
      return;
    }
    busy = true;
    updateFooter();
    try {
      doc = await api.overlayLayoutSelect(id);
      const active = doc.layouts.find((layout) => layout.id === doc?.activeId) ?? null;
      if (active) {
        adoptLayoutVisuals(active);
        beginEdit(active);
      } else {
        paintList();
      }
      toast('success', 'Overlay layout applied', 'The HUD re-renders with the selected sections.');
      host.onApplied();
    } catch (error) {
      toast('error', 'Overlay layout could not be applied', errorText(error));
    } finally {
      busy = false;
      paintList();
      updateFooter();
    }
  }

  async function remove(id: string): Promise<void> {
    if (busy) return;
    if (pendingDelete !== id) {
      pendingDelete = id;
      paintList();
      return;
    }
    busy = true;
    paintList();
    try {
      doc = await api.overlayLayoutDelete(id);
      pendingDelete = null;
      if (editing?.id === id) closeEditor();
      baseStats = [...(doc.layouts.find((layout) => layout.id === doc?.activeId)?.stats ?? baseStats)];
      toast('success', 'Overlay layout deleted', 'The remaining layouts are unchanged.');
      host.onApplied();
    } catch (error) {
      toast('error', 'Overlay layout could not be deleted', errorText(error));
    } finally {
      busy = false;
      paintShell();
    }
  }

  async function changeRenderer(next: OverlayRenderer): Promise<void> {
    if (next === renderer || busy) return;
    const previous = renderer;
    renderer = next;
    if (editing) {
      paintRows();
      paintVisuals();
      updatePreview();
    }
    try {
      await host.saveRenderer(next);
    } catch (error) {
      renderer = previous;
      if (editing) {
        paintRows();
        paintVisuals();
        updatePreview();
      }
      toast('error', 'Overlay provider could not be changed', errorText(error));
    }
  }

  function buildRendererRow(): HTMLElement {
    const control = createSegmentedControl<OverlayRenderer>({
      value: renderer,
      ariaLabel: 'Overlay renderer',
      className: 'overlay-renderer-segmented',
      options: OVERLAY_RENDERERS.map((id) => ({
        value: id,
        label: overlayRendererOptionLabel(id),
        title: `${OVERLAY_RENDERER_META[id].label} - ${OVERLAY_RENDERER_META[id].description}`,
      })),
      onChange: (value) => void changeRenderer(value),
    });
    return el('div', { class: 'overlay-editor-renderer' }, [
      el('div', { class: 'overlay-editor-heading' }, [
        el('span', { class: 'overlay-card-eyebrow', text: 'HUD' }),
        el('h2', { class: 'card-title', text: 'Overlay Editor' }),
      ]),
      control.element,
    ]);
  }

  function placeShortcuts(): void {
    const card = host.shortcuts;
    if (!card) return;
    const target = editing && listHost ? listHost : editorHost;
    if (target && card.parentElement !== target) target.append(card);
  }

  function paintShell(): void {
    clear(root);
    listHost = el('div', { class: 'overlay-editor-layouts' });
    editorHost = el('div', { class: 'overlay-editor-surface' });
    root.append(
      buildRendererRow(),
      el('div', { class: 'overlay-editor-body' }, [listHost, editorHost]),
    );
    paintList();
    paintEditor();
    placeShortcuts();
  }

  function paintList(): void {
    if (!listHost) return;
    clear(listHost);
    listHost.append(el('div', { class: 'overlay-editor-section-heading' }, [
      el('div', {}, [
        el('h3', { class: 'overlay-editor-subtitle', text: 'Layouts' }),
        el('p', { class: 'card-note', text: 'Save a named section plan, then use it for the HUD.' }),
      ]),
      el('button', {
        type: 'button',
        class: 'btn btn-primary btn-sm',
        text: 'New layout',
        disabled: busy,
        dataset: { overlayAction: 'new-layout' },
        onClick: () => {
          if (isDirty()) {
            saveError = 'Save or discard your current changes before creating another layout.';
            updateFooter();
            return;
          }
          beginEdit(draftFromBasis());
        },
      }),
    ]));
    if (loadError) {
      listHost.append(
        el('p', { class: 'text-error', text: loadError }),
        el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: 'Retry', onClick: () => void load() }),
      );
      placeShortcuts();
      return;
    }
    if (!doc) {
      listHost.append(el('p', { class: 'card-note', text: 'Loading layouts…' }));
      placeShortcuts();
      return;
    }
    const list = el('div', { class: 'overlay-layouts-list' });
    for (const layout of doc.layouts) {
      const active = layout.id === doc.activeId;
      const editingThis = editing?.id === layout.id;
      const sections = Array.isArray(layout.rows) ? layout.rows.length : 0;
      list.append(el('div', {
        class: `overlay-layout-row${editingThis ? ' is-editing' : ''}`,
        dataset: { layoutId: layout.id },
      }, [
        el('div', { class: 'overlay-layout-row-copy' }, [
          el('div', { class: 'overlay-layout-name-line' }, [
            el('strong', { text: layout.name }),
            active ? el('span', { class: 'overlay-value-badge', text: 'ACTIVE' }) : null,
            editingThis ? el('span', { class: 'overlay-value-badge overlay-editing-badge', text: 'EDITING' }) : null,
          ]),
          el('small', {
            text: `${sections} section${sections === 1 ? '' : 's'} · ${layout.position} · ${Math.round(layout.scale * 100)}%`,
          }),
        ]),
        el('div', { class: 'overlay-layout-actions' }, [
          el('button', {
            type: 'button', class: 'btn btn-ghost btn-sm', text: 'Use',
            disabled: active || busy,
            dataset: { overlayAction: 'use-layout' },
            onClick: () => void use(layout.id),
          }),
          el('button', {
            type: 'button', class: 'btn btn-ghost btn-sm', text: 'Edit',
            disabled: busy,
            dataset: { overlayAction: 'edit-layout' },
            onClick: () => beginEdit(layout),
          }),
          el('button', {
            type: 'button', class: 'btn btn-ghost btn-sm',
            text: pendingDelete === layout.id ? 'Confirm delete' : 'Delete',
            disabled: doc.layouts.length <= 1 || busy,
            dataset: { overlayAction: 'delete-layout' },
            onClick: () => void remove(layout.id),
          }),
        ]),
      ]));
    }
    listHost.append(
      list,
      el('p', { class: 'card-note', text: 'Older layouts open as the legacy line stack and migrate when saved.' }),
    );
    placeShortcuts();
  }

  function rowCapabilityState(capability: OverlayCapability): boolean {
    return overlayCapability(renderer, capability) === 'applied';
  }

  function paintRows(focusKey?: string): void {
    if (!rowsHost) return;
    clear(rowsHost);
    const rowOrder = rowCapabilityState('row-order');
    const rowAlign = rowCapabilityState('row-align');
    const rowGap = rowCapabilityState('row-gap');
    const rowOffset = rowCapabilityState('row-offset');
    if (draftRows.length > 0) rowsHost.append(buildSectionsHeader());
    const rowLabel = rowCapabilityState('row-label');
    const metrics = rowCapabilityState('metrics');
    draftRows.forEach((row, index) => {
      rowsHost!.append(buildRowCard(row, index, { rowOrder, rowAlign, rowGap, rowOffset, rowLabel, metrics }));
    });
    rowsHost.append(buildAddSection(metrics));
    const rowNote = (['grouping', 'row-align', 'row-gap', 'row-offset', 'row-label'] as const)
      .map((capability) => overlayCapability(renderer, capability) !== 'applied'
        ? overlayCapabilityReason(renderer, capability)
        : null)
      .find((note): note is string => typeof note === 'string');
    if (rowNote) rowsHost.append(el('p', { class: 'overlay-rows-note overlay-capability-note', text: rowNote }));
    if (draftRows.length === 0) {
      rowsHost.prepend(el('p', { class: 'overlay-editor-empty', text: 'This layout has no sections yet. Add one below.' }));
    }
    if (focusKey) {
      const target = rowsHost.querySelector<HTMLElement>(`[data-focus-key="${CSS.escape(focusKey)}"]`);
      target?.focus();
    }
  }

  function sectionRemoveIcon(): SVGSVGElement {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 16 16');
    svg.setAttribute('aria-hidden', 'true');
    svg.classList.add('overlay-remove-icon');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', 'M6 2h4l.6 1H14v1.6H2V3h3.4L6 2zm-2.6 3.6h9.2l-.7 8.4H4.1l-.7-8.4zM6.5 6.8v5h1.1v-5H6.5zm2 0v5h1.1v-5H8.5z');
    svg.append(path);
    return svg;
  }

  function buildSectionsHeader(): HTMLElement {
    const header = (column: string, area: string, label: string): HTMLElement => el('span', {
      class: `overlay-sections-header-cell overlay-header-${area}`,
      dataset: { column },
      text: label,
    });
    return el('div', {
      class: 'overlay-section-grid overlay-sections-header',
      'aria-hidden': 'true',
    }, [
      header('handle', 'order', ''),
      header('label', 'label', 'Section'),
      header('align', 'align', 'Align'),
      header('gap', 'gap', 'Gap'),
      header('offset-x', 'x', 'Offset X'),
      header('offset-y', 'y', 'Offset Y'),
      header('remove', 'remove', ''),
      header('stats', 'stats', 'Metrics'),
    ]);
  }

  function buildRowCard(
    row: OverlayRow,
    index: number,
    states: { rowOrder: boolean; rowAlign: boolean; rowGap: boolean; rowOffset: boolean; rowLabel: boolean; metrics: boolean },
  ): HTMLElement {
    const categories = overlayRowCategories(row);
    const fpsRowStats = ['fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct'];
    const frametimeOnly = categories.length === 1 && categories[0] === 'fps'
      && row.stats.includes('frametime') && !row.stats.some((stat) => fpsRowStats.includes(stat));
    const categoryLabel = frametimeOnly
      ? 'Frametime'
      : categories.length > 0
        ? categories.map((category) => CATEGORY_LABELS[category]).join(' + ')
        : 'Empty';
    const customLabel = row.label ?? null;
    // RTSS readers see line names; a custom Arc Power label is not applied by
    // RTSS, so the RTSS list keeps the stock line name and only mentions the
    // Arc Power label in the tooltip.
    const displayLabel = states.rowLabel ? (customLabel ?? categoryLabel) : categoryLabel;
    const labelReason = overlayCapabilityReason(renderer, 'row-label');
    const labelTitle = states.rowLabel
      ? customLabel
        ? `Custom label: ${customLabel} (stock: ${categoryLabel}) - click to rename`
        : `Rename section (stock: ${categoryLabel})`
      : customLabel
        ? `RTSS fixes its row labels. Arc Power label: ${customLabel}`
        : labelReason ?? 'This renderer fixes its row labels.';
    const align = createSegmentedControl<OverlayRowAlign>({
      value: row.align,
      ariaLabel: 'Section alignment',
      className: 'overlay-align-segmented',
      options: ALIGNMENTS.map((option) => ({
        value: option.value,
        label: '',
        title: option.label,
        icon: alignmentIcon(option.value),
      })),
      onChange: (value) => editRowValue((rows) => setOverlayRowAlign(rows, row.id, value)),
    });
    align.setDisabled(!states.rowAlign);

    const gap = createNumberStepper({
      value: row.gap,
      min: 0,
      max: 64,
      step: 1,
      label: 'Gap above this section',
      unit: 'px',
      dataset: { rowControl: 'gap' },
      onInput: (value) => editRowValue((rows) => setOverlayRowGap(rows, row.id, value)),
      onChange: (value) => editRowValue((rows) => setOverlayRowGap(rows, row.id, value)),
    });
    gap.setDisabled(!states.rowGap);

    const offsetX = createNumberStepper({
      value: row.offset.x,
      min: -OVERLAY_OFFSET_LIMIT,
      max: OVERLAY_OFFSET_LIMIT,
      step: 8,
      label: 'Horizontal offset',
      unit: 'px',
      dataset: { rowControl: 'offset-x' },
      onInput: (value) => editRowValue((rows) => setOverlayRowOffset(rows, row.id, 'x', value)),
      onChange: (value) => editRowValue((rows) => setOverlayRowOffset(rows, row.id, 'x', value)),
    });
    offsetX.setDisabled(!states.rowOffset);
    const offsetY = createNumberStepper({
      value: row.offset.y,
      min: -OVERLAY_OFFSET_LIMIT,
      max: OVERLAY_OFFSET_LIMIT,
      step: 8,
      label: 'Vertical offset',
      unit: 'px',
      dataset: { rowControl: 'offset-y' },
      onInput: (value) => editRowValue((rows) => setOverlayRowOffset(rows, row.id, 'y', value)),
      onChange: (value) => editRowValue((rows) => setOverlayRowOffset(rows, row.id, 'y', value)),
    });
    offsetY.setDisabled(!states.rowOffset);

    const chips = el('div', { class: 'overlay-row-stats' }, row.stats.map((stat) =>
      el('span', { class: 'overlay-row-chip' }, [
        el('span', { text: overlayStatChipLabel(stat) }),
        el('button', {
          type: 'button',
          'aria-label': `Remove ${OVERLAY_STAT_LABELS[stat] ?? stat}`,
          text: '×',
          disabled: !rowCapabilityState('metrics'),
          onClick: () => applyRows(removeOverlayRowStat(draftRows, row.id, stat), `row:${row.id}:picker`),
        }),
      ]),
    ));
    if (row.stats.length === 0) chips.append(el('span', { class: 'overlay-row-chip-empty', text: 'No stats' }));

    const picker = createMetricPicker({
      ariaLabel: 'Add a stat to this section',
      exclude: row.stats,
      gpu: host.gpu,
      disabled: !rowCapabilityState('metrics'),
      dataset: { focusKey: `row:${row.id}:picker` },
      onPick: (stat) => applyRows(addOverlayRowStat(draftRows, row.id, stat), `row:${row.id}:picker`),
    });

    const reorder = el('button', {
      type: 'button',
      class: 'btn btn-ghost overlay-drag-handle overlay-order-btn',
      text: '⋮⋮',
      'aria-label': `Drag to reorder section ${index + 1}; arrow keys also move it`,
      title: states.rowOrder ? 'Drag to reorder - arrow keys also move it' : 'This renderer fixes the line order.',
      disabled: !states.rowOrder,
      dataset: { focusKey: `row:${row.id}:handle`, rowId: row.id },
    });

    const removeButton = el('button', {
      type: 'button',
      class: 'btn btn-ghost overlay-remove-section',
      'aria-label': `Remove section ${index + 1}`,
      title: 'Remove section',
      disabled: !states.metrics || draftRows.length <= 1 || busy,
      dataset: { overlayAction: 'remove-section' },
      onClick: () => removeSection(row.id),
    }, [sectionRemoveIcon()]);

    const card = el('div', {
      class: 'overlay-section-card',
      dataset: { rowId: row.id, section: categoryLabel },
    }, [
      el('div', { class: 'overlay-section-grid' }, [
        el('div', { class: 'overlay-section-order', dataset: { column: 'handle' } }, [reorder]),
        el('div', {
          class: 'overlay-section-label',
          dataset: { column: 'label' },
          title: labelTitle,
        }, [
          el('button', {
            type: 'button',
            class: 'overlay-section-label-button',
            'aria-label': labelTitle,
            title: labelTitle,
            'aria-disabled': states.rowLabel ? undefined : 'true',
            dataset: { focusKey: `row:${row.id}:label`, rowId: row.id },
            onClick: () => {
              if (!states.rowLabel) return;
              openLabelEditor(row, categoryLabel);
            },
          }, [
            el('span', { class: 'overlay-section-index', text: String(index + 1).padStart(2, '0') }),
            el('span', { class: 'overlay-section-name', text: displayLabel }),
            customLabel && states.rowLabel ? el('span', { class: 'overlay-section-label-dot', 'aria-hidden': 'true' }) : null,
          ]),
        ]),
        el('div', { class: 'overlay-section-align', dataset: { column: 'align' } }, [align.element]),
        el('div', { class: 'overlay-section-gap', dataset: { column: 'gap' } }, [gap.element]),
        el('div', { class: 'overlay-section-x', dataset: { column: 'offset-x' } }, [offsetX.element]),
        el('div', { class: 'overlay-section-y', dataset: { column: 'offset-y' } }, [offsetY.element]),
        el('div', { class: 'overlay-section-remove', dataset: { column: 'remove' } }, [removeButton]),
        el('div', { class: 'overlay-section-stats', dataset: { column: 'stats' } }, [chips, picker.element]),
      ]),
    ]);

    if (states.rowOrder) attachRowDrag(card, row.id, index);
    return card;
  }

  function openLabelEditor(row: OverlayRow, stockLabel: string): void {
    const card = rowsHost?.querySelector<HTMLElement>(`[data-row-id="${CSS.escape(row.id)}"]`);
    if (!card || card.querySelector('.overlay-row-label-editor')) return;
    const input = el('input', {
      type: 'text',
      class: 'overlay-row-label-input',
      maxlength: String(OVERLAY_ROW_LABEL_MAX),
      value: row.label ?? '',
      placeholder: stockLabel,
      'aria-label': `Custom label for the ${stockLabel} section`,
    }) as HTMLInputElement;
    const editor = el('div', { class: 'overlay-row-label-editor' }, [
      input,
      el('span', {
        class: 'overlay-row-label-hint',
        text: `Enter saves · Esc reverts · blank uses ${stockLabel}`,
      }),
    ]);
    let done = false;
    const close = (commit: boolean): void => {
      if (done) return;
      done = true;
      editor.remove();
      card.classList.remove('is-renaming');
      if (commit) {
        applyRows(setOverlayRowLabel(draftRows, row.id, input.value), `row:${row.id}:label`);
      } else {
        card.querySelector<HTMLButtonElement>('.overlay-section-label-button')?.focus();
      }
    };
    input.addEventListener('keydown', (event: KeyboardEvent) => {
      if (event.key === 'Enter') {
        event.preventDefault();
        close(true);
      } else if (event.key === 'Escape') {
        event.preventDefault();
        close(false);
      }
    });
    input.addEventListener('blur', () => close(true));
    editor.addEventListener('pointerdown', (event: PointerEvent) => event.stopPropagation());
    card.classList.add('is-renaming');
    card.append(editor);
    requestAnimationFrame(() => {
      input.focus();
      input.select();
    });
  }

  function attachRowDrag(card: HTMLElement, rowId: string, index: number): void {
    const handle = card.querySelector<HTMLButtonElement>('.overlay-drag-handle');
    if (!handle) return;
    handle.addEventListener('keydown', (event: KeyboardEvent) => {
      if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
      event.preventDefault();
      if (event.shiftKey) {
        const target = event.key === 'ArrowUp' ? 0 : draftRows.length - 1;
        applyRows(moveOverlayRowTo(draftRows, rowId, target), `row:${rowId}:handle`);
        return;
      }
      const delta = event.key === 'ArrowUp' ? -1 : 1;
      applyRows(moveOverlayRow(draftRows, rowId, delta), `row:${rowId}:handle`);
    });
    handle.addEventListener('pointerdown', (event: PointerEvent) => {
      if (event.button !== 0 || busy) return;
      event.preventDefault();
      const cards = rowsHost ? [...rowsHost.querySelectorAll<HTMLElement>('.overlay-section-card')] : [];
      let target = index;
      handle.setPointerCapture(event.pointerId);
      card.classList.add('dragging');
      const move = (moveEvent: PointerEvent): void => {
        let next = cards.length - 1;
        cards.forEach((candidate, candidateIndex) => {
          const rect = candidate.getBoundingClientRect();
          if (moveEvent.clientY < rect.top + rect.height / 2) {
            next = Math.min(next, candidateIndex);
          }
        });
        target = next;
        cards.forEach((candidate, candidateIndex) => {
          candidate.classList.toggle('drop-target', candidateIndex === target && candidateIndex !== index);
        });
      };
      const finish = (): void => {
        handle.removeEventListener('pointermove', move);
        handle.removeEventListener('pointerup', finish);
        handle.removeEventListener('pointercancel', finish);
        card.classList.remove('dragging');
        cards.forEach((candidate) => candidate.classList.remove('drop-target'));
        if (target !== index) {
          applyRows(moveOverlayRowTo(draftRows, rowId, target), `row:${rowId}:handle`);
        }
      };
      handle.addEventListener('pointermove', move);
      handle.addEventListener('pointerup', finish);
      handle.addEventListener('pointercancel', finish);
    });
  }

  function buildAddSection(metrics: boolean): HTMLElement {
    const present = new Set(draftRows.flatMap((row) => overlayRowCategories(row)));
    const options: Array<{ value: string; label: string }> = [{ value: '', label: 'Add or restore section…' }];
    const usedRemoved = new Set<string>();
    for (const category of Object.keys(CATEGORY_LABELS) as OverlayRowCategory[]) {
      if (present.has(category)) continue;
      const removed = removedRows.find((entry) => !usedRemoved.has(entry.row.id)
        && overlayRowCategories(entry.row).includes(category));
      if (removed) {
        usedRemoved.add(removed.row.id);
        const categories = overlayRowCategories(removed.row);
        options.push({
          value: `restore:${removed.row.id}`,
          label: `Restore ${categories.map((item) => CATEGORY_LABELS[item]).join(' + ')}`,
        });
        continue;
      }
      const empty = draftRows.find((row) => row.id === category && row.stats.length === 0);
      options.push({
        value: empty ? `empty:${empty.id}:${category}` : `add:${category}`,
        label: CATEGORY_LABELS[category],
      });
    }
    if (options.length === 1) {
      const sectionCount = Object.keys(CATEGORY_LABELS).length;
      return el('p', { class: 'card-note overlay-add-section-note', text: `All ${sectionCount} HUD sections are present.` });
    }
    const dropdown = buildDropdown('', options, {
      className: 'overlay-add-section',
      ariaLabel: 'Add or restore a HUD section',
      disabled: !metrics,
      onChange: (value) => {
        if (!value) return;
        if (value.startsWith('restore:')) {
          const id = value.slice('restore:'.length);
          const entry = removedRows.find((item) => item.row.id === id);
          if (!entry) return;
          const restored = cloneRows([entry.row])[0];
          const owned = new Set(overlayRowCategories(restored));
          const others = draftRows
            .map((row) => ({
              ...row,
              stats: row.stats.filter((stat) => {
                const category = overlayCategoryOfStat(stat);
                return category === null || !owned.has(category);
              }),
            }))
            .filter((row) => row.stats.length > 0);
          const next = [...others];
          next.splice(Math.min(entry.index, next.length), 0, restored);
          removedRows = removedRows.filter((item) => item !== entry);
          applyRows(next, `row:${restored.id}:handle`);
          return;
        }
        if (value.startsWith('empty:')) {
          const [, rowId, category] = value.split(':');
          if (!(category in CATEGORY_LABELS)) return;
          applyRows(draftRows.map((row) => row.id === rowId
            ? { ...row, stats: [...OVERLAY_ROW_DEFAULT_STATS[category as OverlayRowCategory]] }
            : row), `row:${rowId}:handle`);
          return;
        }
        if (value.startsWith('add:')) {
          const category = value.slice('add:'.length) as OverlayRowCategory;
          if (!(category in CATEGORY_LABELS)) return;
          const next = addOverlayRow(draftRows, category);
          applyRows(next, `row:${next[next.length - 1]?.id ?? ''}:handle`);
        }
      },
    });
    return el('div', { class: 'overlay-add-section-row' }, [dropdown]);
  }

  function visualCapability(capability: OverlayCapability, node: HTMLElement | null): HTMLElement | null {
    if (!node) return null;
    const state = overlayCapability(renderer, capability);
    if (state === 'hidden') return null;
    if (state === 'not-applied') {
      node.classList.add('overlay-control-disabled');
      node.setAttribute('aria-disabled', 'true');
      disableInteractive(node);
    }
    return node;
  }

  function paintVisuals(): void {
    if (!visualsHost) return;
    clear(visualsHost);
    visualsHost.append(el('h3', { class: 'overlay-editor-subtitle', text: 'Visuals' }));
    const grid = el('div', { class: 'visuals-compact' });

    const visualRow = (label: string, content: HTMLElement, id: string): HTMLElement => el('div', {
      class: 'visual-row',
      dataset: { visualRow: id },
    }, [
      el('span', { class: 'visual-row-label', text: label }),
      content,
    ]);

    // Row 1 - colours: palette dots, a custom well, and the label/value wells
    // share one line. The separate "Custom" row is gone.
    const colorButtons = OVERLAY_COLOR_PRESETS.map((hex) => el('button', {
      type: 'button',
      class: `overlay-color-dot overlay-color-option overlay-swatch-${hex.replace('#', '')}${visuals.color.toLowerCase() === hex ? ' active' : ''}`,
      dataset: { colorOption: hex },
      'aria-label': OVERLAY_COLOR_LABELS[hex],
      title: OVERLAY_COLOR_LABELS[hex],
      onClick: () => void commitVisual({ color: hex, labelColor: hex, valueColor: hex }),
    }));
    const customColor = el('input', {
      type: 'color',
      class: 'settings-color-input overlay-custom-color-input',
      value: visuals.color,
      'aria-label': 'Custom overlay colour',
      title: 'Custom overlay colour',
      onchange: (event: Event) => {
        const value = (event.target as HTMLInputElement).value;
        if (isValidOverlayColor(value)) void commitVisual({ color: value, labelColor: value, valueColor: value });
      },
    });
    const labelColor = el('input', {
      type: 'color',
      class: 'settings-color-input overlay-label-color-input',
      value: visuals.labelColor,
      'aria-label': 'Colour for section labels',
      title: 'Label colour',
      onchange: (event: Event) => {
        const value = (event.target as HTMLInputElement).value;
        if (isValidOverlayColor(value)) void commitVisual({ labelColor: value });
      },
    });
    const valueColor = el('input', {
      type: 'color',
      class: 'settings-color-input overlay-value-color-input',
      value: visuals.valueColor,
      'aria-label': 'Colour for values',
      title: 'Value colour',
      onchange: (event: Event) => {
        const value = (event.target as HTMLInputElement).value;
        if (isValidOverlayColor(value)) void commitVisual({ valueColor: value });
      },
    });
    const colourRow = visualRow('Colours', el('div', { class: 'visual-row-content visual-colour-row' }, [
      el('div', { class: 'visual-swatches' }, colorButtons),
      customColor,
      el('label', { class: 'visual-colour-well', title: 'Label colour' }, [
        el('span', { text: 'Labels' }), labelColor,
      ]),
      el('label', { class: 'visual-colour-well', title: 'Value colour' }, [
        el('span', { text: 'Values' }), valueColor,
      ]),
    ]), 'colours');
    const gatedColours = visualCapability('colours', colourRow);
    if (gatedColours) grid.append(gatedColours);

    // Row 2 - background colour + opacity. The enable toggle is gone: the box
    // is always drawn, and opacity 0 is how a user hides it.
    if (overlayCapability(renderer, 'background') !== 'hidden') {
      const backgroundOpacityValue = el('span', {
        class: 'overlay-background-opacity-value visual-value',
        text: `${Math.round(visuals.backgroundOpacity * 100)}%`,
      });
      const backgroundControls = el('div', { class: 'visual-row-content visual-panel-row' }, [
        el('input', {
          type: 'color',
          class: 'settings-color-input settings-background-color-input',
          value: visuals.backgroundColor,
          'aria-label': 'Background colour',
          title: 'Background colour',
          onchange: (event: Event) => {
            const value = (event.target as HTMLInputElement).value;
            if (isValidOverlayColor(value)) void commitVisual({ backgroundColor: value });
          },
        }),
        el('input', {
          type: 'range',
          class: 'settings-background-opacity-slider visual-slider',
          min: '0',
          max: '100',
          step: '1',
          value: String(Math.round(visuals.backgroundOpacity * 100)),
          'aria-label': 'Background opacity',
          oninput: (event: Event) => {
            const percent = Number((event.target as HTMLInputElement).value);
            visuals = { ...visuals, backgroundOpacity: percent / 100 };
            backgroundOpacityValue.textContent = `${percent}%`;
            updatePreview();
          },
          onchange: (event: Event) => void commitVisual({
            backgroundOpacity: Number((event.target as HTMLInputElement).value) / 100,
          }),
        }),
        backgroundOpacityValue,
      ]);
      const panelRow = visualCapability('background', visualRow('BG Color', backgroundControls, 'background'));
      if (panelRow) grid.append(panelRow);
    }

    // Row 3 - size and corner.
    const scaleValue = el('span', { class: 'settings-scale-value overlay-scale-value visual-value', text: `${Number(visuals.scale.toFixed(2))}x` });
    const scaleSlider = el('input', {
      type: 'range',
      class: 'settings-scale-slider overlay-scale-slider visual-slider',
      min: '0.5',
      max: '2',
      step: '0.25',
      value: String(visuals.scale),
      dataset: { overlayControl: 'scale' },
      'aria-label': 'Overlay size',
      oninput: (event: Event) => {
        const value = clampOverlayScale(Number((event.target as HTMLInputElement).value));
        visuals = { ...visuals, scale: value };
        scaleValue.textContent = `${Number(value.toFixed(2))}x`;
        updatePreview();
      },
      onchange: (event: Event) => void commitVisual({ scale: clampOverlayScale(Number((event.target as HTMLInputElement).value)) }),
    });
    const positionSelect = buildDropdown(visuals.position, OVERLAY_POSITIONS.map((position) => ({
      value: position,
      label: OVERLAY_POSITION_LABELS[position],
    })), {
      className: 'settings-position-select overlay-position-select visual-position',
      ariaLabel: 'Overlay position',
      onChange: (value) => void commitVisual({ position: value as OverlayPosition }),
    });
    const scaleControl = visualCapability('scale', scaleSlider);
    const positionControl = visualCapability('position', positionSelect);
    const layoutRow = visualRow('Layout', el('div', { class: 'visual-row-content visual-layout-row' }, [
      scaleControl,
      scaleValue,
      positionControl,
    ].filter((node): node is HTMLElement => node !== null)), 'layout');
    grid.append(layoutRow);

    // Row 4 - temperature units and the rare GPU list (a collapsed
    // disclosure), so the steady-state block stays four rows. The theme
    // control and the chip-name toggle are gone: the product is Arc only and
    // row labels own naming.
    const unitControl = createSegmentedControl<'C' | 'F'>({
      value: visuals.temperatureUnit,
      ariaLabel: 'Temperature unit',
      className: 'overlay-temperature-segmented',
      options: [
        { value: 'C', label: '°C' },
        { value: 'F', label: '°F' },
      ],
      onChange: (value) => void commitVisual({ temperatureUnit: value }),
    });
    const unitNode = visualCapability('units', unitControl.element);
    const availableKeys = host.devices.map((device) => device.key);
    const saved = (visuals.monitoredDeviceKeys ?? [])
      .map((key) => key.trim())
      .filter((key, index, keys) => availableKeys.includes(key) && keys.indexOf(key) === index);
    const selected = saved.length > 0 ? saved : availableKeys;
    const deviceOptions = el('div', { class: 'visual-gpu-options' }, host.devices.length > 0
      ? host.devices.map((device) => el('label', { class: 'boot-toggle overlay-device-toggle', title: device.name }, [
        el('input', {
          type: 'checkbox',
          class: 'settings-checkbox',
          dataset: { setting: 'overlayDeviceKeys', deviceKey: device.key },
          checked: selected.includes(device.key),
          onchange: (event: Event) => {
            const checked = (event.target as HTMLInputElement).checked;
            const next = checked
              ? [...new Set([...selected, device.key])]
              : selected.filter((key) => key !== device.key);
            if (next.length === 0) {
              (event.target as HTMLInputElement).checked = true;
              toast('info', 'Keep one GPU selected', 'The overlay needs at least one monitored GPU.');
              return;
            }
            void commitDeviceKeys(next);
          },
        }),
        el('span', { text: device.displayActive ? `${device.name} · display` : device.name }),
      ]))
      : [el('span', { class: 'settings-hint', text: 'No GPU devices detected' })]);
    const gpuPanel = el('div', { class: 'visual-gpu-panel', hidden: true }, [deviceOptions]);
    const gpuToggle = overlayCapability(renderer, 'device-keys') === 'hidden'
      ? null
      : el('button', {
        type: 'button',
        class: 'visual-gpu-toggle',
        text: 'GPUs',
        'aria-expanded': 'false',
        title: 'Choose which GPUs the overlay monitors',
        onClick: (event: Event) => {
          const button = event.currentTarget as HTMLButtonElement;
          const open = gpuPanel.hidden;
          gpuPanel.hidden = !open;
          button.setAttribute('aria-expanded', String(open));
        },
      });
    const displayRow = visualRow('Display', el('div', { class: 'visual-row-content visual-display-row' }, [
      unitNode,
      gpuToggle,
    ].filter((node): node is HTMLElement => node !== null)), 'display');
    grid.append(displayRow);

    visualsHost.append(grid, gpuPanel);
  }

  function buildPreviewHeader(): HTMLElement {
    previewBadge = el('span', { class: 'overlay-preview-badge', dataset: { state: 'sample' } });
    previewCaption = el('span', { class: 'overlay-preview-caption' });
    return el('div', { class: 'overlay-preview-head' }, [
      el('div', { class: 'overlay-preview-title' }, [
        el('h3', { class: 'overlay-editor-subtitle', text: 'Preview' }),
        previewCaption,
      ]),
      previewBadge,
    ]);
  }

  function buildPanelRow(label: string, values: string[]): HTMLElement {
    return el('div', { class: 'overlay-preview-row' }, [
      el('span', { class: 'overlay-preview-row-label', text: label }),
      el('span', { class: 'overlay-preview-row-values', text: values.join('  ') }),
    ]);
  }

  function buildPanelSection(category: OverlayRowCategory, model: ArcPowerPanelModel): HTMLElement | null {
    switch (category) {
      case 'fps': {
        const fragment = el('div', { class: 'overlay-preview-fps' });
        if (model.fpsTitle) {
          fragment.append(el('strong', { class: 'overlay-preview-section-title', text: model.fpsTitle }));
        }
        const summary = el('div', { class: 'overlay-preview-summary' });
        for (const item of model.summaryItems) {
          if (!item.enabled) continue;
          summary.append(el('div', { class: 'overlay-preview-summary-row' }, [
            el('span', { class: 'overlay-preview-row-label', text: item.label }),
            el('strong', { text: item.value }),
          ]));
        }
        if (summary.childElementCount > 0) fragment.append(summary);
        return fragment;
      }
      case 'frametime':
        return el('div', { class: 'overlay-preview-chart' }, [
          el('div', { class: 'overlay-preview-chart-heading' }, [
            el('span', { text: model.frametimeLabel }),
            el('strong', { text: model.frametimeValue }),
          ]),
          el('div', { class: 'overlay-preview-chart-plot', 'aria-hidden': 'true' }),
        ]);
      case 'cpu':
        return el('div', { class: 'overlay-preview-section-body' }, [
          el('strong', { class: 'overlay-preview-section-title', text: model.cpuTitle }),
          ...model.cpuRows.map((row) => buildPanelRow(row.label, row.values)),
        ]);
      case 'ram':
        return buildPanelRow(model.ram.label, [model.ram.value]);
      case 'gpu':
        return el('div', { class: 'overlay-preview-gpu' }, model.gpuSections.map((section) => el('div', {
          class: 'overlay-preview-gpu-section',
        }, [
          el('strong', { class: 'overlay-preview-section-title', text: section.title }),
          ...section.rows.map((row) => buildPanelRow(row.label, row.values)),
        ])));
      case 'vram':
        return el('div', { class: 'overlay-preview-gpu' }, model.gpuSections.map((section) => el('div', {
          class: 'overlay-preview-gpu-section',
        }, section.vramRows.map((row) => buildPanelRow(row.label, row.values)))));
      case 'api':
        return buildPanelRow(model.api.label, [model.api.value]);
      default:
        return null;
    }
  }

  function buildArcPowerPanel(data: OverlayEditorTelemetry): HTMLElement {
    const stats = dedupeOverlayStats(draftRows);
    // The GPU toggles are a live setting: the preview must drop the adapters
    // the user unchecked, exactly like the overlay's telemetry lanes do.
    const selectedKeys = visuals.monitoredDeviceKeys;
    const selected = selectedKeys && selectedKeys.length > 0
      ? data.gpuEntries.filter((entry) => !entry.key || selectedKeys.includes(entry.key))
      : data.gpuEntries;
    const gpuEntries = selected.length > 0 ? selected : data.gpuEntries;
    const gpuCount = Math.max(1, gpuEntries.length);
    const layout = arcpowerLayout({
      stats,
      gpuCount,
      rows: draftRows,
      scale: visuals.scale,
    });
    const model = arcpowerPanelModel({
      stats,
      fps: data.fps,
      api: data.fps.api,
      cpuSample: data.cpuSample,
      cpuHumanName: data.cpuName,
      cpuChipLabel: chipLabelCpu(data.cpuName),
      ramTotalBytes: data.ramTotalBytes,
      gpuEntries,
      chipNames: true,
      temperatureUnit: visuals.temperatureUnit,
      rowLabels: overlayRowLabels(draftRows),
    });
    const panel = el('div', {
      class: 'overlay-preview-panel',
      dataset: {
        stats: String(stats.length),
        sections: String(layout.sections.length),
        cpuRows: String(model.cpuRows.length),
      },
    });
    applyArcPowerPresentation(panel, resolveArcPowerPresentation({
      color: visuals.color,
      labelColor: visuals.labelColor,
      valueColor: visuals.valueColor,
      theme: 'classic',
      backgroundEnabled: true,
      backgroundColor: visuals.backgroundColor,
      backgroundOpacity: visuals.backgroundOpacity,
      scale: visuals.scale,
      position: visuals.position,
      temperatureUnit: visuals.temperatureUnit,
    }));
    const flow: ArcPowerSectionFlowEntry[] = [];
    for (const section of layout.sections) {
      if (!arcpowerPanelSectionVisible(section.category, model)) continue;
      const node = buildPanelSection(section.category, model);
      if (!node) continue;
      node.classList.add('overlay-preview-section');
      node.dataset.previewCategory = section.category;
      node.style.textAlign = section.align === 'left' ? '' : section.align;
      panel.append(node);
      flow.push({ block: node, gap: section.gap, offset: section.offset, flowBottom: section.flowBottom });
    }
    // The layout's top padding lets the first section use a negative Y offset;
    // the flow helper reserves positive Y and clamps middle negatives.
    panel.style.paddingTop = `${8 + layout.padTop}px`;
    applyArcPowerSectionFlow(panel, flow);
    if (panel.childElementCount === 0) {
      panel.append(el('p', { class: 'overlay-editor-empty', text: 'No metrics enabled.' }));
    }
    return panel;
  }

  /** One preview paint per animation frame, however many pushes land. */
  function schedulePreview(): void {
    if (previewFrame !== null) return;
    previewFrame = requestAnimationFrame(() => {
      previewFrame = null;
      updatePreview();
    });
  }

  function updatePreview(): void {
    if (!previewStage || !previewBadge) return;
    const surface = overlayPreviewSurface(renderer);
    const data = currentTelemetry();
    previewBadge.textContent = data.live ? 'LIVE TELEMETRY' : 'SAMPLE DATA';
    previewBadge.dataset.state = data.live ? 'live' : 'sample';
    previewBadge.title = data.live
      ? 'Real telemetry pushed by the app.'
      : 'No live sample yet - the preview uses clearly-marked sample values.';
    if (previewCaption) {
      previewCaption.textContent = surface === 'fixed-lines'
        ? 'RTSS · flat fixed-order lines from the publisher'
        : 'Arc Power Overlay · panel with your section plan';
    }
    // The host subscription drops the changed-slot set, so a value signature
    // is what distinguishes a real preview change from unrelated store churn.
    const signature = JSON.stringify([surface, draftRows, visuals, data]);
    if (signature === lastPreviewSignature) return;
    lastPreviewSignature = signature;
    clear(previewStage);
    previewStage.className = `overlay-preview-stage preview-position-${visuals.position}`;
    previewStage.style.setProperty('--overlay-preview-scale', String(visuals.scale));

    if (surface === 'fixed-lines') {
      const rtssGpus = data.gpuEntries.map((entry) => ({
        ...(entry.sample ?? {}),
        deviceName: entry.name ?? null,
        deviceKey: entry.key ?? null,
      }));
      const lines = overlayRtssPreviewLines({
        sample: data.sample,
        gpus: rtssGpus.length > 1 ? rtssGpus : null,
        cpuName: data.cpuName,
        fps: data.fps,
        stats: dedupeOverlayStats(draftRows),
        rows: draftRows,
        visuals: {
          position: visuals.position,
          scale: visuals.scale,
          color: visuals.color,
          labelColor: visuals.labelColor,
          valueColor: visuals.valueColor,
          temperatureUnit: visuals.temperatureUnit,
          chipNames: true,
          monitoredDeviceKeys: visuals.monitoredDeviceKeys,
        },
      });
      const surfaceHost = el('div', { class: 'overlay-preview-lines' }, lines.length > 0
        ? lines.map((line) => el('div', { class: 'overlay-preview-line', text: line.length > 0 ? line : ' ' }))
        : [el('p', { class: 'overlay-editor-empty', text: 'No metrics enabled.' })]);
      previewStage.append(surfaceHost);
      return;
    }

    previewStage.append(buildArcPowerPanel(data));
  }

  function paintEditor(): void {
    if (!editorHost) return;
    clear(editorHost);
    rowsHost = null;
    visualsHost = null;
    previewStage = null;
    previewBadge = null;
    previewCaption = null;
    // A new stage element means the cached signature no longer describes it.
    lastPreviewSignature = '';
    dirtyBadge = null;
    dirtyStatus = null;
    errorEl = null;
    saveButton = null;
    cancelButton = null;
    resetButton = null;
    if (!editing) {
      const active = doc?.layouts.find((layout) => layout.id === doc?.activeId) ?? null;
      if (active) {
        const sections = Array.isArray(active.rows) ? active.rows.length : 0;
        editorHost.append(el('div', {
          class: 'overlay-editor-placeholder overlay-editor-selected',
          dataset: { selectedLayout: active.id },
        }, [
          el('div', { class: 'overlay-editor-section-heading' }, [
            el('div', {}, [
              el('div', { class: 'overlay-layout-name-line' }, [
                el('h3', { class: 'overlay-editor-subtitle', text: active.name }),
                el('span', { class: 'overlay-value-badge', text: 'ACTIVE' }),
              ]),
              el('p', {
                class: 'card-note',
                text: `${sections} section${sections === 1 ? '' : 's'} · ${active.position} · ${Math.round(active.scale * 100)}% · active for the HUD`,
              }),
            ]),
            el('button', {
              type: 'button',
              class: 'btn btn-ghost btn-sm',
              text: 'Edit layout',
              dataset: { overlayAction: 'edit-selected-layout' },
              onClick: () => beginEdit(active),
            }),
          ]),
        ]));
      } else {
        editorHost.append(el('div', { class: 'overlay-editor-placeholder' }, [
          el('h3', { class: 'overlay-editor-subtitle', text: 'No layout selected' }),
          el('p', { class: 'card-note', text: 'Edit a saved layout, or create a new one to start from the current HUD.' }),
        ]));
      }
      placeShortcuts();
      return;
    }

    const nameInput = el('input', {
      type: 'text',
      class: 'overlay-layout-name',
      maxlength: '64',
      value: draftName,
      'aria-label': 'Layout name',
      dataset: { focusKey: 'layout-name' },
      oninput: (event: Event) => {
        draftName = (event.target as HTMLInputElement).value;
        updateDirty();
      },
    }) as HTMLInputElement;
    dirtyBadge = el('span', { class: 'overlay-value-badge overlay-dirty-badge', dataset: { state: 'clean' } });
    dirtyStatus = el('span', { class: 'overlay-editor-status', role: 'status', 'aria-live': 'polite' });
    const nameRow = el('div', { class: 'settings-row overlay-layout-name-row' }, [
      el('span', { class: 'settings-row-label', text: 'Name' }),
      el('div', { class: 'overlay-layout-name-control' }, [nameInput]),
    ]);

    previewStage = el('div', { class: 'overlay-preview-stage', 'aria-label': 'Overlay preview' });
    const preview = el('div', { class: 'overlay-preview' }, [
      el('div', { class: 'overlay-preview-guide', 'aria-hidden': 'true' }),
      buildPreviewHeader(),
      previewStage,
    ]);

    rowsHost = el('div', { class: 'overlay-row-editors' });
    visualsHost = el('div', { class: 'overlay-visuals' });

    errorEl = el('p', { class: 'overlay-editor-error', role: 'alert', hidden: true });
    resetButton = el('button', {
      type: 'button',
      class: 'btn btn-ghost',
      text: 'Reset',
      dataset: { overlayAction: 'reset-layout' },
      hidden: true,
      onClick: () => {
        if (!editing) return;
        draftName = editing.name;
        draftRows = cloneRows(editing.rows);
        removedRows = [];
        originalFingerprint = overlayDraftFingerprint(draftName, draftRows);
        confirmDiscard = false;
        saveError = null;
        paintEditor();
      },
    }) as HTMLButtonElement;
    saveButton = el('button', {
      type: 'button',
      class: 'btn btn-primary',
      text: 'Save layout',
      dataset: { overlayAction: 'save-layout' },
      onClick: () => void save(),
    }) as HTMLButtonElement;
    cancelButton = el('button', {
      type: 'button',
      class: 'btn btn-ghost',
      text: 'Cancel',
      dataset: { overlayAction: 'cancel-layout' },
      onClick: () => {
        if (!editing) return;
        if (!isDirty()) {
          closeEditor();
          return;
        }
        if (!confirmDiscard) {
          confirmDiscard = true;
          updateDirty();
          return;
        }
        closeEditor();
      },
    }) as HTMLButtonElement;

    editorHost.append(
      el('div', { class: 'overlay-editor-shell' }, [
        el('div', { class: 'overlay-editor-shell-head' }, [
          el('div', {}, [
            el('h3', { class: 'overlay-editor-subtitle', text: 'Layout editor' }),
            el('p', { class: 'card-note', text: 'One surface for the section plan, metrics, and visuals.' }),
          ]),
        ]),
        nameRow,
        preview,
        rowsHost,
        visualsHost,
        el('div', { class: 'overlay-editor-footer' }, [
          dirtyBadge,
          dirtyStatus,
          errorEl,
          el('div', { class: 'overlay-editor-footer-actions' }, [
            resetButton,
            cancelButton,
            saveButton,
          ]),
        ]),
      ]),
    );
    paintRows();
    paintVisuals();
    updatePreview();
    updateDirty();
    updateFooter();
    placeShortcuts();
  }

  paintShell();
  void load();

  return {
    element: root,
    destroy: () => {
      unsubscribe();
      if (previewFrame !== null) cancelAnimationFrame(previewFrame);
      previewFrame = null;
    },
  };
}
