// Arc Power - error display text (pure, DOM-free).

/** The message of an Error, or String(value) for anything else. */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
