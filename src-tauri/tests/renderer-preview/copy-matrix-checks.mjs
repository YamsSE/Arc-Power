// Automated copy checks for the renderer-preview copy matrix.
//
// The in-page expression gathers a small JSON snapshot from the live DOM:
// exact visible text presence, horizontal overflow, and clipped/truncated
// text. The Node-side interpreter turns that snapshot into stable check
// records so the matrix/report shape can be unit-tested without a browser.

export const COPY_CHECK_CATEGORIES = Object.freeze(['text-presence', 'overflow', 'truncation']);
export const COPY_CHECK_NAMES = Object.freeze({
  'text-presence': 'expected copy visible',
  overflow: 'no horizontal overflow',
  truncation: 'no clipped or truncated text',
});

function compactSpec(surface) {
  return {
    selector: surface.selector,
    expectedTexts: surface.expectedTexts.map((item) => ({
      name: item.name ?? item.text,
      text: item.text,
    })),
    overflowIgnoreSelectors: surface.overflowIgnoreSelectors ?? [],
    truncationIgnoreSelectors: surface.truncationIgnoreSelectors ?? [],
  };
}

/**
 * Build the CDP Runtime.evaluate expression that snapshots the surface DOM.
 * The expression never mutates the page (except normal read-only layout
 * measurement) and returns plain JSON values.
 */
export function buildSurfaceCheckExpression(surface) {
  if (!surface || typeof surface !== 'object') throw new Error('buildSurfaceCheckExpression requires a surface manifest entry');
  const spec = compactSpec(surface);
  return '(() => {' +
    ' const spec = ' + JSON.stringify(spec) + ';' +
    ' const normalize = (value) => String(value ?? "").replace(/\\s+/g, " ").trim();' +
    ' const root = document.querySelector(spec.selector);' +
    ' const viewport = { innerWidth: window.innerWidth, innerHeight: window.innerHeight };' +
    ' if (!root) {' +
    '   return {' +
    '     rootFound: false, viewport,' +
    '     root: null,' +
    '     textPresence: { expected: spec.expectedTexts.length, matched: 0, missing: spec.expectedTexts.map((item) => ({ name: item.name, text: item.text })) },' +
    '     overflow: [{ kind: "surface-root-missing", selector: spec.selector }],' +
    '     truncation: []' +
    '   };' +
    ' }' +
    ' const rootRect = root.getBoundingClientRect();' +
    ' const styleOf = (el) => getComputedStyle(el);' +
    ' const isVisible = (el) => {' +
    '   if (!el || !(el instanceof Element)) return false;' +
    '   if (el.hidden) return false;' +
    '   if (el.closest("[hidden]")) return false;' +
    '   if (el.getClientRects().length === 0) return false;' +
    '   const rect = el.getBoundingClientRect();' +
    '   if (rect.width <= 0 || rect.height <= 0) return false;' +
    '   const style = styleOf(el);' +
    '   return style.display !== "none" && style.visibility !== "hidden" && style.visibility !== "collapse";' +
    ' };' +
    ' const ignoredBy = (el, selectors) => selectors.some((selector) => {' +
    '   try { return el.matches(selector) || !!el.closest(selector); } catch { return false; }' +
    ' });' +
    ' const snippet = (value) => { const text = normalize(value); return text.length > 90 ? text.slice(0, 87) + "..." : text; };' +
    ' const describe = (el) => ({' +
    '   tag: el.tagName.toLowerCase(),' +
    '   className: typeof el.className === "string" ? el.className : "",' +
    '   text: snippet(el.textContent)' +
    ' });' +
    ' const allElements = [root, ...root.querySelectorAll("*")];' +
    ' const visibleElements = allElements.filter(isVisible);' +
    ' const visibleTexts = visibleElements.map((el) => normalize(el.textContent));' +
    ' const missing = [];' +
    ' let matched = 0;' +
    ' for (const item of spec.expectedTexts) {' +
    '   const expected = normalize(item.text);' +
    '   if (visibleTexts.some((text) => text === expected)) matched += 1;' +
    '   else missing.push({ name: item.name, text: item.text });' +
    ' }' +
    ' const overflow = [];' +
    ' const pushOverflow = (entry) => { if (overflow.length < 25) overflow.push(entry); };' +
    ' if (document.documentElement.scrollWidth > viewport.innerWidth + 1) {' +
    '   pushOverflow({ kind: "document-horizontal-overflow", scrollWidth: document.documentElement.scrollWidth, clientWidth: viewport.innerWidth });' +
    ' }' +
    ' if (document.body && document.body.scrollWidth > viewport.innerWidth + 1) {' +
    '   pushOverflow({ kind: "body-horizontal-overflow", scrollWidth: document.body.scrollWidth, clientWidth: viewport.innerWidth });' +
    ' }' +
    ' if (root.scrollWidth > root.clientWidth + 1) {' +
    '   pushOverflow({ kind: "surface-horizontal-overflow", scrollWidth: root.scrollWidth, clientWidth: root.clientWidth });' +
    ' }' +
    ' if (rootRect.left < -1 || rootRect.right > viewport.innerWidth + 1) {' +
    '   pushOverflow({ kind: "surface-outside-viewport", left: rootRect.left, right: rootRect.right, viewportWidth: viewport.innerWidth });' +
    ' }' +
    ' const boundsLeft = Math.max(0, rootRect.left) - 1;' +
    ' const boundsRight = Math.min(viewport.innerWidth, rootRect.right) + 1;' +
    ' const skipOverflowTags = new Set(["SCRIPT", "STYLE", "LINK", "META", "TEMPLATE", "BR", "HR", "PATH", "SVG", "CANVAS", "OPTION"]);' +
    ' for (const el of visibleElements) {' +
    '   if (el === root || skipOverflowTags.has(el.tagName)) continue;' +
    '   if (el.closest("svg")) continue;' +
    '   if (el.closest("[aria-hidden=\\"true\\"]")) continue;' +
    '   if (ignoredBy(el, spec.overflowIgnoreSelectors)) continue;' +
    '   const style = styleOf(el);' +
    '   if (style.position === "fixed") continue;' +
    '   const rect = el.getBoundingClientRect();' +
    '   if (rect.width <= 0 || rect.height <= 0) continue;' +
    '   if (rect.right > boundsRight || rect.left < boundsLeft) {' +
    '     pushOverflow({' +
    '       kind: "element-outside-surface-bounds", ...describe(el),' +
    '       left: Math.round(rect.left * 10) / 10, right: Math.round(rect.right * 10) / 10,' +
    '       boundsLeft: Math.round(boundsLeft * 10) / 10, boundsRight: Math.round(boundsRight * 10) / 10' +
    '     });' +
    '   }' +
    ' }' +
    ' const truncation = [];' +
    ' const pushTruncation = (entry) => { if (truncation.length < 25) truncation.push(entry); };' +
    ' const skipTruncationTags = new Set(["SCRIPT", "STYLE", "LINK", "META", "TEMPLATE", "BR", "HR", "PATH", "SVG", "CANVAS", "INPUT", "TEXTAREA", "SELECT", "OPTION"]);' +
    ' for (const el of visibleElements) {' +
    '   if (el === root || skipTruncationTags.has(el.tagName)) continue;' +
    '   if (el.closest("svg")) continue;' +
    '   if (el.closest("[aria-hidden=\\"true\\"]")) continue;' +
    '   if (ignoredBy(el, spec.truncationIgnoreSelectors)) continue;' +
    '   const directText = [...el.childNodes].filter((node) => node.nodeType === 3).map((node) => node.textContent || "").join("").trim();' +
    '   if (directText.length === 0) continue;' +
    '   const style = styleOf(el);' +
    '   const rect = el.getBoundingClientRect();' +
    '   const range = document.createRange();' +
    '   const directTextNodes = [...el.childNodes].filter((node) => node.nodeType === 3 && (node.textContent || "").trim().length > 0);' +
    '   if (directTextNodes.length > 0) {' +
    '     range.setStartBefore(directTextNodes[0]);' +
    '     range.setEndAfter(directTextNodes[directTextNodes.length - 1]);' +
    '   } else {' +
    '     range.selectNodeContents(el);' +
    '   }' +
    '   const contentRect = range.getBoundingClientRect();' +
    '   const textRect = contentRect.width > 0 && contentRect.height > 0 ? contentRect : rect;' +
    '   const scrollableX = style.overflowX === "auto" || style.overflowX === "scroll";' +
    '   const scrollableY = style.overflowY === "auto" || style.overflowY === "scroll";' +
    '   const clipX = !scrollableX && (style.overflowX === "hidden" || style.overflowX === "clip") && el.scrollWidth > el.clientWidth + 2;' +
    '   const clipY = !scrollableY && (style.overflowY === "hidden" || style.overflowY === "clip") && el.scrollHeight > el.clientHeight + 2;' +
    '   const ellipsis = style.textOverflow === "ellipsis" && el.scrollWidth > el.clientWidth + 2;' +
    '   const lineClamp = style.webkitLineClamp && style.webkitLineClamp !== "none" && style.webkitLineClamp !== "0" && el.scrollHeight > el.clientHeight + 2;' +
    '   if (clipX || clipY || ellipsis || lineClamp) {' +
    '     pushTruncation({' +
    '       kind: "element-text-clipped", ...describe(el),' +
    '       overflowX: style.overflowX, overflowY: style.overflowY, textOverflow: style.textOverflow, webkitLineClamp: style.webkitLineClamp,' +
    '       scrollWidth: el.scrollWidth, clientWidth: el.clientWidth, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight' +
    '     });' +
    '     continue;' +
    '   }' +
    '   let ancestor = el.parentElement;' +
    '   let checkClipX = true;' +
    '   let checkClipY = true;' +
    '   while (ancestor && ancestor !== root) {' +
    '     const ancestorStyle = styleOf(ancestor);' +
    '     const ancestorRect = ancestor.getBoundingClientRect();' +
    '     if (ancestorStyle.overflowX === "auto" || ancestorStyle.overflowX === "scroll") checkClipX = false;' +
    '     if (ancestorStyle.overflowY === "auto" || ancestorStyle.overflowY === "scroll") checkClipY = false;' +
    '     if (!checkClipX && !checkClipY) break;' +
    '     if (isVisible(ancestor)) {' +
    '       const clippedX = checkClipX && (ancestorStyle.overflowX === "hidden" || ancestorStyle.overflowX === "clip") && (textRect.left < ancestorRect.left - 2 || textRect.right > ancestorRect.right + 2);' +
    '       const clippedY = checkClipY && (ancestorStyle.overflowY === "hidden" || ancestorStyle.overflowY === "clip") && (textRect.top < ancestorRect.top - 2 || textRect.bottom > ancestorRect.bottom + 2);' +
    '       if (clippedX || clippedY) {' +
    '         pushTruncation({' +
    '           kind: "text-clipped-by-ancestor", ...describe(el),' +
    '           ancestor: { tag: ancestor.tagName.toLowerCase(), className: typeof ancestor.className === "string" ? ancestor.className : "" },' +
    '           rect: { top: textRect.top, bottom: textRect.bottom, left: textRect.left, right: textRect.right, height: textRect.height },' +
    '           ancestorRect: { top: ancestorRect.top, bottom: ancestorRect.bottom, left: ancestorRect.left, right: ancestorRect.right, height: ancestorRect.height },' +
    '           style: { fontSize: style.fontSize, lineHeight: style.lineHeight, marginTop: style.marginTop, marginBottom: style.marginBottom, whiteSpace: style.whiteSpace, wordBreak: style.wordBreak },' +
    '           clippedX, clippedY' +
    '         });' +
    '         break;' +
    '       }' +
    '     }' +
    '     ancestor = ancestor.parentElement;' +
    '   }' +
    ' }' +
    ' return {' +
    '   rootFound: true,' +
    '   viewport,' +
    '   root: {' +
    '     selector: spec.selector,' +
    '     clientWidth: root.clientWidth, scrollWidth: root.scrollWidth,' +
    '     rect: { left: rootRect.left, right: rootRect.right, width: rootRect.width, height: rootRect.height }' +
    '   },' +
    '   textPresence: { expected: spec.expectedTexts.length, matched, missing },' +
    '   overflow,' +
    '   truncation' +
    ' };' +
    ' })()';
}

/**
 * Convert a DOM snapshot into the three stable check records recorded in the
 * copy-matrix report. Pure so unit tests can pin pass/fail interpretation.
 */
export function interpretSurfaceCheckSnapshot(surface, snapshot) {
  const expectedCount = surface.expectedTexts.length;
  if (!snapshot || snapshot.rootFound !== true) {
    const reason = snapshot && snapshot.rootFound === false ? 'surface root not found: ' + surface.selector : 'surface snapshot unavailable';
    return COPY_CHECK_CATEGORIES.map((category) => ({
      category,
      name: COPY_CHECK_NAMES[category],
      ok: false,
      details: { reason },
    }));
  }
  const presence = snapshot.textPresence ?? { expected: expectedCount, matched: 0, missing: surface.expectedTexts.map((item) => ({ name: item.name ?? item.text, text: item.text })) };
  const overflow = Array.isArray(snapshot.overflow) ? snapshot.overflow : [];
  const truncation = Array.isArray(snapshot.truncation) ? snapshot.truncation : [];
  return [
    {
      category: 'text-presence',
      name: COPY_CHECK_NAMES['text-presence'],
      ok: presence.missing.length === 0 && presence.matched === expectedCount,
      details: {
        expected: expectedCount,
        matched: presence.matched,
        missing: presence.missing,
      },
    },
    {
      category: 'overflow',
      name: COPY_CHECK_NAMES.overflow,
      ok: overflow.length === 0,
      details: {
        viewport: snapshot.viewport ?? null,
        root: snapshot.root ?? null,
        violations: overflow,
      },
    },
    {
      category: 'truncation',
      name: COPY_CHECK_NAMES.truncation,
      ok: truncation.length === 0,
      details: {
        violations: truncation,
      },
    },
  ];
}

export function checksOk(checks) {
  return Array.isArray(checks) && checks.length > 0 && checks.every((check) => check.ok === true);
}

export function failedCheckNames(checks) {
  return Array.isArray(checks) ? checks.filter((check) => check.ok !== true).map((check) => check.name) : [];
}
