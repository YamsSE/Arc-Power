// Executes the cleanup template only after replacing every OS boundary with a
// fake and every target with a child of a fresh temporary fixture directory.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

test('native UI and fallback refuse removal before touching files or registration', () => {
  const source = fs.readFileSync(path.join(__dirname, '../src/native_installer.rs'), 'utf8');
  for (const signature of ['pub fn uninstall_selected() -> Result<(), String>', 'fn uninstall() -> Result<i32, String>']) {
    const start = source.indexOf(signature);
    assert.notEqual(start, -1);
    assert.match(source.slice(start + signature.length), /^\s*\{\s*super::native_uninstall_handoff::ensure_safe_uninstall\(\)\?;/);
  }
});

function literal(value) { return `'${value.replaceAll("'", "''")}'`; }

function runFixture(mode) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'arc-uninstall-fixture-'));
  try {
    const install = path.join(root, 'install');
    const profile = path.join(root, 'profile');
    const registration = path.join(root, 'registration');
    const other = path.join(root, 'user-file');
    const helper = path.join(root, 'helper.ps1');
    for (const dir of [install, profile, registration]) fs.mkdirSync(dir);
    fs.writeFileSync(path.join(install, 'Arc Power.exe'), 'fixture');
    fs.writeFileSync(other, 'keep');
    const source = fs.readFileSync(path.join(__dirname, '../src/native_installer.rs'), 'utf8');
    const match = source.match(/let script = format!\(r#"([\s\S]*?)"#\);/);
    assert.ok(match, 'cleanup template found');
    const replacements = {
      pid: '12345', install_literal: literal(install), executable_literal: literal(path.join(install, 'Arc Power.exe')),
      script_literal: literal(helper), profile_literal: literal(profile), docs_literal: literal(path.join(root, 'logs')),
      cache_literals: '', cleanup_literals: [install, profile].map(literal).join(','), tasks: '', run_values: '',
      app_data_literal: literal(root), local_literal: literal(root), recovery_literal: literal('fake recovery'),
    };
    let script = match[1].replace(/\{([a-z_]+)\}/g, (_, key) => {
      assert.ok(Object.hasOwn(replacements, key), `unknown template variable ${key}`);
      return replacements[key];
    }).replaceAll('{{', '{').replaceAll('}}', '}');
    script = script.replace("'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Arc Power'", literal(registration));
    script = script.replace('if (-not $Retry) {', `
      $script:fakeParentChecks=0
      function Get-Process { param($Id, $ErrorAction) $script:fakeParentChecks++; if (${mode === 'parent-timeout' ? '$true' : '$script:fakeParentChecks -eq 1'}) { return @{ Id=$Id } } }
      function Get-OwnedProcesses { return @() }
      function Test-TuningQuarantine { return $true }
      function Test-TaskAbsent { param($name) return $true }
      function Test-RunValueAbsent { param($name) return $true }
      function Remove-ItemProperty { }
      function Start-Sleep { param($Milliseconds) }
      ${mode === 'remove-failure' ? 'function Remove-Exact { param($target) return $false }' : ''}
      ${mode === 'no-commit' ? '' : "[IO.File]::WriteAllText(($scriptPath+'.go'), [string]$PID)"}
      if (-not $Retry) {`);
    if (mode !== 'success') script = script.replaceAll('AddSeconds(60)', 'AddMilliseconds(10)');
    // The fake fixture has no task names, but remove the executable invocation
    // as a second boundary: no test may invoke the real task scheduler.
    script = script.replace('& schtasks.exe /delete /tn $name /f *> $null', '$null = $name');
    script = script.replace('Stop-Process -Id ([int]$process.ProcessId) -Force -ErrorAction Stop', 'throw "unexpected fake process"');
    fs.writeFileSync(helper, '\ufeff' + script);
    const powershell = path.join(process.env.SystemRoot, 'System32/WindowsPowerShell/v1.0/powershell.exe');
    const result = spawnSync(powershell, ['-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', helper], {
      env: { ...process.env, TEMP: root }, encoding: 'utf8', timeout: 15000,
    });
    assert.equal(result.status, mode === 'success' ? 0 : 1, result.stderr || result.error?.message);
    assert.equal(fs.existsSync(install), mode !== 'success');
    assert.equal(fs.existsSync(profile), mode !== 'success');
    assert.equal(fs.existsSync(registration), mode !== 'success');
    if (mode !== 'success') assert.ok(fs.readFileSync(helper + '.log', 'utf8').length > 0);
    assert.equal(fs.readFileSync(other, 'utf8'), 'keep');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
}

test('cleanup waits for its parent and verifies fake files and registration before success', () => {
  for (const mode of ['success', 'parent-timeout', 'no-commit', 'remove-failure']) runFixture(mode);
});
