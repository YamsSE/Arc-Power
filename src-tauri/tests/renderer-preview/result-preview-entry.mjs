// The production view and stylesheet; fixture only, no preload or host.
import { createApplyFlyin, createRecoveryExit } from '../../../src/renderer/components/auto-oc-apply-flyin.ts';
import { createResultPreviewBackend, resultPreviewFixture } from './result-preview-fixture.mjs';

const backend = createResultPreviewBackend();
// The only exposed fixture bridge denies every channel including all writes.
window.arcPower = Object.freeze({ invoke: (...args) => backend.invoke(...args) });
let state = resultPreviewFixture('normal');
let view;
const update = () => { state = { ...state, leaveConfirmation: exit.confirmation }; view.update(state); };
const exit = createRecoveryExit(() => { state = { ...state, status: 'Fixture: no changes made.' }; update(); }, update);
view = createApplyFlyin({
  dismiss: () => {}, apply: () => { throw new Error('Fixture denies tuning writes'); },
  retryRestore: () => { throw new Error('Fixture denies recovery writes'); },
  resetDefaults: () => { throw new Error('Fixture denies recovery writes'); },
  retryApply: () => { throw new Error('Fixture denies tuning writes'); },
  leaveRecovery: () => exit.request(), cancelLeave: () => exit.cancel(),
});
document.getElementById('preview-root').append(view.layer);
window.__resultPreviewSetState = (name) => { state = resultPreviewFixture(name); exit.cancel(); view.update(state); view.show(); };
window.__resultPreviewDiagnostics = () => ({ deniedInvocations: backend.attempts.length });
window.__resultPreviewSetState('normal');
