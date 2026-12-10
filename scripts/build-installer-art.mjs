#!/usr/bin/env node
// Build the installer's header and sidebar bitmaps at the exact pixel size the
// wizard controls take at each supported system DPI.
//
// Why variants exist: MUI2's default MUI_HEADERIMAGE_BITMAP_STRETCH is
// FitControl, which emits SetBrandingImage /RESIZETOFIT. The NSIS runtime then
// does GetClientRect and LoadImage(..., fitw*right, fith*bottom) (exec.c),
// stretching the bitmap into the control with no filtering, x and y
// independently. The controls are 100x35 and 109x193 dialog units; their pixel
// size follows the dialog font's DLU base, which is Segoe UI 9 here because
// build/setup.nsi calls SetFont before MUI2. A single authored bitmap is
// therefore resampled at most scalings. One bitmap per DPI keeps every pixel on
// the pixel grid.
//
// The artwork is laid out at the target size from the brand vectors, never
// upscaled from a PNG: each variant's strokes and antialiasing ramps are native
// to its size. All variants are rendered in one headless-Edge document, each at
// its final pixel size, and cropped out of the single screenshot.
//
// Output is 24bpp BMP (no alpha), plus build/generated/installer-art.nsh, the
// level table build/setup.nsi selects from at runtime.

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { inflateSync } from 'node:zlib';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const brandingDir = path.join(projectRoot, 'docs', 'branding');
const includePath = path.join(projectRoot, 'build', 'generated', 'installer-art.nsh');
const renderDir = path.join(process.env.TEMP || process.env.TMP || projectRoot, 'arc-power-installer-art');

// The historical pair is frozen: build/installerHeader.bmp (150x57) and
// build/installerSidebar.bmp (164x314) are MUI's compile-time images and the
// fail-closed fallback. Nothing here rewrites them.
const HEADER_BASE = { w: 150, h: 57 };
const SIDEBAR_BASE = { w: 164, h: 314 };

// Extra navy pixels past the target edge. The static controls are top-left
// aligned (no SS_CENTERIMAGE), so an oversized bitmap is clipped at the right
// and bottom; if the control is a pixel or two larger than the artwork, these
// pixels are what the user sees instead of the dialog's white background.
const BLEED = 2;
const SHEET_GAP = 4;

// Control sizes, in whole pixels, for the system DPIs Windows offers that this
// setup supports. The wizard's two branding statics are 100x35 (header, control
// 1046) and 109x193 (welcome and finish sidebar) dialog units. The dialog
// manager converts dialog units from the dialog font's base unit:
// MulDiv(dlu, base, 4) horizontally and MulDiv(dlu, base, 8) vertically, where
// base is the average character width of "A..Za..z" and the font's cell height.
// The rows below are that mapping's output, not a ratio applied to the 96 DPI
// row:
//
//   dpi   font   base    header    sidebar   source
//    96   12px   7x15    175x66    191x362   measured
//   120   15px   8x20    200x88    218x483   measured
//   144   18px  10x25    250x109   273x603   derived, see below
//   168   21px  12x30    300x131   327x724   measured
//   192   24px  13x32    325x140   354x772   measured
//
// How the measured rows were obtained: the IDD_INST template of a compiled
// setup (resource 105: 331x222 DLU, DS_SETFONT "Segoe UI" 9, control 1046
// declared at 100x35) is loaded with LoadLibraryEx/FindResource, its font point
// size is rewritten to the point size that yields the target DPI's pixel height
// at the 96 DPI host, and the dialog is created hidden in a per-monitor-v2-aware
// process. The client rects of control 1046 and of a 109x193 static then come
// from the dialog manager itself (CreateDialogIndirectParam/GetClientRect). The
// 96 DPI row comes out at 175x66 / 191x362, exactly what the shipped art
// assumes, which is the calibration; 120, 168 and 192 are measured the same way
// (15px = pt 11, 21px = pt 16, 24px = pt 18 at a 96 DPI host).
//
// 144 DPI is the one row a 96 DPI host cannot ask for: 9pt at 144 DPI is an 18px
// font, a dialog template can only name whole points, and at 96 DPI 13pt builds
// a 17px font and 14pt a 19px one. WM_SETFONT does not help - the dialog manager
// keeps the base unit it derived at creation (verified: MapDialogRect and the
// child rects do not move). The row is therefore derived from the rule above
// after validating it against 15 measured point sizes (it reproduced every one
// exactly), using GDI metrics of the wizard's own font at -18px: 9.96 average
// character width -> base 10, cell height 25. Treat it as derived, not measured;
// the 17px and 19px rows measure 225x101 and 275x109, so a different base unit
// would show up as a whole step of 25px, not as a pixel.
const LEVELS = [
  { dpi: 96, header: [175, 66], sidebar: [191, 362], note: '100% scaling, measured' },
  { dpi: 120, header: [200, 88], sidebar: [218, 483], note: '125% scaling, measured' },
  { dpi: 144, header: [250, 109], sidebar: [273, 603], note: '150% scaling, derived' },
  { dpi: 168, header: [300, 131], sidebar: [327, 724], note: '175% scaling, measured' },
  { dpi: 192, header: [325, 140], sidebar: [354, 772], note: '200% scaling, measured' }
];

// ---------------------------------------------------------------------------
// Brand vectors. The mark is taken whole from Arc-Power-Mark.svg; the wordmark
// is the white lettering path of Arc-Power-Main-Logo.svg, whose bounding box is
// fixed in the file (measured with getBBox: x=371.743 y=88.549 w=957.701
// h=114.231).
// ---------------------------------------------------------------------------
const WORDMARK_BOX = { x: 371.7431640625, y: 88.54887390136719, w: 957.7008056640625, h: 114.23100280761719 };

function readVectors() {
  const markSvg = readFileSync(path.join(brandingDir, 'Arc-Power-Mark.svg'), 'utf8');
  const logo = readFileSync(path.join(brandingDir, 'Arc-Power-Main-Logo.svg'), 'utf8');
  const markInner = markSvg.replace(/^[\s\S]*?<svg[^>]*>/, '').replace(/<\/svg>\s*$/, '');
  if (!/url\(#leftBlue\)/.test(markInner)) throw new Error('Arc-Power-Mark.svg lost its gradients');
  if (markInner.includes('viewBox')) throw new Error('Arc-Power-Mark.svg changed shape; expected defs + paths only');
  // Namespace the mark's gradient ids so they cannot collide with anything else
  // on the page.
  const mark = markInner.replace(/id="/g, 'id="arcmark-').replace(/url\(#/g, 'url(#arcmark-');
  const lettering = logo.match(/<path fill="#FFFFFF" fill-rule="evenodd" d="([^"]+)"/);
  if (!lettering) throw new Error('Arc-Power-Main-Logo.svg lost its white lettering path');
  return { mark, lettering: lettering[1] };
}

const hex = (value) => '#' + value.map((n) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, '0')).join('');

// Background and accent samples taken from the frozen 150x57 / 164x314 art. y is
// in the base art's pixels; stops() converts to gradient offsets.
const HEADER_BG = [[0, [0x17, 0x32, 0x4c]], [7, [0x17, 0x31, 0x4a]], [14, [0x15, 0x30, 0x48]],
  [21, [0x15, 0x2d, 0x45]], [28, [0x14, 0x2b, 0x42]], [35, [0x11, 0x29, 0x3e]],
  [42, [0x10, 0x26, 0x3b]], [49, [0x0e, 0x23, 0x37]], [56, [0x0d, 0x1f, 0x31]]];
const SIDEBAR_BG = [[0, [0x15, 0x2c, 0x43]], [20, [0x14, 0x2e, 0x46]], [60, [0x16, 0x30, 0x48]],
  [100, [0x15, 0x2f, 0x46]], [160, [0x11, 0x28, 0x3e]], [200, [0x0e, 0x1d, 0x32]],
  [250, [0x0c, 0x1a, 0x2b]], [300, [0x0b, 0x18, 0x28]], [313, [0x0a, 0x17, 0x27]]];
const HEADER_STRIP = [[0, [0x89, 0xd8, 0xf8]], [8, [0x79, 0xd1, 0xf7]], [16, [0x6a, 0xc9, 0xf7]],
  [24, [0x5a, 0xc2, 0xf7]], [28, [0x51, 0xb4, 0xea]], [32, [0x48, 0x9f, 0xd6]],
  [36, [0x3e, 0x8b, 0xc2]], [40, [0x35, 0x77, 0xaf]], [44, [0x2c, 0x62, 0x9b]],
  [48, [0x22, 0x4d, 0x85]], [52, [0x18, 0x36, 0x5f]], [56, [0x0e, 0x1f, 0x35]]];
const SIDEBAR_STRIP = [[0, [0x85, 0xd1, 0xf0]], [20, [0x7e, 0xce, 0xf0]], [40, [0x76, 0xcb, 0xf0]],
  [60, [0x6f, 0xc7, 0xf0]], [80, [0x67, 0xc4, 0xf0]], [100, [0x60, 0xc1, 0xf0]],
  [120, [0x59, 0xbd, 0xf0]], [140, [0x50, 0xb3, 0xe9]], [160, [0x48, 0xa1, 0xd8]],
  [180, [0x41, 0x8f, 0xc6]], [200, [0x38, 0x7b, 0xb2]], [220, [0x30, 0x69, 0xa0]],
  [240, [0x27, 0x56, 0x8d]], [260, [0x1f, 0x44, 0x76]], [280, [0x17, 0x33, 0x58]],
  [300, [0x10, 0x23, 0x3b]], [313, [0x0a, 0x17, 0x28]]];

function stops(samples, span) {
  return samples.map(([y, rgb]) => `<stop offset="${(y / span).toFixed(6)}" stop-color="${hex(rgb)}"/>`).join('');
}

// Glow measured as the difference between the center column and the dark edge
// column of the frozen art. One soft, wide ellipse is enough.
const GLOWS = {
  header: { cx: 0.30, cy: 0.49, rx: 0.62, ry: 0.62, color: '#276187', alpha: 0.35 },
  sidebar: { cx: 0.49, cy: 0.51, rx: 0.55, ry: 0.64, color: '#20507a', alpha: 0.40 }
};

function layout(kind, targetW, targetH) {
  const s = targetW / (kind === 'header' ? HEADER_BASE.w : SIDEBAR_BASE.w);
  const stripW = Math.max(2, Math.round(3 * s));
  const wordScale = WORDMARK_BOX.h / WORDMARK_BOX.w;
  if (kind === 'header') {
    const markW = 39 * s;
    const wordW = 75 * s;
    const wordH = wordW * wordScale;
    return {
      s, stripW,
      mark: { x: 14 * s, y: (targetH - markW * 254 / 347) / 2, w: markW, h: markW * 254 / 347 },
      word: { x: 64 * s, y: (targetH - wordH) / 2, w: wordW, h: wordH },
      divider: null
    };
  }
  const markW = 89 * s;
  const wordW = 114 * s;
  const wordH = wordW * wordScale;
  const wordCenter = 0.5216 * targetH;
  return {
    s, stripW,
    mark: { x: (targetW - markW) / 2, y: 0.2166 * targetH, w: markW, h: markW * 254 / 347 },
    word: { x: (targetW - wordW) / 2, y: wordCenter - wordH / 2, w: wordW, h: wordH },
    divider: { x: 66 * s, y: 0.586 * targetH, w: 31 * s, h: Math.max(2, Math.round(3 * s)) }
  };
}

function buildSvg(kind, vectors, targetW, targetH) {
  const bitmapW = targetW + BLEED;
  const bitmapH = targetH + BLEED;
  const bg = kind === 'header' ? HEADER_BG : SIDEBAR_BG;
  const strip = kind === 'header' ? HEADER_STRIP : SIDEBAR_STRIP;
  const span = kind === 'header' ? 56 : 313;
  const glow = GLOWS[kind];
  const l = layout(kind, targetW, targetH);
  const box = WORDMARK_BOX;

  const divider = l.divider
    ? `<rect x="${l.divider.x.toFixed(2)}" y="${l.divider.y.toFixed(2)}" width="${l.divider.w.toFixed(2)}" height="${l.divider.h.toFixed(2)}" fill="url(#divider)"/>`
    : '';

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${bitmapW}" height="${bitmapH}" viewBox="0 0 ${bitmapW} ${bitmapH}" shape-rendering="geometricPrecision">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">${stops(bg, span)}</linearGradient>
    <radialGradient id="glow">
      <stop offset="0" stop-color="${glow.color}" stop-opacity="${glow.alpha}"/>
      <stop offset="0.55" stop-color="${glow.color}" stop-opacity="${(glow.alpha * 0.55).toFixed(3)}"/>
      <stop offset="1" stop-color="${glow.color}" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="strip" x1="0" y1="0" x2="0" y2="1">${stops(strip, span)}</linearGradient>
    <linearGradient id="divider" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="#6bd1fe"/><stop offset="1" stop-color="#3f89eb"/>
    </linearGradient>
  </defs>
  <rect width="${bitmapW}" height="${bitmapH}" fill="url(#bg)"/>
  <ellipse cx="${(glow.cx * targetW).toFixed(2)}" cy="${(glow.cy * targetH).toFixed(2)}" rx="${(glow.rx * targetW).toFixed(2)}" ry="${(glow.ry * targetH).toFixed(2)}" fill="url(#glow)"/>
  ${divider}
  <svg x="${l.mark.x.toFixed(2)}" y="${l.mark.y.toFixed(2)}" width="${l.mark.w.toFixed(2)}" height="${l.mark.h.toFixed(2)}" viewBox="0 0 347 254" preserveAspectRatio="xMidYMid meet">${vectors.mark}</svg>
  <rect x="${(targetW - l.stripW).toFixed(2)}" y="0" width="${l.stripW}" height="${bitmapH}" fill="url(#strip)"/>
  <svg x="${l.word.x.toFixed(2)}" y="${l.word.y.toFixed(2)}" width="${l.word.w.toFixed(2)}" height="${l.word.h.toFixed(2)}" viewBox="${box.x} ${box.y} ${box.w} ${box.h}" preserveAspectRatio="none"><path d="${vectors.lettering}" fill="#ffffff" fill-rule="evenodd"/></svg>
</svg>`;
}

function buildSheet(vectors, jobs, width, height) {
  const blocks = jobs.map((job) => `<div style="position:absolute;left:0;top:${job.top}px;width:${job.bitmapW}px;height:${job.bitmapH}px;overflow:hidden">${buildSvg(job.kind, vectors, job.targetW, job.targetH)}</div>`).join('\n');
  return `<!doctype html>
<html><head><meta charset="utf-8"><style>
html,body{margin:0;padding:0;background:#000;overflow:hidden}
svg{display:block}
</style></head><body>
${blocks}
</body></html>`;
}

// ---------------------------------------------------------------------------
// Rendering and encoding
// ---------------------------------------------------------------------------
function locateEdge() {
  if (process.env.ARC_POWER_EDGE) return process.env.ARC_POWER_EDGE;
  const candidates = [];
  for (const root of ['C:\\Program Files (x86)\\Microsoft\\EdgeCore', 'C:\\Program Files\\Microsoft\\EdgeCore']) {
    if (!existsSync(root)) continue;
    for (const version of readdirSync(root).sort().reverse()) {
      candidates.push(path.join(root, version, 'msedge.exe'));
    }
  }
  candidates.push(
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe'
  );
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error('No Edge/Chromium binary found; set ARC_POWER_EDGE to msedge.exe');
}

function renderSheet(edge, htmlPath, pngPath, width, height) {
  const profile = path.join(renderDir, 'profile');
  rmSync(profile, { recursive: true, force: true });
  rmSync(pngPath, { force: true });
  const url = 'file:///' + encodeURI(htmlPath.replace(/\\/g, '/'));
  try {
    execFileSync(edge, [
      '--headless',
      '--disable-gpu',
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-extensions',
      '--disable-background-networking',
      '--disable-component-update',
      '--disable-sync',
      '--metrics-recording-only',
      '--no-pings',
      '--log-level=3',
      '--hide-scrollbars',
      '--force-device-scale-factor=1',
      `--user-data-dir=${profile}`,
      `--window-size=${width},${height}`,
      `--screenshot=${pngPath}`,
      url
    ], { stdio: ['ignore', 'ignore', 'pipe'], timeout: 240000 });
  } catch (error) {
    const stderr = error.stderr ? error.stderr.toString() : '';
    throw new Error(`Edge failed for ${path.basename(htmlPath)}: ${error.message}\n${stderr}`);
  }
  if (!existsSync(pngPath)) throw new Error(`Edge produced no screenshot for ${path.basename(htmlPath)}`);
  rmSync(profile, { recursive: true, force: true });
}

function decodePng(buffer) {
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  if (!buffer.subarray(0, 8).equals(signature)) throw new Error('not a PNG');
  let offset = 8;
  let width = 0, height = 0, bitDepth = 0, colorType = 0, interlace = 0;
  const idat = [];
  while (offset + 8 <= buffer.length) {
    const length = buffer.readUInt32BE(offset);
    const type = buffer.toString('ascii', offset + 4, offset + 8);
    const data = buffer.subarray(offset + 8, offset + 8 + length);
    if (type === 'IHDR') {
      width = data.readUInt32BE(0); height = data.readUInt32BE(4);
      bitDepth = data[8]; colorType = data[9]; interlace = data[12];
    } else if (type === 'IDAT') {
      idat.push(data);
    } else if (type === 'IEND') break;
    offset += 12 + length;
  }
  if (bitDepth !== 8 || interlace !== 0) throw new Error(`unsupported PNG (depth ${bitDepth}, interlace ${interlace})`);
  const channels = { 2: 3, 6: 4 }[colorType];
  if (!channels) throw new Error(`unsupported PNG colour type ${colorType}`);
  const stride = width * channels;
  const raw = inflateSync(Buffer.concat(idat));
  const pixels = Buffer.alloc(stride * height);
  for (let y = 0; y < height; y += 1) {
    const filter = raw[y * (stride + 1)];
    const line = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    const current = pixels.subarray(y * stride, (y + 1) * stride);
    const previous = y > 0 ? pixels.subarray((y - 1) * stride, y * stride) : null;
    for (let x = 0; x < stride; x += 1) {
      const left = x >= channels ? current[x - channels] : 0;
      const up = previous ? previous[x] : 0;
      const upLeft = previous && x >= channels ? previous[x - channels] : 0;
      let value = line[x];
      if (filter === 1) value = (value + left) & 0xff;
      else if (filter === 2) value = (value + up) & 0xff;
      else if (filter === 3) value = (value + ((left + up) >> 1)) & 0xff;
      else if (filter === 4) {
        const p = left + up - upLeft;
        const pa = Math.abs(p - left), pb = Math.abs(p - up), pc = Math.abs(p - upLeft);
        value = (value + (pa <= pb && pa <= pc ? left : pb <= pc ? up : upLeft)) & 0xff;
      } else if (filter !== 0) throw new Error(`bad PNG filter ${filter}`);
      current[x] = value;
    }
  }
  return { width, height, pixels, channels };
}

function crop(decoded, job, label) {
  const { pixels, channels } = decoded;
  const rgb = Buffer.alloc(job.bitmapW * job.bitmapH * 3);
  for (let y = 0; y < job.bitmapH; y += 1) {
    for (let x = 0; x < job.bitmapW; x += 1) {
      const source = ((job.top + y) * decoded.width + x) * channels;
      const destination = (y * job.bitmapW + x) * 3;
      if (channels === 4 && pixels[source + 3] !== 0xff) throw new Error(`${label}: screenshot has transparency`);
      rgb[destination] = pixels[source];
      rgb[destination + 1] = pixels[source + 1];
      rgb[destination + 2] = pixels[source + 2];
    }
  }
  return rgb;
}

function writeBmp(file, width, height, rgb) {
  const stride = (width * 3 + 3) & ~3;
  const size = 54 + stride * height;
  const bmp = Buffer.alloc(size);
  bmp.write('BM', 0, 'ascii');
  bmp.writeUInt32LE(size, 2);
  bmp.writeUInt32LE(54, 10);
  bmp.writeUInt32LE(40, 14);
  bmp.writeInt32LE(width, 18);
  bmp.writeInt32LE(height, 22);
  bmp.writeUInt16LE(1, 26);
  bmp.writeUInt16LE(24, 28);
  bmp.writeUInt32LE(stride * height, 34);
  bmp.writeInt32LE(2835, 38);
  bmp.writeInt32LE(2835, 42);
  for (let y = 0; y < height; y += 1) {
    const source = (height - 1 - y) * width * 3;
    const destination = 54 + y * stride;
    for (let x = 0; x < width; x += 1) {
      bmp[destination + x * 3] = rgb[source + x * 3 + 2];
      bmp[destination + x * 3 + 1] = rgb[source + x * 3 + 1];
      bmp[destination + x * 3 + 2] = rgb[source + x * 3];
    }
  }
  writeFileSync(file, bmp);
  return size;
}

function assertBleed(rgb, width, height, targetW, targetH, label) {
  // The bleed must never be near-white: it exists to replace the white dialog
  // background if the control outgrows the artwork by a pixel or two.
  for (let y = 0; y < height; y += 1) {
    for (let x = targetW; x < width; x += 1) {
      const i = (y * width + x) * 3;
      if (rgb[i] > 200 && rgb[i + 1] > 200 && rgb[i + 2] > 200) throw new Error(`${label}: white pixel in right bleed`);
    }
  }
  for (let y = targetH; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const i = (y * width + x) * 3;
      if (rgb[i] > 200 && rgb[i + 1] > 200 && rgb[i + 2] > 200) throw new Error(`${label}: white pixel in bottom bleed`);
    }
  }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------
function main() {
  const vectors = readVectors();
  const edge = locateEdge();
  mkdirSync(renderDir, { recursive: true });
  mkdirSync(path.dirname(includePath), { recursive: true });

  const before = ['installerHeader.bmp', 'installerSidebar.bmp'].map((name) => {
    const file = path.join(projectRoot, 'build', name);
    return { name, size: statSync(file).size, sha256: createHash('sha256').update(readFileSync(file)).digest('hex') };
  });

  const jobs = [];
  let sheetHeight = 0;
  for (const level of LEVELS) {
    for (const kind of ['header', 'sidebar']) {
      const [targetW, targetH] = level[kind];
      jobs.push({
        kind, dpi: level.dpi, targetW, targetH,
        bitmapW: targetW + BLEED, bitmapH: targetH + BLEED,
        top: sheetHeight
      });
      sheetHeight += targetH + BLEED + SHEET_GAP;
    }
  }
  sheetHeight -= SHEET_GAP;
  const sheetWidth = Math.max(...jobs.map((job) => job.bitmapW));

  const htmlPath = path.join(renderDir, 'installer-art.html');
  const pngPath = path.join(renderDir, 'installer-art.png');
  writeFileSync(htmlPath, buildSheet(vectors, jobs, sheetWidth, sheetHeight), 'utf8');
  renderSheet(edge, htmlPath, pngPath, sheetWidth, sheetHeight);

  const decoded = decodePng(readFileSync(pngPath));
  if (decoded.width !== sheetWidth || decoded.height !== sheetHeight) {
    throw new Error(`Edge rendered ${decoded.width}x${decoded.height}, expected ${sheetWidth}x${sheetHeight}`);
  }

  const built = [];
  for (const job of jobs) {
    const stem = `${job.kind === 'header' ? 'installerHeader' : 'installerSidebar'}-${job.bitmapW}x${job.bitmapH}`;
    const rgb = crop(decoded, job, stem);
    assertBleed(rgb, job.bitmapW, job.bitmapH, job.targetW, job.targetH, stem);
    const outPath = path.join(projectRoot, 'build', `${stem}.bmp`);
    const size = writeBmp(outPath, job.bitmapW, job.bitmapH, rgb);
    built.push({ ...job, file: `${stem}.bmp`, size });
  }

  for (const name of ['installerHeader.bmp', 'installerSidebar.bmp']) {
    const file = path.join(projectRoot, 'build', name);
    const previous = before.find((entry) => entry.name === name);
    const now = createHash('sha256').update(readFileSync(file)).digest('hex');
    if (now !== previous.sha256) throw new Error(`${name} changed; the 100% pair is frozen`);
  }

  const lines = [
    '; Generated by scripts/build-installer-art.mjs. Do not edit by hand.',
    ';',
    '; The wizard controls are 100x35 (header, control 1046) and 109x193 (welcome',
    '; and finish sidebar) dialog units. Their pixel size is the dialog manager\'s',
    '; own DLU mapping of the Segoe UI 9 font build/setup.nsi sets, at the system',
    '; DPI. Level 3 (144 DPI) is derived, not measured: an 18 px font is not',
    '; reachable from a whole point size on the 96 DPI host used for the rest.',
    ';',
    ';   level  dpi   header (control)   sidebar (control)   bitmap (+2px bleed)'
  ];
  for (let i = 0; i < LEVELS.length; i += 1) {
    const level = LEVELS[i];
    const header = built.find((entry) => entry.kind === 'header' && entry.dpi === level.dpi);
    const sidebar = built.find((entry) => entry.kind === 'sidebar' && entry.dpi === level.dpi);
    lines.push(`;   ${i + 1}      ${String(level.dpi).padEnd(5)} ${String(level.header[0] + 'x' + level.header[1]).padEnd(17)} ${String(level.sidebar[0] + 'x' + level.sidebar[1]).padEnd(19)} ${header.bitmapW}x${header.bitmapH} / ${sidebar.bitmapW}x${sidebar.bitmapH}  (${level.note})`);
  }
  lines.push(';',
    '; Each bitmap carries the target rectangle at its top-left and two extra navy',
    '; columns/rows. The branding controls are top-left aligned, so an oversized',
    '; bitmap is clipped at its right and bottom edge. An undersized bitmap leaves',
    '; the dialog background showing, with the 2 px bleed covering a one- or',
    '; two-pixel gap.',
    '',
    `!define ARC_POWER_ART_LEVELS ${LEVELS.length}`);
  LEVELS.forEach((level, index) => {
    const header = built.find((entry) => entry.kind === 'header' && entry.dpi === level.dpi);
    const sidebar = built.find((entry) => entry.kind === 'sidebar' && entry.dpi === level.dpi);
    const n = index + 1;
    lines.push(
      `!define ARC_POWER_ART_LEVEL_${n}_DPI ${level.dpi}`,
      `!define ARC_POWER_ART_LEVEL_${n}_HEADER "\${SETUP_ROOT}\\${header.file}"`,
      `!define ARC_POWER_ART_LEVEL_${n}_SIDEBAR "\${SETUP_ROOT}\\${sidebar.file}"`,
      `!define ARC_POWER_ART_LEVEL_${n}_HEADER_W ${level.header[0]}`,
      `!define ARC_POWER_ART_LEVEL_${n}_HEADER_H ${level.header[1]}`,
      `!define ARC_POWER_ART_LEVEL_${n}_SIDEBAR_W ${level.sidebar[0]}`,
      `!define ARC_POWER_ART_LEVEL_${n}_SIDEBAR_H ${level.sidebar[1]}`,
      ''
    );
  });
  const lastLevel = LEVELS.length;
  lines.push(
    '; Pick the largest level the system DPI has already reached. Every standard',
    '; Windows scaling is an exact level (100/125/150/175/200 -> 96/120/144/168/',
    '; 192); a custom ratio in between falls back to the level below it, which',
    '; leaves a page-coloured margin instead of cropping the accent strip at the',
    '; art\'s right edge, because a clipped strip is worse than a small band. A DPI',
    '; above 192 keeps the 200% art and leaves a wider band (see',
    '; docs/manual-verification/installer.md).',
    '!macro ARC_POWER_ART_SELECT DPI LEVEL',
    '  StrCpy ${LEVEL} 1'
  );
  for (let i = lastLevel; i >= 2; i -= 1) {
    lines.push(
      `  ${i === lastLevel ? '${If}' : '${ElseIf}'} \${DPI} >= \${ARC_POWER_ART_LEVEL_${i}_DPI}`,
      `    StrCpy \${LEVEL} ${i}`
    );
  }
  lines.push('  ${EndIf}', '!macroend', '');

  writeFileSync(includePath, lines.join('\n'), 'utf8');

  for (const entry of built) {
    console.log(`${entry.file.padEnd(28)} control ${entry.targetW}x${entry.targetH}  bitmap ${entry.bitmapW}x${entry.bitmapH}  ${(entry.size / 1024).toFixed(1)} KiB  dpi ${entry.dpi}`);
  }
  const total = built.reduce((sum, entry) => sum + entry.size, 0);
  console.log(`variants: ${built.length} bitmaps, ${(total / 1024 / 1024).toFixed(2)} MiB raw`);
  console.log(`include:  ${path.relative(projectRoot, includePath)}`);
  for (const entry of before) console.log(`frozen:   ${entry.name} ${entry.sha256}`);
  return built;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { main(); } catch (error) { console.error(error.stack || error.message); process.exitCode = 1; }
}