// Read-only metadata for Intel's fixed Arc driver download pages.
// This service never downloads or launches a driver package.

import { compareDriverVersions } from '../renderer/pure/intel-driver-updates.ts';

export const INTEL_DRIVER_PAGES = Object.freeze({
  arc: Object.freeze({
    officialPageUrl: 'https://www.intel.com/content/www/us/en/download/785597/intel-arc-graphics-windows.html',
    historicalPageUrl: 'https://www.intel.com/content/www/us/en/download/857252/historical-intel-arc-graphics-drivers.html',
  }),
  pro: Object.freeze({
    officialPageUrl: 'https://www.intel.com/content/www/us/en/download/741626/intel-arc-pro-graphics-windows.html',
    historicalPageUrl: 'https://www.intel.com/content/www/us/en/download/857390/historical-intel-arc-pro-graphics-drivers.html',
  }),
});

const FETCH_TIMEOUT_MS = 8000;
// Intel's Akamai edge 403s browser-shaped, bare-product, reqwest and undici
// UAs but returns 200 for known non-browser HTTP-library tokens (curl,
// node-fetch, python-requests, Go-http-client verified live on every
// catalog root). Product token leads for attribution; keep the version in
// step with package.json (pinned by test).
export const INTEL_FETCH_USER_AGENT = 'ArcPower/1.4.1 node-fetch';
const MAX_RESPONSE_BYTES = 1024 * 1024;
const CACHE_TTL_MS = 15 * 60 * 1000;
const MAX_CHANGELOG_ITEMS = 20;
const MAX_CHANGELOG_ITEM_LENGTH = 500;
const MAX_CHANGELOG_LENGTH = 4000;
const MAX_CATALOG_RELEASES = 100;
const CATALOG_CACHE_TTL_MS = 15 * 60 * 1000;
const PARTIAL_CATALOG_CACHE_TTL_MS = 60 * 1000;

// Order the merged catalogue newest-first with the shared renderer comparator,
// so the cap below truncates the oldest tail instead of whichever page position
// Intel happened to list first. Values the comparator cannot order (a suffix, a
// fifth segment, an unsafe integer) keep their page order at the end and are
// only reached once every orderable release has already been kept.
function orderCatalogueNewestFirst(options) {
  return [...options].sort((left, right) => {
    const ordering = compareDriverVersions(right.version, left.version);
    if (ordering !== null) return ordering;
    const leftOrdered = compareDriverVersions(left.version, left.version) !== null;
    const rightOrdered = compareDriverVersions(right.version, right.version) !== null;
    return leftOrdered === rightOrdered ? 0 : leftOrdered ? -1 : 1;
  });
}

function validOfficialUrl(value, expectedUrl) {
  try {
    const parsed = new URL(value);
    const expected = new URL(expectedUrl);
    return parsed.protocol === 'https:'
      && parsed.hostname === 'www.intel.com'
      && parsed.port === ''
      && parsed.username === ''
      && parsed.password === ''
      && parsed.search === ''
      && parsed.hash === ''
      && parsed.pathname === expected.pathname;
  } catch {
    return false;
  }
}

export function validIntelDriverReleaseUrl(value, kind) {
  try {
    const pages = INTEL_DRIVER_PAGES[kind];
    if (!pages) return false;
    const url = new URL(value, pages.officialPageUrl);
    if (url.protocol !== 'https:' || url.hostname !== 'www.intel.com' || url.port
      || url.username || url.password || url.search || url.hash) return false;
    // D1: any slug under a matched product root is accepted; the numeric
    // root ID and detail ID, https/intel.com/no-query authority, and the
    // us/en locale still gate the URL.
    const roots = [pages.officialPageUrl, pages.historicalPageUrl].map((pageUrl) => {
      const parsed = new URL(pageUrl);
      return {
        pathname: parsed.pathname,
        id: parsed.pathname.match(/\/download\/(\d+)\//i)?.[1],
      };
    });
    if (roots.some((root) => url.pathname === root.pathname)) return true;
    const match = url.pathname.match(/^\/content\/www\/us\/en\/download\/(\d+)\/(\d+)\/([^/]+\.html)$/i);
    return Boolean(match?.[2]) && roots.some((root) => match?.[1] === root.id);
  } catch { return false; }
}

function releaseSelectorHtml(source) {
  return String(source ?? '').match(/<select\b(?=[^>]*\bid\s*=\s*(["'])version-driver-select\1)[^>]*>([\s\S]*?)<\/select\s*>/i)?.[2] ?? null;
}

function releaseTableHtml(source) {
  return String(source ?? '').match(/<table\b[^>]*\bclass\s*=\s*(["'])[^"']*\bcmp-previous-versions__table\b[^"']*\1[^>]*>([\s\S]*?)<\/table\s*>/i)?.[2] ?? null;
}

// Both Intel mechanisms may appear on any root: the legacy version
// <select> and the newer cmp-previous-versions table. Absence of one is
// not an error when the other parses fully.
function parseReleaseEntries(source, kind, baseUrl = INTEL_DRIVER_PAGES[kind]?.officialPageUrl) {
  const parsed = {
    options: [], selectFound: false, selectCount: 0,
    tableFound: false, tableRowCount: 0,
    droppedInvalidVersion: 0, droppedInvalidUrl: 0,
  };
  if (!baseUrl) return parsed;
  const versionRe = /\b(\d{1,5}\.\d{1,5}\.\d{1,5}\.\d{1,5})\b/;
  const candidates = [];
  const select = releaseSelectorHtml(source);
  if (select) {
    parsed.selectFound = true;
    for (const match of select.matchAll(/<option\b([^>]*)>([\s\S]*?)<\/option\s*>/gi)) {
      const version = decodeHtmlText(match[2]).match(versionRe)?.[1];
      if (!version) continue;
      parsed.selectCount += 1;
      const value = match[1].match(/\bvalue\s*=\s*(["'])(.*?)\1/i)?.[2];
      if (!value) { parsed.droppedInvalidUrl += 1; continue; }
      candidates.push({ version, value });
    }
  }
  const table = releaseTableHtml(source);
  if (table) {
    parsed.tableFound = true;
    for (const rowMatch of table.matchAll(/<tr\b[^>]*>([\s\S]*?)<\/tr\s*>/gi)) {
      const row = rowMatch[1];
      const cell = row.match(/<td\b[^>]*data-label\s*=\s*"Version"[^>]*>([\s\S]*?)<\/td\s*>/i);
      if (!cell) continue;
      const version = decodeHtmlText(cell[1]).match(versionRe)?.[1];
      if (!version) { parsed.droppedInvalidVersion += 1; continue; }
      parsed.tableRowCount += 1;
      const href = row.match(/<a\b[^>]*\bhref\s*=\s*(["'])(.*?)\1/i)?.[2];
      if (!href) { parsed.droppedInvalidUrl += 1; continue; }
      candidates.push({ version, value: href });
    }
  }
  const byVersion = new Map();
  for (const { version, value } of candidates) {
    try {
      const url = new URL(value, baseUrl).href;
      if (validIntelDriverReleaseUrl(url, kind)) byVersion.set(version, { url, version });
      else parsed.droppedInvalidUrl += 1;
    } catch { parsed.droppedInvalidUrl += 1; }
  }
  parsed.options = [...byVersion.values()];
  return parsed;
}

function extractReleaseOptions(source, kind, baseUrl = INTEL_DRIVER_PAGES[kind]?.officialPageUrl) {
  return parseReleaseEntries(source, kind, baseUrl).options;
}
function stripMarkup(value) {
  return String(value ?? '')
    .replace(/<script\b[^>]*>[\s\S]*?<\/script\s*>/gi, ' ')
    .replace(/<style\b[^>]*>[\s\S]*?<\/style\s*>/gi, ' ')
    .replace(/<[^>]*>/g, ' ')
    .replace(/&nbsp;|&#160;/gi, ' ')
    .replace(/&amp;/gi, '&')
    .replace(/\s+/g, ' ');
}

function metaAttribute(source, name) {
  const escapedName = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const tag = String(source ?? '').match(new RegExp(`<meta\\b(?=[^>]*\\bname\\s*=\\s*["']${escapedName}["'])[^>]*>`, 'i'))?.[0];
  if (!tag) return null;
  return tag.match(/\bcontent\s*=\s*(["'])(.*?)\1/i)?.[2] ?? null;
}

function normalizeDate(value) {
  const candidate = String(value ?? '').trim();
  let year; let month; let day;
  let match = candidate.match(/^(\d{4})[-/](\d{1,2})[-/](\d{1,2})(?:T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?$/i);
  if (match) [, year, month, day] = match;
  else {
    match = candidate.match(/^(\d{1,2})[/-](\d{1,2})[/-](\d{4})(?:\s+\d{1,2}:\d{2}(?::\d{2})?)?$/);
    if (match) [, month, day, year] = match;
    else {
      match = candidate.match(/^([A-Za-z]+)\s+(\d{1,2}),?\s+(\d{4})$/);
      if (!match) return null;
      const months = ['january', 'february', 'march', 'april', 'may', 'june', 'july', 'august', 'september', 'october', 'november', 'december'];
      month = months.indexOf(match[1].toLowerCase()) + 1;
      [, , day, year] = match;
      if (month === 0) return null;
    }
  }
  const y = Number(year); const m = Number(month); const d = Number(day);
  const date = new Date(Date.UTC(y, m - 1, d));
  if (date.getUTCFullYear() !== y || date.getUTCMonth() !== m - 1 || date.getUTCDate() !== d) return null;
  return date.toISOString().slice(0, 10);
}

function decodeHtmlText(value) {
  const namedEntities = {
    amp: '&', apos: "'", bull: '•', copy: '©', deg: '°', divide: '÷',
    gt: '>', hellip: '…', laquo: '«', ldquo: '“', lsaquo: '‹', lt: '<',
    mdash: '—', middot: '·', nbsp: ' ', ndash: '–', plusmn: '±', quot: '"',
    raquo: '»', rdquo: '”', reg: '®', rsaquo: '›', trade: '™', times: '×',
  };
  return String(value ?? '')
    .replace(/<script\b[^>]*>[\s\S]*?<\/script\s*>/gi, ' ')
    .replace(/<style\b[^>]*>[\s\S]*?<\/style\s*>/gi, ' ')
    .replace(/<[^>]*>/g, ' ')
    .replace(/&(#x[\da-f]+;?|#\d+;?|[a-z][a-z\d]+;)/gi, (entity, reference) => {
      if (reference[0] !== '#') return namedEntities[reference.slice(0, -1).toLowerCase()] ?? entity;
      const hexadecimal = /^#x/i.test(reference);
      const digits = reference.slice(hexadecimal ? 2 : 1).replace(/;$/, '');
      const codePoint = Number.parseInt(digits, hexadecimal ? 16 : 10);
      if (!Number.isInteger(codePoint) || codePoint === 0 || codePoint > 0x10ffff
        || (codePoint >= 0xd800 && codePoint <= 0xdfff)) return '\uFFFD';
      return String.fromCodePoint(codePoint);
    })
    .replace(/\s+/g, ' ')
    .trim();
}

function extractChangelog(source) {
  const html = String(source ?? '')
    .replace(/<!--[\s\S]*?(?:-->|$)/g, ' ')
    .replace(/<script\b[^>]*>[\s\S]*?(?:<\/script\s*>|$)/gi, ' ')
    .replace(/<style\b[^>]*>[\s\S]*?(?:<\/style\s*>|$)/gi, ' ');
  const detailBlocks = [...html.matchAll(/<(h([1-6])|p)\b[^>]*>([\s\S]*?)<\/\1\s*>/gi)];
  const detail = detailBlocks.find((block) => /^Detailed\s+Description\s*:?$/i.test(decodeHtmlText(block[3])));
  if (!detail) return [];

  const detailLevel = Number(detail[2] ?? 0);
  const detailStart = detail.index + detail[0].length;
  const nextSection = detailBlocks.find((block) => {
    if (block.index < detailStart || !block[2]) return false;
    const level = Number(block[2]);
    if (level > detailLevel) return false;
    const title = decodeHtmlText(block[3]).replace(/:$/, '').trim();
    return !/^Highlights(?:\s+of\s+this\s+Workstation\s+Driver)?$/i.test(title);
  });
  const detailSection = html.slice(detailStart, nextSection?.index ?? html.length);
  const label = /Highlights(?:\s+of\s+this\s+Workstation\s+Driver)?\s*:?/i.exec(detailSection);
  if (!label) return [];

  const section = detailSection.slice(label.index + label[0].length);
  const tokens = [...section.matchAll(/<[^>]*>|[^<]+/gi)];
  const liStack = [];
  const listStack = [];
  const blockStack = [];
  const entries = [];
  let looseText = '';
  let malformed = false;
  const stopLabel = /^(?:OS\s+Support|OS\s+Reference|Platform\s+Support|Platform\s*\(\s*OS\s+Support\s*\)|Notes?|Products?|Supported\s+Products|Products?\s+Supported)\s*(?::|$)/i;
  const flushLooseText = () => {
    const text = decodeHtmlText(looseText);
    if (text) entries.push({ text, children: [] });
    looseText = '';
  };

  for (const token of tokens) {
    const value = token[0];
    if (!value.startsWith('<')) {
      const decoded = decodeHtmlText(value);
      if (liStack.length) liStack[liStack.length - 1].text += `${value} `;
      else if (blockStack.length) blockStack[blockStack.length - 1].text += `${value} `;
      else {
        if (stopLabel.test(decoded)) break;
        looseText += `${value} `;
      }
      continue;
    }

    const tag = value.match(/^<\s*(\/?)\s*([a-z0-9]+)/i);
    if (!tag) continue;
    const closing = tag[1] === '/';
    const name = tag[2].toLowerCase();
    if (!closing && (name === 'ul' || name === 'ol')) {
      flushLooseText();
      listStack.push(name);
    } else if (closing && (name === 'ul' || name === 'ol')) {
      if (listStack.pop() !== name) { malformed = true; break; }
    } else if (!closing && name === 'li') {
      flushLooseText();
      const item = { text: '', children: [] };
      const parent = liStack[liStack.length - 1];
      if (parent) parent.children.push(item);
      else entries.push(item);
      liStack.push(item);
    } else if (/^<\/li\s*>/i.test(value)) {
      if (!liStack.length) { malformed = true; break; }
      const item = liStack.pop();
      item.text = decodeHtmlText(item.text);
    } else if (!closing && /^h[1-6]$/.test(name)) {
      flushLooseText();
      blockStack.push({ name, text: '' });
    } else if (closing && /^h[1-6]$/.test(name)) {
      const block = blockStack.pop();
      if (!block) continue;
      if (block.name !== name) { malformed = true; break; }
      break;
    } else if (!closing && name === 'p') {
      flushLooseText();
      blockStack.push({ name, text: '' });
    } else if (closing && name === 'p') {
      const block = blockStack.pop();
      if (!block) continue;
      if (block.name !== name) { malformed = true; break; }
      if (stopLabel.test(decodeHtmlText(block.text))) break;
      if (block.text.trim()) entries.push({ text: decodeHtmlText(block.text), children: [] });
    } else if (name === 'br' && !closing) {
      if (liStack.length) liStack[liStack.length - 1].text += ' ';
      else if (blockStack.length) blockStack[blockStack.length - 1].text += ' ';
      else flushLooseText();
    }
  }
  flushLooseText();
  if (malformed || liStack.length || listStack.length || blockStack.length) return [];

  const normalized = [];
  let totalLength = 0;
  let itemCount = 0;
  let invalid = false;
  const normalize = (item) => {
    const text = String(item.text ?? '').replace(/\s+/g, ' ').trim();
    if (text) {
      itemCount++;
      totalLength += text.length;
      if (itemCount > MAX_CHANGELOG_ITEMS || text.length > MAX_CHANGELOG_ITEM_LENGTH || totalLength > MAX_CHANGELOG_LENGTH) invalid = true;
    }
    const children = item.children.map(normalize).filter(Boolean);
    return text ? { text, children } : children.length ? { text: '', children } : null;
  };
  for (const entry of entries) {
    const item = normalize(entry);
    if (item) normalized.push(item);
  }
  if (invalid) return [];

  const result = [];
  let activeHeading = null;
  const toItem = (item) => ({
    text: item.text,
    kind: 'item',
    ...(item.children.length ? { children: item.children.map(toItem) } : {}),
  });
  for (const item of normalized) {
    if (!item.text) continue;
    const entry = toItem(item);
    if (/^(?:Intel(?:®)?\s+Game\s+On\b|Game\s+performance\s+improvements\b)/i.test(item.text) || /:\s*$/.test(item.text)) {
      const heading = { text: item.text, kind: 'heading', ...(entry.children ? { children: entry.children } : { children: [] }) };
      result.push(heading);
      activeHeading = heading;
    } else if (activeHeading) {
      activeHeading.children.push(entry);
    } else result.push(entry);
  }
  return result;
}

function flattenChangelog(entries) {
  const result = [];
  const visit = (entry) => {
    if (entry.text) result.push(entry.text);
    for (const child of entry.children ?? []) visit(child);
  };
  for (const entry of entries) visit(entry);
  return result;
}

/** Parse the latest driver version and optional date from official page HTML/text. */
export function parseIntelDriverMetadata(source) {
  const text = stripMarkup(source);
  const versionPattern = /(\d{1,5}\.\d{1,5}\.\d{1,5}\.\d{1,5})(?!\d)(?!\.\d)/;
  const metaVersion = metaAttribute(source, 'DownloadVersion')?.trim().match(/^\s*(\d{1,5}\.\d{1,5}\.\d{1,5}\.\d{1,5})(?!\d)(?!\.\d)/)?.[1] ?? null;
  const bodyVersion = text.match(/Intel(?:®)?\s+Graphics\s+Driver\s+(\d{1,5}\.\d{1,5}\.\d{1,5}\.\d{1,5})(?!\d)(?!\.\d)/i)?.[1] ?? null;
  // New template: current release announced by a teaser span
  // ("Version 32.0.101.9261 WHQL Certified") with no meta/body sentence.
  const teaserVersion = text.match(/\bVersion\s+(\d{1,5}\.\d{1,5}\.\d{1,5}\.\d{1,5})(?!\d)(?!\.\d)/i)?.[1] ?? null;
  const version = metaVersion ?? bodyVersion ?? teaserVersion;
  if (!version) return null;

  let releaseDate = null;
  const metaDate = metaAttribute(source, 'lastModifieddate');
  if (metaDate) releaseDate = normalizeDate(metaDate);
  if (!releaseDate) {
    const dateMatch = text.match(/(?:release\s*date|date\s*released|published)\s*[:\-]?\s*((?:\d{4}[-/]\d{1,2}[-/]\d{1,2})|(?:\d{1,2}[/-]\d{1,2}[/-]\d{4})|(?:[A-Za-z]+\s+\d{1,2},?\s+\d{4}))/i);
    if (dateMatch) releaseDate = normalizeDate(dateMatch[1]);
  }
  const changelogSections = extractChangelog(source);
  const changelog = flattenChangelog(changelogSections);
  const hasChangelogStructure = changelogSections.some((entry) => entry.kind === 'heading' || entry.children?.length);
  return {
    version,
    releaseDate,
    changelog,
    ...(hasChangelogStructure ? { changelogSections } : {}),
  };
}

function metadataError(message, reason) {
  const error = new Error(message);
  error.reason = reason;
  return error;
}

function classifyCatalogError(error) {
  if (error?.reason) return error.reason;
  const message = String(error?.message ?? error ?? '');
  if (/too large/i.test(message)) return 'too_large';
  if (/redirect/i.test(message)) return 'redirect_blocked';
  if (error?.name === 'AbortError' || error?.name === 'TimeoutError' || /abort|timed?\s*out|timeout/i.test(message)) return 'timeout';
  if (/validation/i.test(message)) return 'http_status';
  return 'network_error';
}

function logCatalogSource(diagnostics) {
  // Structured one line per attempted source; counts and the numeric root
  // id only (no page body, no query URLs, no secrets).
  console.warn(`[intel-catalog] source kind=${diagnostics.kind} root=${diagnostics.rootId} outcome=${diagnostics.outcome} reason=${diagnostics.reason} bytes=${diagnostics.bytes} select_found=${diagnostics.selectFound} select_count=${diagnostics.selectCount} table_found=${diagnostics.tableFound} table_row_count=${diagnostics.tableRowCount} accepted=${diagnostics.accepted} dropped_invalid_version=${diagnostics.droppedByReason.invalidVersion} dropped_invalid_url=${diagnostics.droppedByReason.invalidUrl}`);
}

async function readBoundedBody(response, maxBytes) {
  const declaredLength = Number(response.headers?.get?.('content-length'));
  if (Number.isFinite(declaredLength) && declaredLength > maxBytes) throw metadataError('Intel metadata response too large', 'too_large');
  if (!response.body?.getReader) {
    const text = await response.text();
    if (Buffer.byteLength(text, 'utf8') > maxBytes) throw metadataError('Intel metadata response too large', 'too_large');
    return text;
  }
  const reader = response.body.getReader();
  const chunks = [];
  let size = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > maxBytes) {
        await reader.cancel();
        throw metadataError('Intel metadata response too large', 'too_large');
      }
      chunks.push(Buffer.from(value));
    }
  } finally {
    reader.releaseLock?.();
  }
  return Buffer.concat(chunks, size).toString('utf8');
}

export function createIntelDriverUpdateService({
  fetchImpl = globalThis.fetch,
  now = Date.now,
  timeoutMs = FETCH_TIMEOUT_MS,
  maxResponseBytes = MAX_RESPONSE_BYTES,
  cacheTtlMs = CACHE_TTL_MS,
} = {}) {
  const cache = new Map();
  const catalogCache = new Map();
  const catalogRequests = new Map();
  async function fetchHtml(url, expectedUrl = url, signal = null) {
    if (typeof fetchImpl !== 'function') throw new Error('fetch unavailable');
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const requestSignal = signal ? AbortSignal.any([signal, controller.signal]) : controller.signal;
      const response = await fetchImpl(url, { signal: requestSignal, redirect: 'error', headers: { 'User-Agent': INTEL_FETCH_USER_AGENT } });
      if (response.status >= 300 && response.status < 400) throw metadataError('Intel metadata request failed validation', 'redirect_blocked');
      if (!response.ok || !validOfficialUrl(response.url || expectedUrl, expectedUrl)) throw metadataError('Intel metadata request failed validation', 'http_status');
      return await readBoundedBody(response, maxResponseBytes);
    } finally { clearTimeout(timer); }
  }
  async function fetchRelease(kind, url, signal = null) {
    if (!validIntelDriverReleaseUrl(url, kind)) throw new Error('Intel release URL is not allowed');
    const source = await fetchHtml(url, url, signal);
    const metadata = parseIntelDriverMetadata(source);
    if (!metadata) throw new Error('Intel driver metadata was not found');
    const sizeMatch = source.match(/\bSize\b\s*:?\s*(?:<[^>]*>\s*)*(\d+(?:\.\d+)?)\s*(GB|MB|KB|bytes?)\b/i)
      // New template: cmp-button-list EXE meta ("EXE</span> 862.6 MB").
      ?? source.match(/cmp-button-list__meta-type[^>]*>\s*EXE\s*<\/span>\s*(\d+(?:\.\d+)?)\s*(GB|MB|KB|bytes?)\b/i);
    let sizeBytes = null;
    if (sizeMatch) {
      const unit = sizeMatch[2].toLowerCase();
      const multiplier = unit.startsWith('g') ? 1024 ** 3 : unit.startsWith('m') ? 1024 ** 2 : unit.startsWith('k') ? 1024 : 1;
      const parsedSize = Math.round(Number(sizeMatch[1]) * multiplier);
      if (Number.isSafeInteger(parsedSize) && parsedSize > 0) sizeBytes = parsedSize;
    }
    return { ...metadata, sizeBytes, officialPageUrl: url };
  }
  return {
    async check() {
      const result = { arc: null, pro: null };
      await Promise.all(Object.entries(INTEL_DRIVER_PAGES).map(async ([kind, config]) => {
        const cached = cache.get(kind);
        if (cached && now() - cached.at < cacheTtlMs) {
          result[kind] = cached.value;
          return;
        }
        try {
          const parsed = parseIntelDriverMetadata(await fetchHtml(config.officialPageUrl));
          if (!parsed) throw new Error('Intel driver metadata was not found');
          const value = { ...parsed, officialPageUrl: config.officialPageUrl };
          cache.set(kind, { value, at: now() });
          result[kind] = value;
        } catch {
          // A previous official result remains useful during a transient outage.
          result[kind] = cached?.value ?? null;
        }
      }));
      return result;
    },
    async library(kind) {
      if (!INTEL_DRIVER_PAGES[kind]) throw new Error('invalid Intel driver catalog kind');
      const currentTime = now();
      const cached = catalogCache.get(kind);
      if (cached && currentTime < cached.expiresAt) return cached.value;
      const pending = catalogRequests.get(kind);
      if (pending) return pending;
      const request = (async () => {
        const pages = INTEL_DRIVER_PAGES[kind];
        const sources = await Promise.all([pages.officialPageUrl, pages.historicalPageUrl].map(async (pageUrl, index) => {
          const rootId = pageUrl.match(/\/download\/(\d+)\//)?.[1] ?? '';
          const emptyDiagnostics = (outcome, reason, bytes) => ({
            kind, rootId, outcome, reason, bytes,
            selectFound: false, tableFound: false, selectCount: 0, tableRowCount: 0,
            accepted: 0, droppedByReason: { invalidVersion: 0, invalidUrl: 0 },
          });
          try {
            const html = await fetchHtml(pageUrl);
            const parsed = parseReleaseEntries(html, kind, pageUrl);
            const latest = index === 0 ? parseIntelDriverMetadata(html) : null;
            const seenAny = parsed.selectCount + parsed.tableRowCount + parsed.droppedInvalidVersion > 0;
            const partial = !seenAny || parsed.droppedInvalidVersion > 0 || parsed.droppedInvalidUrl > 0;
            const outcome = !partial ? 'ok' : (parsed.options.length === 0 && !latest ? 'failed' : 'partial');
            const diagnostics = {
              kind, rootId, outcome,
              reason: outcome === 'failed' ? 'no_parseable_entries' : 'ok',
              bytes: Buffer.byteLength(html, 'utf8'),
              selectFound: parsed.selectFound, tableFound: parsed.tableFound,
              selectCount: parsed.selectCount, tableRowCount: parsed.tableRowCount,
              accepted: parsed.options.length,
              droppedByReason: {
                invalidVersion: parsed.droppedInvalidVersion,
                invalidUrl: parsed.droppedInvalidUrl,
              },
            };
            logCatalogSource(diagnostics);
            return { pageUrl, index, options: parsed.options, latest, partial, diagnostics };
          } catch (error) {
            const diagnostics = emptyDiagnostics('failed', classifyCatalogError(error), 0);
            logCatalogSource(diagnostics);
            return { pageUrl, index, options: [], latest: null, partial: true, diagnostics };
          }
        }));        const options = [];
        const seen = new Set();
        for (const source of sources) {
          for (const option of source.options) {
            if (seen.has(option.version)) continue;
            seen.add(option.version);
            options.push(option);
          }
        }
        const latest = sources.find((source) => source.index === 0)?.latest ?? null;
        if (latest && !seen.has(latest.version)) options.unshift({ url: pages.officialPageUrl, version: latest.version });
        const partial = sources.some((source) => source.partial) || options.length > MAX_CATALOG_RELEASES;
        const versions = orderCatalogueNewestFirst(options).slice(0, MAX_CATALOG_RELEASES).map((option) => option.version);
        if (!versions.length) throw new Error('Intel driver catalog contains no readable versions');
        const value = { versions, partial, sourceDiagnostics: sources.map((source) => source.diagnostics) };
        catalogCache.set(kind, {
          value,
          expiresAt: now() + (value.partial ? PARTIAL_CATALOG_CACHE_TTL_MS : CATALOG_CACHE_TTL_MS),
        });
        return value;
      })();
      catalogRequests.set(kind, request);
      try { return await request; }
      finally { if (catalogRequests.get(kind) === request) catalogRequests.delete(kind); }
    },
    async resolveRelease(kind, version, signal = null) {
      if (!INTEL_DRIVER_PAGES[kind] || typeof version !== 'string' || !/^\d{1,5}\.\d{1,5}\.\d{1,5}\.\d{1,5}$/.test(version)) throw new Error('invalid Intel driver release identity');
      const pages = INTEL_DRIVER_PAGES[kind];
      const sources = await Promise.all([pages.officialPageUrl, pages.historicalPageUrl].map(async (pageUrl, index) => {
        try {
          const html = await fetchHtml(pageUrl, pageUrl, signal);
          return {
            options: extractReleaseOptions(html, kind, pageUrl),
            latest: index === 0 ? parseIntelDriverMetadata(html) : null,
          };
        } catch (error) {
          if (signal?.aborted) throw error;
          return { options: [], latest: null };
        }
      }));
      const selected = sources.flatMap((source) => source.options).find((release) => release.version === version)
        ?? (sources[0].latest?.version === version ? { url: pages.officialPageUrl, version } : null);
      if (!selected || !validIntelDriverReleaseUrl(selected.url, kind)) throw new Error('Intel driver version is not available in the official catalog');
      // Re-fetch only the selected, currently listed official detail page.
      const release = await fetchRelease(kind, selected.url, signal);
      if (release.version !== version) throw new Error('Intel release page version does not match the selected version');
      return release;
    },
  };
}
