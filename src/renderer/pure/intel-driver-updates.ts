export type IntelDriverKind = 'arc' | 'pro';

export interface IntelDriverChangelogEntry {
  text: string;
  kind: 'heading' | 'item';
  children?: IntelDriverChangelogEntry[];
}

export interface IntelDriverRelease {
  version: string;
  releaseDate: string | null;
  officialPageUrl: string;
  changelog: string[];
  changelogSections?: IntelDriverChangelogEntry[];
  sizeBytes?: number | null;
}

export interface IntelDriverUpdateCheck {
  arc: IntelDriverRelease | null;
  pro: IntelDriverRelease | null;
}

const DRIVER_CHECK_CACHE_MS = 15 * 60 * 1000;
const DRIVER_CHECK_RETRY_MS = 60 * 1000;

/** Cache complete checks briefly, but retry incomplete/offline checks after a short backoff. */
export function createIntelDriverCheckLoader(
  check: () => Promise<IntelDriverUpdateCheck>,
  { now = Date.now, cacheMs = DRIVER_CHECK_CACHE_MS, retryMs = DRIVER_CHECK_RETRY_MS } = {},
): () => Promise<IntelDriverUpdateCheck | null> {
  let request: Promise<IntelDriverUpdateCheck | null> | null = null;
  let expiresAt = 0;
  let pending = false;
  return () => {
    const currentTime = now();
    if (request && (pending || currentTime < expiresAt)) return request;
    const next = Promise.resolve().then(check).catch(() => null);
    request = next;
    pending = true;
    expiresAt = currentTime + retryMs;
    void next.then((result) => {
      if (request !== next) return;
      pending = false;
      const complete = result?.arc !== null && result?.arc !== undefined
        && result?.pro !== null && result?.pro !== undefined;
      expiresAt = now() + (complete ? cacheMs : retryMs);
    });
    return next;
  };
}

/** Retry an unavailable notice a limited number of times while its owner is current. */
export function watchIntelDriverCheck(
  load: () => Promise<IntelDriverUpdateCheck | null>,
  kind: IntelDriverKind,
  isCurrent: () => boolean,
  onResult: (check: IntelDriverUpdateCheck) => void,
  { schedule = (fn: () => void, delay: number) => window.setTimeout(fn, delay),
    cancel = (id: number) => window.clearTimeout(id) } = {},
): () => void {
  let stopped = false;
  let timer: number | null = null;
  let attempts = 0;
  const run = async () => {
    if (stopped || !isCurrent()) return;
    attempts++;
    const check = await Promise.resolve().then(() => stopped || !isCurrent() ? null : load()).catch(() => null);
    if (stopped || !isCurrent()) return;
    if (check?.[kind]) {
      onResult(check);
    } else if (attempts < 3) {
      timer = schedule(() => { timer = null; void run(); }, DRIVER_CHECK_RETRY_MS);
    }
  };
  // The card is attached later in the same render call.
  void Promise.resolve().then(run);
  return () => {
    stopped = true;
    if (timer !== null) cancel(timer);
    timer = null;
  };
}

/** Numeric-only versions can be ordered safely; suffixes are deliberately ambiguous. */
export function compareDriverVersions(latest: string, installed: string): number | null {
  const parse = (value: string): number[] | null => {
    const trimmed = value.trim();
    if (!/^\d+(?:\.\d+){0,3}$/.test(trimmed)) return null;
    const parts = trimmed.split('.').map(Number);
    if (parts.some((part) => !Number.isSafeInteger(part))) return null;
    while (parts.length < 4) parts.push(0);
    return parts;
  };
  const a = parse(latest);
  const b = parse(installed);
  if (!a || !b) return null;
  for (let i = 0; i < 4; i++) if (a[i] !== b[i]) return a[i] > b[i] ? 1 : -1;
  return 0;
}

export function intelDriverKind(
  gpuVendor: string | null | undefined,
  name: string,
  pciVendorId?: string | null,
): IntelDriverKind | null {
  const vendor = gpuVendor?.trim().toLowerCase() ?? '';
  const pciVendor = pciVendorId?.trim().replace(/^0x/i, '').toLowerCase() ?? '';
  const intelByPci = pciVendor === '8086' || pciVendor.endsWith('8086');
  // The mock (and some OS-only inventory rows) can omit gpuVendor while
  // retaining a stable Intel PCI id. A clear Arc model name is the final
  // fallback for older inventories that omit both vendor fields.
  if (!intelByPci && vendor !== 'intel' && !(vendor === '' && /\barc\b/i.test(name))) return null;
  if (/\barc\s+pro\b/i.test(name)) return 'pro';
  if (/\barc\b/i.test(name)) return 'arc';
  return null;
}

export function newerIntelRelease(kind: IntelDriverKind, installed: string, check: IntelDriverUpdateCheck): IntelDriverRelease | null {
  const release = check[kind];
  return release && compareDriverVersions(release.version, installed) === 1 ? release : null;
}
