$ErrorActionPreference = 'Stop'
$source = Get-Content -Raw (Join-Path $PSScriptRoot 'uninstall-worker.nsi')
if ($source -notmatch 'WriteUninstaller') { throw 'Generator must contain the uninstaller' }
if ($source -notmatch 'ReadRegStr.*InstallLocation') { throw 'Registered path check missing' }
if ($source -notmatch 'QueryFullProcessImageNameW') { throw 'Parent image check missing' }
if ($source -notmatch 'SetErrorLevel 1') { throw 'Worker must fail closed' }
if ($source -match '(?im)^\s*(RMDir|DeleteRegKey|DeleteRegValue|Delete)\s') { throw 'Incomplete worker must not delete files or registry values' }
Write-Output 'Offline fail-closed source checks passed (not a runtime safety test).'
