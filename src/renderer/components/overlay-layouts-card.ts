// Overlay layout v2 editor (Monitoring > Overlay view).
//
// The card owns the saved layouts and an in-place editor. The preview renders
// the same overlayLines() text and .overlay-line markup as the HUD, rows drag
// on the 8 px margin grid, and Save hands the document to overlay-layout-save
// (the store re-validates and clamps every field).

import { el, clear } from '../dom.ts';
import { api } from '../ipc.ts';
import { toast } from './toast.ts';
import type { OverlayLayout, OverlayLayoutsEnvelope } from '../types.ts';
import { OVERLAY_ROW_CATEGORIES, OVERLAY_STAT_LABELS, overlayLines } from '../pure/overlay.ts';
import type { OverlayRow, OverlayRowAlign, OverlayRowCategory } from '../pure/overlay.ts';
import {
  addOverlayRow,
  addOverlayRowStat,
  clampOverlayOffset,
  moveOverlayRow,
  overlayRowCategories,
  removeOverlayRow,
  removeOverlayRowStat,
  rowsFromStats,
  setOverlayRowAlign,
  setOverlayRowGap,
  snapOverlayOffset,
  unusedOverlayStats,
} from '../pure/overlay-layout-editor.ts';

export interface OverlayLayoutBasis {
  stats: string[];
  position: OverlayLayout['position'];
  scale: number;
  backgroundEnabled: boolean;
  backgroundColor: string;
  backgroundOpacity: number;
  advancedPosition: OverlayLayout['advancedPosition'];
}

const DEMO_SAMPLE = {
  cpuUtilPct: 42, cpuFreqMhz: 4300, cpuTempC: 61, cpuPowerW: 88,
  memoryUsedBytes: 12.4e9, gpuUtilPct: 97, gpuClockMhz: 2650,
  gpuVoltageV: 0.95, tempC: 68, powerW: 165, gpuMemUsedBytes: 9.1e9,
  memClockMhz: 9500, vramTempC: 74, fanRpm: [1800],
};

const CATEGORY_LABELS: Record<OverlayRowCategory, string> = {
  fps: 'FPS', cpu: 'CPU', ram: 'RAM', gpu: 'GPU', vram: 'VRAM', api: 'API',
};

function demoLine(category: OverlayRowCategory, stats: string[]): string {
  const lines = overlayLines(DEMO_SAMPLE, 144, stats, 120, 180, 'D3D12', 141, 101, 12.4e9);
  const byCategory: Record<OverlayRowCategory, string> = {
    fps: lines.fpsLine, cpu: lines.cpuLine, ram: lines.memoryLine,
    gpu: lines.gpuLine, vram: lines.vramLine, api: lines.apiLine,
  };
  return byCategory[category];
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function createOverlayLayoutsCard(basis: () => OverlayLayoutBasis, onApplied: () => void): HTMLElement {
  const card = el('section', { class: 'card settings-card overlay-layouts-card' });
  let doc: OverlayLayoutsEnvelope | null = null;
  let loadError: string | null = null;
  let busy = false;
  let editing: OverlayLayout | null = null;
  let draftName = '';
  let pendingDelete: string | null = null;

  function dedupeStats(rows: readonly OverlayRow[]): string[] {
    const seen = new Set<string>();
    const stats: string[] = [];
    for (const row of rows) for (const stat of row.stats) if (!seen.has(stat)) { seen.add(stat); stats.push(stat); }
    return stats;
  }

  function applyRows(rows: OverlayRow[]): void {
    if (!editing) return;
    editing = { ...editing, rows, stats: dedupeStats(rows) };
    paint();
  }

  function draftFromBasis(): OverlayLayout {
    const current = basis();
    const count = doc?.layouts.length ?? 0;
    return {
      id: 'custom-' + Date.now().toString(36),
      name: 'Layout ' + (count + 1),
      layoutVersion: 2,
      position: current.position,
      scale: current.scale,
      theme: 'arc',
      stats: [...current.stats],
      rows: rowsFromStats(current.stats),
      deviceKeys: null,
      background: { enabled: current.backgroundEnabled, color: current.backgroundColor, opacity: current.backgroundOpacity },
      advancedPosition: current.advancedPosition,
    };
  }

  function beginEdit(layout: OverlayLayout): void {
    editing = {
      ...layout,
      rows: Array.isArray(layout.rows) && layout.rows.length > 0
        ? layout.rows.map((row) => ({ ...row, offset: { ...row.offset }, stats: [...row.stats] }))
        : rowsFromStats(layout.stats),
    };
    draftName = layout.name;
    pendingDelete = null;
    paint();
  }

  async function load(): Promise<void> {
    loadError = null;
    busy = true;
    paint();
    try {
      if (typeof api.overlayLayoutsList !== 'function') throw new Error('Overlay layouts are unavailable in this build.');
      doc = await api.overlayLayoutsList();
    } catch (error) {
      loadError = message(error);
    }
    busy = false;
    paint();
  }

  async function save(): Promise<void> {
    if (!editing || busy) return;
    busy = true;
    paint();
    try {
      doc = await api.overlayLayoutSave({ ...editing, name: draftName.trim() || editing.name });
      editing = null;
      toast('success', 'Overlay layout saved', 'The HUD applies the selected layout the next time settings are applied.');
      onApplied();
    } catch (error) {
      toast('error', 'Overlay layout could not be saved', message(error));
    }
    busy = false;
    paint();
  }

  async function use(id: string): Promise<void> {
    if (busy) return;
    busy = true;
    paint();
    try {
      doc = await api.overlayLayoutSelect(id);
      toast('success', 'Overlay layout applied', 'The HUD re-renders with the selected rows.');
      onApplied();
    } catch (error) {
      toast('error', 'Overlay layout could not be applied', message(error));
    }
    busy = false;
    paint();
  }

  async function remove(id: string): Promise<void> {
    if (busy) return;
    if (pendingDelete !== id) { pendingDelete = id; paint(); return; }
    busy = true;
    paint();
    try {
      doc = await api.overlayLayoutDelete(id);
      pendingDelete = null;
      toast('success', 'Overlay layout deleted', 'The remaining layouts are unchanged.');
      onApplied();
    } catch (error) {
      toast('error', 'Overlay layout could not be deleted', message(error));
    }
    busy = false;
    paint();
  }

  function attachDrag(block: HTMLElement, row: OverlayRow): void {
    block.addEventListener('pointerdown', (event: PointerEvent) => {
      if (event.button !== 0 || busy) return;
      event.preventDefault();
      const origin = { ...row.offset };
      const startX = event.clientX;
      const startY = event.clientY;
      let latest = origin;
      block.setPointerCapture(event.pointerId);
      block.classList.add('dragging');
      const move = (moveEvent: PointerEvent): void => {
        latest = clampOverlayOffset(snapOverlayOffset({
          x: origin.x + moveEvent.clientX - startX,
          y: origin.y + moveEvent.clientY - startY,
        }));
        block.style.transform = 'translate(' + latest.x + 'px, ' + latest.y + 'px)';
      };
      const finish = (): void => {
        block.removeEventListener('pointermove', move);
        block.removeEventListener('pointerup', finish);
        block.removeEventListener('pointercancel', finish);
        block.classList.remove('dragging');
        if (latest.x === origin.x && latest.y === origin.y) return;
        if (editing) applyRows(editing.rows.map((item) => item.id === row.id ? { ...item, offset: latest } : item));
      };
      block.addEventListener('pointermove', move);
      block.addEventListener('pointerup', finish);
      block.addEventListener('pointercancel', finish);
    });
  }

  function renderEditor(layout: OverlayLayout): HTMLElement {
    const nameInput = el('input', {
      class: 'settings-input overlay-layout-name', type: 'text', maxlength: '64',
      value: draftName, 'aria-label': 'Layout name',
      oninput: (event: Event) => { draftName = (event.target as HTMLInputElement).value; },
    }) as HTMLInputElement;
    const preview = el('div', { class: 'overlay-preview', 'aria-label': 'Overlay layout preview' });
    const stage = el('div', { class: 'overlay-preview-stage' });
    for (const row of layout.rows) {
      const block = el('div', { class: 'overlay-preview-row', dataset: { rowId: row.id }, title: 'Drag to offset this row on the 8 px grid' });
      block.style.textAlign = row.align;
      block.style.marginTop = row.gap > 0 ? row.gap + 'px' : '';
      if (row.offset.x !== 0 || row.offset.y !== 0) block.style.transform = 'translate(' + row.offset.x + 'px, ' + row.offset.y + 'px)';
      const categories = overlayRowCategories(row);
      if (categories.length === 0) block.append(el('div', { class: 'overlay-line overlay-line-empty', text: '(empty row)' }));
      for (const category of categories) block.append(el('div', { class: 'overlay-line', text: demoLine(category, row.stats) }));
      attachDrag(block, row);
      stage.append(block);
    }
    preview.append(stage);

    const rowsEl = el('div', { class: 'overlay-row-editors' });
    layout.rows.forEach((row, index) => {
      const chips = el('div', { class: 'overlay-row-stats' });
      for (const stat of row.stats) {
        chips.append(el('span', { class: 'overlay-row-chip' }, [
          el('span', { text: OVERLAY_STAT_LABELS[stat] ?? stat }),
          el('button', { type: 'button', 'aria-label': 'Remove ' + (OVERLAY_STAT_LABELS[stat] ?? stat), text: '×', onClick: () => applyRows(removeOverlayRowStat(layout.rows, row.id, stat)) }),
        ]));
      }
      const unused = unusedOverlayStats(layout.rows);
      const addSelect = el('select', { class: 'settings-select overlay-row-add', 'aria-label': 'Add a stat to this row' }, [
        el('option', { value: '', text: 'Add stat…' }),
        ...unused.map((stat) => el('option', { value: stat, text: OVERLAY_STAT_LABELS[stat] ?? stat })),
      ]) as HTMLSelectElement;
      addSelect.addEventListener('change', () => {
        if (!addSelect.value) return;
        applyRows(addOverlayRowStat(layout.rows, row.id, addSelect.value));
      });
      chips.append(addSelect);
      const alignSelect = el('select', { class: 'settings-select', 'aria-label': 'Row alignment', value: row.align }, [
        el('option', { value: 'left', text: 'Left' }),
        el('option', { value: 'center', text: 'Center' }),
        el('option', { value: 'right', text: 'Right' }),
      ]) as HTMLSelectElement;
      alignSelect.addEventListener('change', () => applyRows(setOverlayRowAlign(layout.rows, row.id, alignSelect.value as OverlayRowAlign)));
      const gapInput = el('input', { class: 'settings-number', type: 'number', min: '0', max: '64', step: '1', value: String(row.gap), 'aria-label': 'Gap above this row in pixels' }) as HTMLInputElement;
      gapInput.addEventListener('change', () => applyRows(setOverlayRowGap(layout.rows, row.id, Number(gapInput.value))));
      const offsetInput = (axis: 'x' | 'y'): HTMLInputElement => {
        const input = el('input', { class: 'settings-number', type: 'number', step: '8', value: String(row.offset[axis]), 'aria-label': 'Offset ' + axis + ' in pixels' }) as HTMLInputElement;
        input.addEventListener('change', () => {
          const value = Math.round(Number(input.value) / 8) * 8;
          const offset = clampOverlayOffset({ ...row.offset, [axis]: Number.isFinite(value) ? value : 0 });
          applyRows(layout.rows.map((item) => item.id === row.id ? { ...item, offset } : item));
        });
        return input;
      };
      rowsEl.append(el('div', { class: 'overlay-row-editor' }, [
        el('div', { class: 'overlay-row-editor-head' }, [
          el('span', { class: 'overlay-row-title', text: 'Row ' + (index + 1) }),
          el('div', { class: 'overlay-layout-actions' }, [
            el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: '↑', 'aria-label': 'Move row up', disabled: index === 0, onClick: () => applyRows(moveOverlayRow(layout.rows, row.id, -1)) }),
            el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: '↓', 'aria-label': 'Move row down', disabled: index === layout.rows.length - 1, onClick: () => applyRows(moveOverlayRow(layout.rows, row.id, 1)) }),
            el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: 'Remove', disabled: layout.rows.length <= 1, onClick: () => applyRows(removeOverlayRow(layout.rows, row.id)) }),
          ]),
        ]),
        el('div', { class: 'overlay-row-controls' }, [
          el('label', { class: 'overlay-row-control' }, [el('span', { text: 'Align' }), alignSelect]),
          el('label', { class: 'overlay-row-control' }, [el('span', { text: 'Gap' }), gapInput]),
          el('label', { class: 'overlay-row-control' }, [el('span', { text: 'X' }), offsetInput('x')]),
          el('label', { class: 'overlay-row-control' }, [el('span', { text: 'Y' }), offsetInput('y')]),
        ]),
        chips,
      ]));
    });

    const taken = new Set(layout.rows.flatMap((row) => overlayRowCategories(row)));
    const free = OVERLAY_ROW_CATEGORIES.filter((category) => !taken.has(category));
    const addCategory = el('select', { class: 'settings-select', 'aria-label': 'Add a HUD row' }, [
      el('option', { value: '', text: 'Add row…' }),
      ...free.map((category) => el('option', { value: category, text: CATEGORY_LABELS[category] })),
    ]) as HTMLSelectElement;
    addCategory.addEventListener('change', () => {
      if (!addCategory.value) return;
      applyRows(addOverlayRow(layout.rows, addCategory.value as OverlayRowCategory));
    });

    return el('div', { class: 'overlay-layout-editor' }, [
      el('div', { class: 'settings-row overlay-layout-name-row' }, [
        el('span', { class: 'settings-row-label', text: 'Name' }), nameInput,
      ]),
      preview,
      el('p', { class: 'card-note', text: 'Drag a row in the preview to offset it on the 8 px grid. The dashed line is the safe margin.' }),
      rowsEl,
      el('div', { class: 'overlay-layout-add-row' }, [addCategory]),
      el('div', { class: 'overlay-layout-footer' }, [
        el('button', { type: 'button', class: 'btn btn-primary', text: busy ? 'Saving…' : 'Save layout', disabled: busy, onClick: () => void save() }),
        el('button', { type: 'button', class: 'btn btn-ghost', text: 'Cancel', disabled: busy, onClick: () => { editing = null; pendingDelete = null; paint(); } }),
      ]),
    ]);
  }

  function paint(): void {
    clear(card);
    card.append(el('div', { class: 'overlay-card-heading' }, [
      el('div', {}, [
        el('h2', { class: 'card-title', text: 'Layouts' }),
        el('p', { class: 'card-note', text: 'Arrange the HUD lines, offset rows on an 8 px grid, and keep several named layouts.' }),
      ]),
    ]));
    if (loadError) {
      card.append(
        el('p', { class: 'text-error', text: loadError }),
        el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: 'Retry', onClick: () => void load() }),
      );
      return;
    }
    if (editing) { card.append(renderEditor(editing)); return; }
    if (!doc) { card.append(el('p', { class: 'card-note', text: 'Loading layouts…' })); return; }
    const list = el('div', { class: 'overlay-layouts-list' });
    for (const layout of doc.layouts) {
      const active = layout.id === doc.activeId;
      list.append(el('div', { class: 'overlay-layout-row' }, [
        el('div', { class: 'overlay-layout-row-copy' }, [
          el('strong', { text: layout.name }),
          el('small', { text: (layout.rows?.length ?? 0) + ' rows · ' + layout.position + ' · ' + Math.round(layout.scale * 100) + '%' }),
        ]),
        el('div', { class: 'overlay-layout-actions' }, [
          active ? el('span', { class: 'overlay-value-badge', text: 'ACTIVE' }) : null,
          el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: 'Use', disabled: active || busy, onClick: () => void use(layout.id) }),
          el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: 'Edit', disabled: busy, onClick: () => beginEdit(layout) }),
          el('button', {
            type: 'button', class: 'btn btn-ghost btn-sm',
            text: pendingDelete === layout.id ? 'Confirm delete' : 'Delete',
            disabled: doc.layouts.length <= 1 || busy,
            onClick: () => void remove(layout.id),
          }),
        ]),
      ]));
    }
    card.append(
      list,
      el('div', { class: 'overlay-layout-footer' }, [
        el('button', { type: 'button', class: 'btn btn-primary btn-sm', text: 'New layout', disabled: busy, onClick: () => beginEdit(draftFromBasis()) }),
      ]),
      el('p', { class: 'card-note', text: 'Layouts saved before row editing open as the six-line stack and migrate when saved.' }),
    );
  }

  void load();
  return card;
}
