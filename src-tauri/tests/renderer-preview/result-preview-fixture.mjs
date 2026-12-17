// Isolated result preview. No bridge channel is permitted in this scenario.
export const EVIDENCE_LABEL = 'renderer preview (fixture backend, software raster) — not native-host proof';
export function createResultPreviewBackend() {
  const attempts = [];
  return { attempts, async invoke(channel) {
    attempts.push(String(channel));
    throw new Error('Result preview fixture denied bridge channel: ' + String(channel));
  } };
}
export function resultPreviewFixture(name) {
  const comparison = {
    rows: [
      { id: 'vf', label: 'Voltage', stock: '0 mV', exact: '−70 mV', safe: '−60 mV', safeUnchanged: false, applicable: true },
      { id: 'vram', label: 'VRAM clock', stock: '2250 MHz', exact: '2400 MHz', safe: '2375 MHz', safeUnchanged: false, applicable: true },
    ],
    safeNotes: ['Not re-tested.'], safeAvailable: true, safeDisabledReason: null,
  };
  const common = { mode: 'vf', comparison, outcome: 'pending', status: '', error: null, preview: false,
    profileActive: false, leaveConfirmation: false, errorKind: 'none' };
  if (name === 'normal') return common;
  if (name === 'recovery') return { ...common, outcome: 'error', errorKind: 'restore-failed',
    error: 'Automatic restore is unavailable because exclusive access cannot be verified. Settings remain unverified and the recovery journal was retained. Leave for recovery to exit without changes; the next boot may attempt recovery, whose safety is unverified.' };
  if (name === 'busy') return { ...common, outcome: 'applying', status: 'Applying…' };
  throw new Error('Unknown result preview state: ' + name);
}
