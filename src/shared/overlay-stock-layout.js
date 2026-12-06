// The stock overlay plan. This is the layout a fresh install gets and the
// template the editor's "New layout" starts from. Existing saved layouts are
// never rewritten. Keep in lockstep with the Rust STOCK_ROWS constant and the
// renderer's stock-layout tests.

export const OVERLAY_STOCK_ROWS = Object.freeze([
  { id: 'cpu', stats: ['cpu-util', 'cpu-temp', 'cpu-power'], align: 'center', gap: 0, offset: { x: 0, y: 0 } },
  { id: 'gpu', stats: ['gpu-util', 'gpu-clock', 'gpu-temp', 'gpu-power'], align: 'center', gap: 0, offset: { x: 0, y: 0 } },
  { id: 'vram', stats: ['gpu-vram', 'gpu-vram-temp'], align: 'center', gap: 0, offset: { x: 0, y: 0 } },
  { id: 'ram', stats: ['memory-util'], align: 'center', gap: 0, offset: { x: 0, y: 0 } },
  { id: 'fps', stats: ['fps'], align: 'center', gap: 0, offset: { x: 0, y: 0 } },
  { id: 'frametime', stats: ['frametime'], align: 'center', gap: 0, offset: { x: 0, y: 0 } },
  { id: 'api', stats: ['api'], align: 'center', gap: 0, offset: { x: 0, y: 0 } },
]);

export const OVERLAY_STOCK_STATS = Object.freeze([
  'cpu-util', 'cpu-temp', 'cpu-power',
  'gpu-util', 'gpu-clock', 'gpu-temp', 'gpu-power',
  'gpu-vram', 'gpu-vram-temp',
  'memory-util',
  'fps', 'frametime', 'api',
]);
