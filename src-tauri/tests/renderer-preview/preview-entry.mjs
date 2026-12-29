// Preview entry: execute the real preload bridge first, then the real
// renderer app. Both are bundled together into one same-origin external
// script by stage.mjs using an esbuild alias for 'electron'.

import '../../../src/preload.cjs';
import '../../../src/renderer/app.ts';
