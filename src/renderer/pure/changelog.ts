// Arc Power - first-launch changelog: pure version logic + safe release-body
// parsing. No DOM, no bridge, no network: boot wiring decides what to do
// with the decision union, and the dialog renders blocks as text-only DOM.

/** Strict renderer-layer app version: exactly x.y.z, digits only. */
export interface StrictVersion {
  major: number;
  minor: number;
  patch: number;
}

export type ChangelogDecision =
  | { action: 'noop'; reason: 'current-invalid' | 'already-seen' }
  | { action: 'seed'; version: string }
  | { action: 'fetch'; version: string; previousVersion: string };

export interface ChangelogLatest {
  version: string;
  name?: string | null;
  body: string;
  htmlUrl?: string | null;
  publishedAt?: string | null;
}

/**
 * Parse a strict x.y.z version. Rejects v-prefixes, missing/extra
 * components, negatives, non-numerics, surrounding whitespace, empty
 * strings and non-strings. '0.0.0' parses (well-formed) but callers treat
 * it as invalid-as-current: see decideChangelog.
 */
export function parseStrictVersion(value: unknown): StrictVersion | null {
  if (typeof value !== 'string') return null;
  const match = /^([0-9]+)\.([0-9]+)\.([0-9]+)$/.exec(value);
  if (!match) return null;
  const parts = [Number(match[1]), Number(match[2]), Number(match[3])];
  if (parts.some((part) => !Number.isSafeInteger(part) || part < 0)) return null;
  return { major: parts[0], minor: parts[1], patch: parts[2] };
}

function formatStrictVersion(version: StrictVersion): string {
  return version.major + '.' + version.minor + '.' + version.patch;
}

/**
 * Normalized current-app version for the manual Settings "What's new" path:
 * strict x.y.z only (no v-prefix), '0.0.0' rejected as not-a-version, leading
 * zeros normalized away. null when the running version cannot be named.
 */
export function normalizeCurrentVersion(value: unknown): string | null {
  const parsed = parseStrictVersion(value);
  if (!parsed || isZeroVersion(parsed)) return null;
  return formatStrictVersion(parsed);
}

/** GitHub by-tag name for a version input, or null when it cannot be named. */
export function changelogTagForVersion(value: unknown): string | null {
  const normalized = normalizeCurrentVersion(value);
  return normalized ? 'v' + normalized : null;
}

/** Human text for the manual-open failure dialog (never shown at boot). */
export function manualChangelogErrorText(current: unknown): string {
  const normalized = normalizeCurrentVersion(current);
  const head = normalized
    ? "Couldn't load release notes for v" + normalized + '.'
    : "Couldn't load release notes for this version.";
  return head + ' Release notes may not be published for this version yet. Check your connection and try again.';
}

export type ManualChangelogResolution =
  | { kind: 'release'; version: string; name: string | null; body: string; htmlUrl: string | null }
  | { kind: 'error'; version: string; errorText: string };

/**
 * Manual-open resolution (Settings button, non-mock): only a payload whose
 * normalized version equals the running version may be shown as that
 * version's notes. A null/non-string body becomes '' (the dialog's empty
 * state, per the B1 boot fix); every other failure - invalid current,
 * missing/malformed payload, or a version mismatch - resolves to the error
 * presentation and never leaks another version's notes.
 */
export function resolveManualChangelog(currentInput: unknown, payload: unknown): ManualChangelogResolution {
  const current = normalizeCurrentVersion(currentInput);
  if (!current) {
    return { kind: 'error', version: '0.0.0', errorText: manualChangelogErrorText(null) };
  }
  const error = (): ManualChangelogResolution => ({ kind: 'error', version: current, errorText: manualChangelogErrorText(current) });
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) return error();
  const record = payload as Record<string, unknown>;
  const payloadVersion = normalizeCurrentVersion(record.version);
  if (!payloadVersion || payloadVersion !== current) return error();
  return {
    kind: 'release',
    version: current,
    name: typeof record.name === 'string' ? record.name : null,
    body: typeof record.body === 'string' ? record.body : '',
    htmlUrl: validateReleaseHtmlUrl(record.htmlUrl),
  };
}

function isZeroVersion(version: StrictVersion): boolean {
  return version.major === 0 && version.minor === 0 && version.patch === 0;
}

/** -1 | 0 | 1, or null when either side is not a strict version. */
export function compareStrictVersions(a: unknown, b: unknown): -1 | 0 | 1 | null {
  const left = parseStrictVersion(a);
  const right = parseStrictVersion(b);
  if (!left || !right) return null;
  const order = [left.major, left.minor, left.patch];
  const other = [right.major, right.minor, right.patch];
  for (let i = 0; i < 3; i++) {
    if (order[i] !== other[i]) return order[i] > other[i] ? 1 : -1;
  }
  return 0;
}

/**
 * R1 truth table, exactly:
 * current malformed/'0.0.0'/absent -> noop (current-invalid), no write.
 * lastSeen absent/null/malformed/'0.0.0' -> seed(current).
 * equal -> noop (already-seen). Downgrade -> seed(current) reset.
 * Upgrade -> fetch. Seed/fetch versions are normalized, never raw input.
 */
export function decideChangelog(input: {
  current?: unknown;
  lastSeen?: unknown;
}): ChangelogDecision {
  const current = parseStrictVersion(input?.current);
  if (!current || isZeroVersion(current)) {
    return { action: 'noop', reason: 'current-invalid' };
  }
  const version = formatStrictVersion(current);
  const lastSeen = parseStrictVersion(input?.lastSeen);
  if (!lastSeen || isZeroVersion(lastSeen)) {
    return { action: 'seed', version };
  }
  const comparison = compareStrictVersions(version, formatStrictVersion(lastSeen));
  if (comparison === 0) return { action: 'noop', reason: 'already-seen' };
  if (comparison === null || comparison < 0) return { action: 'seed', version };
  return { action: 'fetch', version, previousVersion: formatStrictVersion(lastSeen) };
}

/**
 * The only clickable URL shape: https://github.com/YamsSE/Arc-Power/<path>.
 * Returns the normalized href, or null otherwise (http, other hosts/repos,
 * credentials, ports, whitespace/control chars, non-strings, other schemes).
 */
export function validateReleaseHtmlUrl(url: unknown): string | null {
  if (typeof url !== 'string' || url.length === 0) return null;
  if (/[\s\\]/.test(url)) return null;
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  if (parsed.protocol !== 'https:') return null;
  if (parsed.hostname.toLowerCase() !== 'github.com') return null;
  if (parsed.username || parsed.password || parsed.port) return null;
  const prefix = '/YamsSE/Arc-Power/';
  if (parsed.pathname.length <= prefix.length) return null;
  if (parsed.pathname.slice(0, prefix.length).toLowerCase() !== prefix.toLowerCase()) return null;
  return parsed.href;
}

export type ChangelogInlineSpan =
  | { kind: 'text'; text: string }
  | { kind: 'bold'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'link'; text: string; href: string };

export type ChangelogBlock =
  | { kind: 'heading'; level: 3 | 4; text: string }
  | { kind: 'paragraph'; spans: ChangelogInlineSpan[] }
  | { kind: 'list'; items: Array<{ depth: 0 | 1; spans: ChangelogInlineSpan[] }> };

export interface ParsedReleaseBody {
  blocks: ChangelogBlock[];
  truncated: boolean;
}

/**
 * Renderer-side cap complementing the native 256 KiB body cap: source past
 * 32 KiB of characters is cut at a line boundary and the dialog shows a
 * truncation notice.
 */
export const CHANGELOG_BODY_MAX_CHARS = 32 * 1024;

const BARE_URL_RE = /https?:\/\/[^\s<>"'()\[\]]+/g;

function pushText(spans: ChangelogInlineSpan[], text: string): void {
  if (!text) return;
  const last = spans[spans.length - 1];
  if (last?.kind === 'text') last.text += text;
  else spans.push({ kind: 'text', text });
}

function spanText(spans: ChangelogInlineSpan[]): string {
  return spans.map((span) => span.text).join('');
}

/**
 * Inline subset: `code`, **bold**, [text](url), bare URLs. Links become a
 * link span only when validateReleaseHtmlUrl passes; every other target
 * degrades to its visible text. Raw HTML stays literal characters.
 */
export function parseReleaseInline(text: string): ChangelogInlineSpan[] {
  const spans: ChangelogInlineSpan[] = [];
  let buffer = '';
  const flush = (): void => { pushText(spans, buffer); buffer = ''; };
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (ch === '`') {
      const end = text.indexOf('`', i + 1);
      if (end > i + 1) {
        flush();
        spans.push({ kind: 'code', text: text.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }
    if (ch === '!' && text[i + 1] === '[') {
      const close = text.indexOf('](', i + 2);
      const end = close >= 0 ? text.indexOf(')', close + 2) : -1;
      if (close >= 0 && end > close) {
        buffer += text.slice(i + 2, close);
        i = end + 1;
        continue;
      }
    }
    if (ch === '[') {
      const close = text.indexOf('](', i + 1);
      const end = close >= 0 ? text.indexOf(')', close + 2) : -1;
      if (close >= 0 && end > close) {
        const label = text.slice(i + 1, close);
        const href = validateReleaseHtmlUrl(text.slice(close + 2, end).trim());
        flush();
        if (href) spans.push({ kind: 'link', text: label, href });
        else pushText(spans, label);
        i = end + 1;
        continue;
      }
    }
    if ((ch === '*' && text[i + 1] === '*') || (ch === '_' && text[i + 1] === '_')) {
      const marker = text.slice(i, i + 2);
      const end = text.indexOf(marker, i + 2);
      if (end > i + 2) {
        flush();
        spans.push({ kind: 'bold', text: text.slice(i + 2, end) });
        i = end + 2;
        continue;
      }
    }
    if (ch === 'h') {
      BARE_URL_RE.lastIndex = 0;
      const match = BARE_URL_RE.exec(text.slice(i));
      if (match && match.index === 0) {
        let candidate = match[0];
        while (/[.,;:!?]$/.test(candidate)) candidate = candidate.slice(0, -1);
        flush();
        const href = validateReleaseHtmlUrl(candidate);
        if (href) spans.push({ kind: 'link', text: candidate, href });
        else pushText(spans, candidate);
        buffer += text.slice(i + candidate.length, i + match[0].length);
        i += match[0].length;
        continue;
      }
    }
    buffer += ch;
    i++;
  }
  flush();
  return spans;
}

/**
 * Safe markdown subset -> structured blocks. Pinned heading levels:
 * '#' and '##' render as h3 (dialog title is h2), '###'+ as h4. Bullets
 * carry depth 0/1 from indentation; '- [ ]' markers stripped. Fenced code
 * renders as inert paragraph text, never interpreted as markup.
 */
export function parseReleaseBody(
  body: unknown,
  options?: { maxChars?: number },
): ParsedReleaseBody {
  if (typeof body !== 'string' || body.length === 0) {
    return { blocks: [], truncated: false };
  }
  const maxChars = options?.maxChars !== undefined
    && Number.isSafeInteger(options.maxChars) && options.maxChars > 0
    ? options.maxChars
    : CHANGELOG_BODY_MAX_CHARS;
  let source = body.replace(/\r\n?/g, '\n');
  let truncated = false;
  if (source.length > maxChars) {
    truncated = true;
    const cut = source.lastIndexOf('\n', maxChars);
    source = cut > 0 ? source.slice(0, cut) : source.slice(0, maxChars);
  }

  const blocks: ChangelogBlock[] = [];
  let paragraph: string[] = [];
  let listItems: Array<{ depth: 0 | 1; spans: ChangelogInlineSpan[] }> | null = null;
  let fence: string[] | null = null;

  const flushParagraph = (): void => {
    if (paragraph.length === 0) return;
    blocks.push({ kind: 'paragraph', spans: parseReleaseInline(paragraph.join(' ')) });
    paragraph = [];
  };
  const flushList = (): void => {
    if (!listItems || listItems.length === 0) { listItems = null; return; }
    blocks.push({ kind: 'list', items: listItems });
    listItems = null;
  };
  const flushFence = (): void => {
    if (!fence) return;
    blocks.push({ kind: 'paragraph', spans: [{ kind: 'text', text: fence.join('\n') }] });
    fence = null;
  };

  for (const line of source.split('\n')) {
    if (fence) {
      if (/^\s*```/.test(line)) flushFence();
      else fence.push(line);
      continue;
    }
    if (/^\s*```/.test(line)) {
      flushParagraph(); flushList();
      fence = [];
      continue;
    }
    if (line.trim() === '') { flushParagraph(); flushList(); continue; }

    const heading = /^(#{1,6})\s+(.*)$/.exec(line);
    if (heading) {
      flushParagraph(); flushList();
      blocks.push({
        kind: 'heading',
        level: heading[1].length <= 2 ? 3 : 4,
        text: spanText(parseReleaseInline(heading[2].trim())),
      });
      continue;
    }

    const bullet = /^(\s*)(?:[-*+]\s+|\d+[.)]\s+)(.*)$/.exec(line);
    if (bullet) {
      flushParagraph();
      if (!listItems) listItems = [];
      const indent = bullet[1].replace(/\t/g, '  ').length;
      const content = bullet[2].replace(/^\[[ xX]\]\s+/, '');
      listItems.push({
        depth: indent >= 2 ? 1 : 0,
        spans: parseReleaseInline(content.trim()),
      });
      continue;
    }

    flushList();
    paragraph.push(line.trim());
  }
  flushFence();
  flushParagraph();
  flushList();
  return { blocks, truncated };
}

/** Example-only fixture for the Settings preview. Never a published release. */
export const PREVIEW_CHANGELOG: ChangelogLatest & { notice: string } = {
  version: '1.4.1',
  name: null,
  htmlUrl: null,
  publishedAt: null,
  notice: 'Preview only — these are example notes, not a published release.',
  body: [
    '## Added',
    '- [Example] A **new** example capability with `exampleCode` inline.',
    '  - [Example] A nested example detail under the item above.',
    '- [Example] Another example addition to preview the layout.',
    '',
    '## Fixed',
    '- [Example] An example fix for a preview-only problem.',
    '',
    '## Changed',
    '- [Example] An example behaviour change, described in plain words.',
  ].join('\n'),
};