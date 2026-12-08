# Read-only pre-flight for docs/manual-verification/non-intel-gpu.md.
# No GPU probe, no hardware write, no elevation, no service change.
# Run from the repository root:
#   powershell -NoProfile -ExecutionPolicy Bypass -File ./docs/manual-verification/non-intel-gpu-preflight.ps1
$ErrorActionPreference = 'Continue'

Write-Output '=== Display class devices (PNP ids) ==='
try {
    Get-PnpDevice -Class Display -PresentOnly |
        Select-Object Status, FriendlyName, InstanceId |
        Format-List
} catch {
    Write-Output ("Get-PnpDevice failed: " + $_.Exception.Message)
}

Write-Output '=== Win32 video controllers ==='
try {
    Get-CimInstance Win32_VideoController |
        Select-Object Name, PNPDeviceID, AdapterCompatibility, DriverVersion |
        Format-List
} catch {
    Write-Output ("Win32_VideoController failed: " + $_.Exception.Message)
}

Write-Output '=== CPU base clock (registry ~MHz) ==='
$cpuKey = 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0'
try {
    $mhz = (Get-ItemProperty -LiteralPath $cpuKey -Name '~MHz' -ErrorAction Stop).'~MHz'
    Write-Output ("~MHz = " + $mhz)
} catch {
    Write-Output ("~MHz read failed: " + $_.Exception.Message)
}

Write-Output '=== PDH % Processor Performance (may fail with c0000bc4) ==='
try {
    $sample = Get-Counter '\Processor Information(_Total)\% Processor Performance' -ErrorAction Stop
    $sample.CounterSamples |
        Select-Object Path, CookedValue |
        Format-List
} catch {
    Write-Output ("PDH failed (record this either way): " + $_.Exception.Message)
}

Write-Output '=== AMD ADL library presence ==='
$adl = Join-Path $env:SystemRoot 'System32\atiadlxx.dll'
if (Test-Path -LiteralPath $adl) {
    Get-Item -LiteralPath $adl |
        Select-Object FullName, Length, LastWriteTime |
        Format-List
} else {
    Write-Output 'atiadlxx.dll is NOT present in System32'
}

Write-Output '=== Done: no hardware was written ==='
