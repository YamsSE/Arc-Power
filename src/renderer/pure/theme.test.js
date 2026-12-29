import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { DEFAULT_THEME, THEMES, isValidTheme } from './theme.ts';

const EXPECTED_THEMES = ['classic', 'dark', 'midnight', 'light', 'red', 'yellow'];

test('stock theme is classic and leads the canonical list', () => {
  assert.equal(DEFAULT_THEME, 'classic');
  assert.equal(THEMES[0], 'classic');
  assert.deepEqual([...THEMES], EXPECTED_THEMES);
});

test('isValidTheme accepts only the six canonical ids', () => {
  for (const id of EXPECTED_THEMES) {
    assert.equal(isValidTheme(id), true, id);
  }
  for (const invalid of [undefined, null, '', 'Dark', 'system', 'arc', 42, {}]) {
    assert.equal(isValidTheme(invalid), false, JSON.stringify(invalid));
  }
});

test('host mirrors keep classic as the missing-theme fallback', () => {
  const bootstrap = readFileSync(new URL('../theme-bootstrap.js', import.meta.url), 'utf8');
  assert.match(
    bootstrap,
    /document\.documentElement\.dataset\.theme = THEMES\.includes\(value\) \? value : 'classic'/,
  );
  assert.doesNotMatch(bootstrap, /\?\? ['"]dark['"]|\|\| ['"]dark['"]|:\s*['"]dark['"]/);

  const profileStore = readFileSync(new URL('../../../src/main/store/profile-store.js', import.meta.url), 'utf8');
  assert.match(profileStore, /const THEMES = \['classic', 'dark', 'midnight', 'light', 'red', 'yellow'\]/);
  assert.doesNotMatch(profileStore, /theme:\s*'dark'/);
  assert.match(profileStore, /theme: 'classic'/);
  assert.match(profileStore, /theme: THEMES\.includes\(data\.theme\) \? data\.theme : 'classic'/);
  assert.match(profileStore, /theme: THEMES\.includes\(settings\.theme\) \? settings\.theme : 'classic'/);

  const settings = readFileSync(new URL('../../../src-tauri/src/backend/settings.rs', import.meta.url), 'utf8');
  assert.match(settings, /pub const DEFAULT_THEME: &str = "classic"/);
  assert.match(settings, /const THEMES: &\[&str\] = &\["classic", "dark", "midnight", "light", "red", "yellow"\]/);

  const tray = readFileSync(new URL('../../../src-tauri/src/tray.rs', import.meta.url), 'utf8');
  assert.doesNotMatch(tray, /unwrap_or\("dark"\)/);
  assert.match(tray, /fn tray_theme\(settings: &Value\) -> &str/);
  assert.match(tray, /settings\.get\("theme"\)\.and_then\(Value::as_str\)\.unwrap_or\(DEFAULT_THEME\)/);
  assert.match(tray, /"theme": tray_theme\(&settings\)/);

  const monitoring = readFileSync(new URL('../pages/monitoring.ts', import.meta.url), 'utf8');
  assert.doesNotMatch(monitoring, /\?\? 'dark'/);
  assert.match(monitoring, /document\.documentElement\.dataset\.theme \?\? DEFAULT_THEME/);
});