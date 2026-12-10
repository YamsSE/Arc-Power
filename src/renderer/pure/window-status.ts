/** Preserve host evidence, including additive fields unknown to this renderer. */
export function toWindowStatus<T extends object>(raw: T): T {
  return { ...raw };
}
