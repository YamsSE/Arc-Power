// Stage the real renderer + real preload bridge into a temporary preview
// directory with esbuild. The staged index.html keeps the repository CSP:
// only same-origin external scripts/styles are loaded; the fixture backend is
// bundled into the single external out/app.js.

import fs from 'node:fs/promises';
import fsSync from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import { HARNESS_DIR, REPO_ROOT, loadPreviewDataset, serializePreviewDatasetModule } from './dataset.mjs';

export const PREVIEW_BUNDLE_OUT = 'renderer/out/app.js';

async function copyRendererTree(repoRoot, stageDir) {
  const sourceRenderer = path.join(repoRoot, 'src', 'renderer');
  const targetRenderer = path.join(stageDir, 'renderer');
  await fs.cp(sourceRenderer, targetRenderer, {
    recursive: true,
    filter: (source) => {
      const relative = path.relative(sourceRenderer, source).replace(/\\/g, '/');
      if (/\.test\.(?:js|ts|mjs)$/.test(relative)) return false;
      if (relative === 'out' || relative.startsWith('out/')) return false;
      return true;
    },
  });
  await fs.cp(path.join(repoRoot, 'src', 'assets'), path.join(stageDir, 'assets'), { recursive: true });
}

export async function stagePreview({
  stageDir,
  repoRoot = REPO_ROOT,
  dataset = loadPreviewDataset({ repoRoot }),
}) {
  if (!stageDir || !path.isAbsolute(stageDir)) throw new Error('stagePreview requires an absolute stageDir');
  await fs.rm(stageDir, { recursive: true, force: true });
  await fs.mkdir(stageDir, { recursive: true });
  await copyRendererTree(repoRoot, stageDir);

  const generatedPath = path.join(path.dirname(stageDir), `preview-dataset-${process.pid}-${Date.now()}.mjs`);
  await fs.mkdir(path.dirname(generatedPath), { recursive: true });
  await fs.writeFile(generatedPath, serializePreviewDatasetModule(dataset), 'utf8');
  const outfile = path.join(stageDir, PREVIEW_BUNDLE_OUT);
  await fs.mkdir(path.dirname(outfile), { recursive: true });
  try {
    await build({
      absWorkingDir: repoRoot,
      entryPoints: [path.join(HARNESS_DIR, 'preview-entry.mjs')],
      outfile,
      bundle: true,
      format: 'iife',
      platform: 'browser',
      target: 'chrome109',
      alias: {
        electron: path.join(HARNESS_DIR, 'preview-electron-shim.mjs'),
        'arc-power-preview-dataset': generatedPath,
      },
      legalComments: 'none',
      logLevel: 'silent',
    });
  } finally {
    await fs.rm(generatedPath, { force: true }).catch(() => {});
  }

  const verification = await verifyStagedPreview(stageDir);
  const bundleStat = await fs.stat(outfile);
  return {
    stageDir,
    outfile,
    appJsBytes: bundleStat.size,
    verification,
  };
}

/**
 * Verify the staged index.html still carries the repository CSP and loads
 * only same-origin external scripts/styles; no inline script is introduced.
 */
export async function verifyStagedPreview(stageDir) {
  const indexPath = path.join(stageDir, 'renderer', 'index.html');
  const html = await fs.readFile(indexPath, 'utf8');
  const cspMatch = /<meta http-equiv="Content-Security-Policy" content="([^"]+)"/i.exec(html);
  if (!cspMatch) throw new Error('Staged index.html is missing the Content-Security-Policy meta tag');
  const csp = cspMatch[1];
  if (!/default-src 'self'/.test(csp) || !/script-src 'self'/.test(csp)) {
    throw new Error(`Staged CSP is not self-only for scripts: ${csp}`);
  }
  const scriptTags = [...html.matchAll(/<script\b([^>]*)>/gi)].map((match) => match[1]);
  if (scriptTags.length === 0) throw new Error('Staged index.html has no script tags');
  for (const attrs of scriptTags) {
    const srcMatch = /\bsrc="([^"]+)"/i.exec(attrs);
    if (!srcMatch) throw new Error(`Staged index.html contains an inline script tag: <script${attrs}>`);
    const src = srcMatch[1];
    if (/^(?:[a-z]+:)?\/\//i.test(src) || src.startsWith('http:') || src.startsWith('https:') || src.startsWith('file:')) {
      throw new Error(`Staged index.html loads a non-same-origin script: ${src}`);
    }
    const scriptPath = path.resolve(path.dirname(indexPath), src);
    if (!scriptPath.startsWith(path.resolve(stageDir))) throw new Error(`Script path escapes stage dir: ${src}`);
    if (!fsSync.existsSync(scriptPath)) throw new Error(`Staged script is missing: ${src}`);
  }
  const linkHrefs = [...html.matchAll(/<link\b[^>]*\bhref="([^"]+)"/gi)].map((match) => match[1]);
  for (const href of linkHrefs) {
    if (/^(?:https?:|file:)/i.test(href)) throw new Error(`Staged index.html references an external stylesheet/asset: ${href}`);
    if (href.startsWith('data:')) continue;
    const assetPath = path.resolve(path.dirname(indexPath), href);
    if (!assetPath.startsWith(path.resolve(stageDir))) throw new Error(`Asset path escapes stage dir: ${href}`);
    if (!fsSync.existsSync(assetPath)) throw new Error(`Staged asset is missing: ${href}`);
  }
  const bundlePath = path.join(stageDir, PREVIEW_BUNDLE_OUT);
  if (!fsSync.existsSync(bundlePath)) throw new Error('Staged preview bundle is missing');
  const bundle = await fs.readFile(bundlePath, 'utf8');
  if (!bundle.includes('arcPower')) throw new Error('Staged bundle does not appear to include the preload bridge');
  return {
    csp,
    scriptSrcs: scriptTags.map((attrs) => /\bsrc="([^"]+)"/i.exec(attrs)?.[1]).filter(Boolean),
    bundlePath: PREVIEW_BUNDLE_OUT,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const outArg = process.argv[2];
  const stageDir = outArg ? path.resolve(outArg) : await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-preview-stage-'));
  if (!outArg) {
    // Keep the manual CLI temp output isolated under temp; caller sees the path.
  }
  const result = await stagePreview({ stageDir });
  console.log(JSON.stringify({ stageDir: result.stageDir, appJsBytes: result.appJsBytes, verification: result.verification }, null, 2));
}
