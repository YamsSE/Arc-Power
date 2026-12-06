// Arc Power section flow (shared by the live panel and the editor preview).
//
// The row plan's Y offset is a transform: it must nudge a section without
// letting its text paint over the next section's text. A transform does not
// reserve flow space, so this helper:
//   1. applies the plan gap as the section's top margin;
//   2. measures the real flow gaps (CSS base margin + plan gap) before any
//      positive reserve is added;
//   3. adds a bottom padding equal to a positive Y offset, which grows the
//      section's flow box and pushes the next section down by the same amount;
//   4. clamps a negative Y offset to the measured gap above, so it can use the
//      gap but never enter the previous section's text.
// X stays a plain transform; the panel clips at its edge, so a horizontal
// nudge cannot cross the dashed preview guide. Both surfaces call this same
// function, so the preview cannot drift from the live panel.

export interface ArcPowerSectionFlowEntry {
  block: HTMLElement;
  gap: number;
  offset: { x: number; y: number };
  flowBottom: number;
}

export function applyArcPowerSectionFlow(
  panel: HTMLElement,
  entries: readonly ArcPowerSectionFlowEntry[],
): void {
  if (entries.length === 0) return;
  // Reset to the base flow before measuring. marginTop carries the plan gap;
  // padding/transform are cleared so the rects are the real layout boxes.
  for (const { block, gap } of entries) {
    block.style.marginTop = gap > 0 ? `${gap}px` : '';
    block.style.paddingBottom = '';
    block.style.transform = '';
  }
  const panelStyle = getComputedStyle(panel);
  const borderTop = Number.parseFloat(panelStyle.borderTopWidth) || 0;
  const panelTop = panel.getBoundingClientRect().top + borderTop;
  const rects = entries.map(({ block }) => block.getBoundingClientRect());
  const gaps = rects.map((rect, index) => index === 0
    ? rect.top - panelTop
    : rect.top - rects[index - 1].bottom);
  // Positive Y reserves its own flow space; the next section starts below it.
  for (const { block, flowBottom } of entries) {
    block.style.paddingBottom = flowBottom > 0 ? `${flowBottom}px` : '';
  }
  entries.forEach(({ block, offset }, index) => {
    const availableAbove = Math.max(0, gaps[index] ?? 0);
    const y = offset.y < 0 ? Math.max(offset.y, -availableAbove) : offset.y;
    block.style.transform = offset.x !== 0 || y !== 0 ? `translate(${offset.x}px, ${y}px)` : '';
  });
}
