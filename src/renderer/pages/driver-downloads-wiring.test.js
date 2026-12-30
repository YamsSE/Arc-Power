import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const driverLibrary = readFileSync(new URL('./driver-library.ts', import.meta.url), 'utf8');
const dashboard = readFileSync(new URL('./dashboard.ts', import.meta.url), 'utf8');
const dialog = readFileSync(new URL('../components/intel-driver-update-dialog.ts', import.meta.url), 'utf8');

test('Driver Library derives its download action from the controller and cleans up on leave', () => {
  assert.match(driverLibrary, /import\s*\{[\s\S]*?clearDriverDownload,[\s\S]*?driverDownloadActiveLabel,[\s\S]*?getDriverDownload,[\s\S]*?isDriverDownloadActive,[\s\S]*?isDriverDownloadReady,[\s\S]*?subscribeDriverDownloads,[\s\S]*?\}\s*from '..\/driver-downloads.ts'/);
  assert.match(driverLibrary, /let driverLibraryDownloadUnsubscribe: \(\(\) => void\) \| null = null;/);
  assert.match(driverLibrary, /driverLibraryDownloadUnsubscribe\?\.\(\);\s*driverLibraryDownloadUnsubscribe = null;/, 'a re-render releases the previous subscription');
  assert.match(driverLibrary, /driverLibraryDownloadUnsubscribe = subscribeDriverDownloads\(\(\) => \{[\s\S]{0,160}?if \(!root\.isConnected\) return;[\s\S]{0,120}?refreshSelectedDownload\(\);/);

  const leave = driverLibrary.match(/leave\(\) \{([\s\S]*?)\n  \},/);
  assert.ok(leave, 'the page exposes leave()');
  assert.match(leave[1], /driverLibraryDownloadUnsubscribe\?\.\(\);/);
  assert.match(leave[1], /driverLibraryDownloadUnsubscribe = null;/);

  assert.match(driverLibrary, /const controllerState = releaseKind \? getDriverDownload\(releaseKind\) : null;/);
  assert.match(driverLibrary, /const activeDownload = matchingController && isDriverDownloadActive\(matchingController\) \? matchingController : null;/);
  assert.match(driverLibrary, /const controllerReady = matchingController !== null && isDriverDownloadReady\(matchingController\);/);
  assert.match(driverLibrary, /const readyDownload = downloaded \|\| controllerReady;/);
  assert.match(driverLibrary, /text: driverDownloadActiveLabel\(activeDownload\.percent\)/);
  assert.match(driverLibrary, /'aria-label': `View Intel driver download for version \$\{release\.version\}`/);
  assert.match(driverLibrary, /onClick: \(\) => openReleaseDialog\(release, false\)/, 'active action reopens the active dialog');
  assert.match(driverLibrary, /text: readyDownload \? 'Install downloaded driver' : 'Download and Install'/, 'idle copy stays unchanged for the copy matrix');
  assert.match(driverLibrary, /text: readyDownload \? 'Install downloaded driver' : 'Download and Install'[\s\S]{0,200}?onClick: \(\) => openReleaseDialog\(release, readyDownload\)/);
  assert.match(driverLibrary, /const result = await libraryApi\.intelDriverDownloadDelete\(releaseKind, release\.version\);[\s\S]{0,240}?clearDriverDownload\(releaseKind, release\.version\);/, 'deleting clears controller ready state');
  assert.doesNotMatch(driverLibrary, /intelDriverDownloadStart|onIntelDriverDownloadProgress|intelDriverDownloadCancel/, 'the page never talks to the download bridge directly');
  assert.doesNotMatch(driverLibrary, /writeFileSync|store\.set/, 'download state never touches the Store or disk');
});

test('Dashboard Intel notice subscribes per notice, shows active downloading, and keeps the install confirm transition', () => {
  assert.match(dashboard, /import\s*\{[\s\S]*?driverDownloadActiveLabel,[\s\S]*?getDriverDownload,[\s\S]*?isDriverDownloadActive,[\s\S]*?isDriverDownloadReady,[\s\S]*?markDriverDownloadInstalled,[\s\S]*?subscribeDriverDownloads,[\s\S]*?\}\s*from '..\/driver-downloads.ts'/);
  assert.match(dashboard, /intelDriverNoticeStops\.push\(subscribeDriverDownloads\(\(\) => \{/, 'notice subscription is registered for cleanup');
  assert.match(dashboard, /function clearIntelDriverNotices\(\): void \{\s*for \(const stop of intelDriverNoticeStops\.splice\(0\)\) stop\(\);/);
  assert.match(dashboard, /const controllerState = intelDriverDownloadStateFor\(entry\.kind, release\.version\);/);
  assert.match(dashboard, /if \(controllerState !== null && isDriverDownloadReady\(controllerState\)\) entry\.downloaded = true;/);
  assert.match(dashboard, /const active = controllerState !== null && isDriverDownloadActive\(controllerState\);/);
  assert.match(dashboard, /const action = active \? driverDownloadActiveLabel\(controllerState\.percent\) : intelDriverNoticeAction\(entry\.downloaded\);/);
  assert.match(dashboard, /if \(active \|\| !entry\.downloaded\) \{\s*openDownloadDialog\(\);\s*return;\s*\}/, 'active notice opens the seeded dialog instead of confirming/starting');
  assert.match(dashboard, /await confirmIntelDriverInstallTransition\(/, 'ready notice keeps the existing install confirm transition');
  assert.match(dashboard, /markDriverDownloadInstalled\(entry\.kind, release\.version\);/);
  assert.match(dashboard, /dataset: \{ downloadState: active \? 'active' : 'idle' \}/);
  assert.match(dashboard, /const button = entry\.content\.querySelector<HTMLButtonElement>\('\.intel-driver-update-button'\);/, 'active progress updates in place');
  assert.doesNotMatch(dashboard, /intelDriverDownloadStart|onIntelDriverDownloadProgress|intelDriverDownloadCancel/, 'the notice never starts or subscribes to downloads directly');
});

test('Dialog uses the controller for start/cancel and separates Continue in background from Cancel download', () => {
  assert.match(dialog, /import\s*\{[\s\S]*?cancelDriverDownload,[\s\S]*?getDriverDownload,[\s\S]*?isDriverDownloadActive,[\s\S]*?isDriverDownloadReady,[\s\S]*?markDriverDownloadInstalled,[\s\S]*?startDriverDownload,[\s\S]*?subscribeDriverDownloads,[\s\S]*?\}\s*from '..\/driver-downloads.ts'/);
  assert.match(dialog, /const continueBackground = el\('button', \{ class: 'btn', type: 'button', text: 'Continue in background', onClick: closeDialog \}\);/);
  assert.match(dialog, /const cancelDownload = el\('button', \{[\s\S]{0,100}?text: 'Cancel download',[\s\S]{0,80}?onClick: \(\) => cancelActiveDownload\(\)/);
  assert.match(dialog, /const cancelActiveDownload = async \(\) => \{\s*const pending = cancelDriverDownload\(kind\)\.catch\(\(\) => false\);\s*closeDialog\(\);\s*await pending;\s*\};/);
  assert.match(dialog, /const closeDialog = \(\) => \{[\s\S]{0,220}?root\.replaceChildren\(\);\s*\};/);
  assert.doesNotMatch(dialog.slice(dialog.indexOf('const closeDialog'), dialog.indexOf('const setButtonsDisabled')), /cancelDriverDownload|intelDriverDownloadCancel/, 'closing/continuing in background never cancels');
  assert.match(dialog, /const initial = getDriverDownload\(kind\);/);
  assert.match(dialog, /if \(initialMatch && isDriverDownloadActive\(initialMatch\)\) \{\s*downloaded = false;[\s\S]{0,80}?syncFromState\(initialMatch\);/);
  assert.match(dialog, /\} else if \(\(initialMatch && isDriverDownloadReady\(initialMatch\)\) \|\| downloaded\) \{/);
  assert.match(dialog, /acceptedIntelLicense: true/);
  assert.match(dialog, /await api\.intelDriverInstall\(kind, release\.version\);[\s\S]{0,80}?markDriverDownloadInstalled\(kind, release\.version\);\s*closeDialog\(\);/);
  assert.doesNotMatch(dialog, /intelDriverDownloadStart|intelDriverDownloadCancel|onIntelDriverDownloadProgress/, 'the dialog never calls the download bridge directly');
  assert.doesNotMatch(dialog, /class: 'modal-overlay' \}, \[[^\]]*onClick/, 'backdrop clicks stay non-dismissing');
});
