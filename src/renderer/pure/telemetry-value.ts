// Arc Power - shared numeric formatting for the live telemetry readouts.
//
// The Metrics tiles (Monitoring) and the Dashboard read the same telemetry
// sample. A missing, null or non-finite field is an UNAVAILABLE sensor read:
// it renders '-' and never a fabricated 0 (0 °C would read as a real
// measurement). A genuine zero from a successful read is preserved.
//
// Kept DOM-free so the availability rule is unit-tested for present / absent /
// null values (test/telemetry-vram-temp.test.ts).

export function formatTelemetryValue(value: number | null | undefined, decimals = 0): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '-';
  return decimals > 0 ? value.toFixed(decimals) : String(Math.round(value));
}
