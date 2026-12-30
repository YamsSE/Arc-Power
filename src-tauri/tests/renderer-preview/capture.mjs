#!/usr/bin/env node
// CLI entry point for the isolated renderer-preview screenshot harness.
// Requires explicit --allow-headless-edge. Prints the full JSON evidence report
// to stdout; exits nonzero on any failure.

import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseAndValidate } from './options.mjs';
import { runCapture } from './capture-lib.mjs';
import { runCopyMatrix } from './copy-matrix.mjs';
import { COPY_MATRIX_MODE } from './copy-matrix-manifest.mjs';

export async function main(argv = process.argv.slice(2)) {
  const options = parseAndValidate(argv);
  const report = options.mode === COPY_MATRIX_MODE ? await runCopyMatrix(options) : await runCapture(options);
  process.stdout.write(JSON.stringify(report, null, 2) + '\n');
  if (Array.isArray(report.failures) && report.failures.length > 0) process.exitCode = 1;
  return report;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => {
    process.stderr.write(`[renderer-preview] capture failed: ${error instanceof Error ? error.message : String(error)}\n`);
    process.exitCode = 1;
  });
}
