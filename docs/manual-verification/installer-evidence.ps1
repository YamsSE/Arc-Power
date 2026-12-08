# Read-only evidence collector for the installer/uninstaller gate in
# docs/manual-verification/installer.md.
#
# Run inside the disposable elevated VM after each phase:
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File .\installer-evidence.ps1
#     -Phase installed -InstallerPath .\Arc-Power_Installer.exe -ExpectVersion 1.4.0
#
# The collector changes no machine state. Every fact comes from a read:
# Get-*, Test-Path, file hashing and registry value reads. It never starts the
# installer or the uninstaller and never writes a registry value, task, ACL or
# service. Its only write is its own evidence document,
# <OutDir>\<phase>-<yyyyMMdd-HHmmss>.json, created through the System.IO API
# together with the directory that holds it.
#
# stdout is a markdown table with the load-bearing fields; the JSON beside it is
# the durable record. The checklist carries the grep that proves this file has
# no state-changing verb.

[CmdletBinding()]
param(
    [string] $Phase = '',

    [string] $OutDir = '',

    [string] $InstallerPath = '',

    [string] $InstallDir = (Join-Path $env:ProgramFiles 'Arc Power'),

    [string] $ExpectVersion = ''
)

$ErrorActionPreference = 'Continue'

$validPhases = @('pre', 'installed', 'uninstalled', 'legacy')
if ($Phase -eq '') {
    Write-Error ("-Phase is required and must be one of: " + ($validPhases -join ', '))
    exit 2
}
if ($validPhases -notcontains $Phase) {
    Write-Error ("Unknown phase '" + $Phase + "'. Valid phases: " + ($validPhases -join ', '))
    exit 2
}
# $PSScriptRoot is not populated during parameter binding, so the default
# output directory is resolved here instead of in the param block.
if ($OutDir -eq '') {
    $OutDir = Join-Path $PSScriptRoot 'evidence'
}

$collectionErrors = @()
$warnings = @()

# These two helpers append to in-memory arrays only; nothing leaves the process.
function Add-CollectionError {
    param([string] $Message)
    $script:collectionErrors += $Message
}

function Add-Warning {
    param([string] $Message)
    $script:warnings += $Message
}

function Convert-RegistryKind {
    param($Kind)
    switch ([string] $Kind) {
        'String' { 'REG_SZ' }
        'ExpandString' { 'REG_EXPAND_SZ' }
        'DWord' { 'REG_DWORD' }
        'QWord' { 'REG_QWORD' }
        'MultiString' { 'REG_MULTI_SZ' }
        'Binary' { 'REG_BINARY' }
        'None' { 'REG_NONE' }
        default { 'REG_UNKNOWN' }
    }
}

function Get-RegistryValueDump {
    param([string] $Path)
    $dump = [ordered]@{
        path    = $Path
        present = $false
        values  = @()
        error   = $null
    }
    if (-not (Test-Path -LiteralPath $Path)) { return $dump }
    $dump['present'] = $true
    try {
        $key = Get-Item -LiteralPath $Path -ErrorAction Stop
        foreach ($name in @($key.GetValueNames())) {
            $kind = 'REG_UNKNOWN'
            try { $kind = Convert-RegistryKind ($key.GetValueKind($name)) } catch { }
            $value = $null
            try { $value = $key.GetValue($name, $null) } catch { }
            $dump['values'] += [ordered]@{ name = $name; kind = $kind; value = $value }
        }
    } catch {
        $dump['error'] = $_.Exception.Message
        Add-CollectionError ("Reading " + $Path + " failed: " + $_.Exception.Message)
    }
    return $dump
}

function Get-FileFacts {
    param([string] $Path)
    $facts = [ordered]@{
        path             = $Path
        exists           = $false
        bytes            = $null
        sha256           = $null
        fileVersion      = $null
        productVersion   = $null
        productName      = $null
        companyName      = $null
        legalCopyright   = $null
        lastWriteTimeUtc = $null
        error            = $null
    }
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $facts }
    $facts['exists'] = $true
    try {
        $item = Get-Item -LiteralPath $Path -ErrorAction Stop
        $facts['bytes'] = [long] $item.Length
        $facts['lastWriteTimeUtc'] = $item.LastWriteTimeUtc.ToString('o')
        $facts['fileVersion'] = $item.VersionInfo.FileVersion
        $facts['productVersion'] = $item.VersionInfo.ProductVersion
        # Properties -> Details fields the rebrand must carry for both the
        # installed payload and the installer artifact.
        $facts['productName'] = $item.VersionInfo.ProductName
        $facts['companyName'] = $item.VersionInfo.CompanyName
        $facts['legalCopyright'] = $item.VersionInfo.LegalCopyright
    } catch {
        $facts['error'] = $_.Exception.Message
    }
    try {
        $facts['sha256'] = (Get-FileHash -LiteralPath $Path -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant()
    } catch {
        Add-CollectionError ("Hashing " + $Path + " failed: " + $_.Exception.Message)
    }
    return $facts
}

function Get-DirectoryFacts {
    param([string] $Path, [int] $MaxChildren = 50)
    $facts = [ordered]@{
        path             = $Path
        exists           = $false
        fileCount        = 0
        bytes            = 0
        children         = @()
        lastWriteTimeUtc = $null
        error            = $null
    }
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) { return $facts }
    $facts['exists'] = $true
    try {
        $facts['lastWriteTimeUtc'] = (Get-Item -LiteralPath $Path -ErrorAction Stop).LastWriteTimeUtc.ToString('o')
        $measure = Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue |
            Measure-Object -Property Length -Sum
        $facts['fileCount'] = [int] $measure.Count
        if ($null -ne $measure.Sum) { $facts['bytes'] = [long] $measure.Sum }
        $children = @(Get-ChildItem -LiteralPath $Path -Force -ErrorAction SilentlyContinue |
            Select-Object -First $MaxChildren |
            ForEach-Object { $_.Name })
        $facts['children'] = $children
    } catch {
        $facts['error'] = $_.Exception.Message
        Add-CollectionError ("Enumerating " + $Path + " failed: " + $_.Exception.Message)
    }
    return $facts
}

function Get-ShortcutFacts {
    param([string] $Path)
    $facts = [ordered]@{
        path       = $Path
        exists     = $false
        bytes      = 0
        targetPath = $null
        error      = $null
    }
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $facts }
    $facts['exists'] = $true
    try { $facts['bytes'] = [long] (Get-Item -LiteralPath $Path -ErrorAction Stop).Length } catch { }
    try {
        # Reading a shortcut through WScript.Shell does not save it; no write
        # happens unless a caller invokes Save().
        $type = [type]::GetTypeFromProgID('WScript.Shell')
        if ($null -ne $type) {
            $shell = [Activator]::CreateInstance($type)
            $link = $shell.CreateShortcut($Path)
            $facts['targetPath'] = $link.TargetPath
        }
    } catch {
        $facts['error'] = $_.Exception.Message
    }
    return $facts
}

function Get-NormalizedPath {
    param([string] $Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { return '' }
    $value = $Path.Trim().Trim('"')
    if ($value.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
        $value = '\\' + $value.Substring(8)
    } elseif ($value.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
        $value = $value.Substring(4)
    }
    $value = $value.TrimEnd([char[]]"\/")
    return $value.ToLowerInvariant()
}

function Get-UninstallStringShape {
    param([string] $Value)
    if ([string]::IsNullOrWhiteSpace($Value)) { return 'none' }
    if (($Value -match '(?i)arc-power-uninstall-') -and ($Value -match '(?i)\.ps1') -and ($Value -match '(?i)-Retry')) {
        return 'legacy-powershell-retry'
    }
    if ($Value -match '(?i)uninstall\.exe') { return 'nsis-setup' }
    return 'other'
}

function Resolve-InstallerPath {
    param([string] $Path)
    $candidates = @()
    if ($Path -ne '') { $candidates += $Path }
    $candidates += (Join-Path $PSScriptRoot 'Arc-Power_Installer.exe')
    $candidates += (Join-Path $PSScriptRoot '..\..\dist\nsis-setup\Arc-Power_Installer.exe')
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    return ''
}

function Format-MarkdownCell {
    param($Value)
    if ($null -eq $Value) { return '' }
    $text = [string] $Value
    $text = $text.Replace('|', '\|').Replace("`r", ' ').Replace("`n", ' ')
    return $text.Trim()
}

# ---------------------------------------------------------------------------
# Machine identity. hypervisorPresent comes from the OS-reported
# Win32_ComputerSystem.HypervisorPresent flag, corroborated by the processor
# virtualization firmware flag; a VM record is only admissible with it.
# ---------------------------------------------------------------------------
$computerSystem = $null
$processors = @()
$operatingSystem = $null
try { $computerSystem = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction Stop } catch {
    Add-CollectionError ('Get-CimInstance Win32_ComputerSystem failed: ' + $_.Exception.Message)
}
try { $processors = @(Get-CimInstance -ClassName Win32_Processor -ErrorAction Stop) } catch {
    Add-CollectionError ('Get-CimInstance Win32_Processor failed: ' + $_.Exception.Message)
}
try { $operatingSystem = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction Stop } catch {
    Add-CollectionError ('Get-CimInstance Win32_OperatingSystem failed: ' + $_.Exception.Message)
}

$hypervisorPresent = $null
if ($null -ne $computerSystem) {
    $hvProperty = $computerSystem.PSObject.Properties['HypervisorPresent']
    if ($null -ne $hvProperty) { $hypervisorPresent = [bool] $hvProperty.Value }
}
$processorVirtualization = @()
foreach ($processor in $processors) {
    $processorVirtualization += [ordered]@{
        name                                    = $processor.Name
        virtualizationFirmwareEnabled           = $processor.VirtualizationFirmwareEnabled
        vmMonitorModeExtensions                 = $processor.VMMonitorModeExtensions
        secondLevelAddressTranslationExtensions = $processor.SecondLevelAddressTranslationExtensions
    }
}
$vmHints = @()
if ($null -ne $computerSystem) {
    if ($computerSystem.Manufacturer -match '(?i)Microsoft Corporation|VMware|VirtualBox|innotek|QEMU|Parallels|Xen') { $vmHints += 'manufacturer' }
    if ($computerSystem.Model -match '(?i)Virtual Machine|VMware|VirtualBox|QEMU|Parallels|HVM|Virtual') { $vmHints += 'model' }
}

$currentVersion = $null
try {
    $currentVersion = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction Stop
} catch {
    Add-CollectionError ('Reading Windows version key failed: ' + $_.Exception.Message)
}
$buildNumber = ''
$buildRevision = ''
if ($null -ne $currentVersion) {
    $buildNumber = [string] $currentVersion.CurrentBuildNumber
    if ($null -ne $currentVersion.UBR) { $buildRevision = [string] $currentVersion.UBR }
}
$windowsBuild = $buildNumber
if ($buildNumber -ne '' -and $buildRevision -ne '') { $windowsBuild = $buildNumber + '.' + $buildRevision }
if ($windowsBuild -eq '' -and $null -ne $operatingSystem) { $windowsBuild = [string] $operatingSystem.BuildNumber }

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
$isElevated = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

# ---------------------------------------------------------------------------
# Installer artifact.
# ---------------------------------------------------------------------------
$resolvedInstaller = Resolve-InstallerPath $InstallerPath
if ($resolvedInstaller -eq '') {
    Add-Warning 'No installer found: pass -InstallerPath so installerSha256 is recorded.'
} elseif ($InstallerPath -ne '' -and -not (Test-Path -LiteralPath $InstallerPath -PathType Leaf)) {
    Add-Warning ('The supplied -InstallerPath does not exist: ' + $InstallerPath)
}
$installerFacts = [ordered]@{
    path           = $resolvedInstaller
    exists         = $false
    bytes          = $null
    sha256         = $null
    fileVersion    = $null
    productVersion = $null
    error          = $null
}
if ($resolvedInstaller -ne '') {
    $installerFacts = Get-FileFacts $resolvedInstaller
}

# ---------------------------------------------------------------------------
# Machine state shared by every phase.
# ---------------------------------------------------------------------------
$uninstallKeyPath = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power'
$hklmDump = Get-RegistryValueDump ('HKLM:\' + $uninstallKeyPath)
$hkcuDump = Get-RegistryValueDump ('HKCU:\' + $uninstallKeyPath)

$runKeyDump = Get-RegistryValueDump 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValueNames = @('ArcPower', 'ArcPowerRTSS', 'Arc Power')
$runValues = [ordered]@{}
foreach ($runName in $runValueNames) {
    $match = $null
    foreach ($entry in @($runKeyDump['values'])) {
        if ($entry['name'] -eq $runName) { $match = $entry['value'] }
    }
    $runValues[$runName] = [ordered]@{ present = ($null -ne $match); value = $match }
}

$installDirFacts = Get-DirectoryFacts $InstallDir 200
$installedExe = Get-FileFacts (Join-Path $InstallDir 'Arc Power.exe')
$installedUninstaller = Get-FileFacts (Join-Path $InstallDir 'uninstall.exe')

$startMenuShortcut = Get-ShortcutFacts (Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\Arc Power.lnk')
$publicDesktopShortcut = Get-ShortcutFacts (Join-Path $env:PUBLIC 'Desktop\Arc Power.lnk')
$userDesktopShortcut = Get-ShortcutFacts (Join-Path ([Environment]::GetFolderPath('Desktop')) 'Arc Power.lnk')

$scheduledTasks = @()
$scheduledTasksAvailable = $true
try {
    $taskNames = @('ArcPowerStartup', 'ArcPowerBootApply', 'ArcPowerAppOnBoot', 'ArcPowerApplyOnBoot')
    foreach ($task in @(Get-ScheduledTask -ErrorAction Stop)) {
        if ($taskNames -contains $task.TaskName) {
            $scheduledTasks += [ordered]@{
                name  = $task.TaskName
                path  = $task.TaskPath
                state = [string] $task.State
            }
        }
    }
} catch {
    $scheduledTasksAvailable = $false
    Add-CollectionError ('Get-ScheduledTask failed: ' + $_.Exception.Message)
}

$appDataRoot = [Environment]::GetFolderPath('ApplicationData')
$profilePath = Join-Path $appDataRoot 'ArcPower'
$disposableCachePath = Join-Path $appDataRoot 'ArcPowerCache'
$webviewUserDataPath = Join-Path $appDataRoot 'ArcPowerTauriCache'
$profileFacts = Get-DirectoryFacts $profilePath 100
$disposableCacheFacts = Get-DirectoryFacts $disposableCachePath 20
$webviewUserDataFacts = Get-DirectoryFacts $webviewUserDataPath 20

$keepList = [ordered]@{}
foreach ($keptName in @('recording.json', 'runtime-version.json', 'TuningQuarantine')) {
    $keepList[$keptName] = Test-Path -LiteralPath (Join-Path $profilePath $keptName)
}

$tempCleanupPath = Join-Path $env:TEMP 'ArcPower-uninstall-cleanup.cmd'
$legacyTempScripts = @(Get-ChildItem -LiteralPath $env:TEMP -Filter 'arc-power-uninstall-*.ps1' -File -ErrorAction SilentlyContinue |
    Select-Object -First 10 | ForEach-Object { $_.Name })

# ---------------------------------------------------------------------------
# Phase-specific derived checks. These only evaluate what was read above.
# ---------------------------------------------------------------------------
$checks = [ordered]@{}

switch ($Phase) {
    'pre' {
        $checks['expectedCleanState'] = [ordered]@{
            installDirAbsent        = -not $installDirFacts['exists']
            hklmUninstallAbsent     = -not $hklmDump['present']
            hkcuLegacyAbsent        = -not $hkcuDump['present']
            startMenuShortcutAbsent = -not $startMenuShortcut['exists']
            desktopShortcutAbsent   = -not ($publicDesktopShortcut['exists'] -or $userDesktopShortcut['exists'])
            scheduledTasksAbsent    = ($scheduledTasks.Count -eq 0)
        }
        if (-not $checks['expectedCleanState']['installDirAbsent'] -or -not $checks['expectedCleanState']['hklmUninstallAbsent']) {
            Add-Warning 'This machine already carries an Arc Power install; pre-flight is only meaningful on a clean VM snapshot.'
        }
    }
    'installed' {
        $registeredVersion = $null
        $noModifyValue = $null
        $noRepairValue = $null
        foreach ($entry in @($hklmDump['values'])) {
            if ($entry['name'] -eq 'DisplayVersion') { $registeredVersion = [string] $entry['value'] }
            if ($entry['name'] -eq 'NoModify') { $noModifyValue = $entry['value'] }
            if ($entry['name'] -eq 'NoRepair') { $noRepairValue = $entry['value'] }
        }
        $versionMatch = $null
        if ($ExpectVersion -ne '' -and $null -ne $registeredVersion) {
            $versionMatch = ($registeredVersion -eq $ExpectVersion)
        }
        $checks['registration'] = [ordered]@{
            hklmUninstallPresent = $hklmDump['present']
            valueCount           = @($hklmDump['values']).Count
            registeredVersion    = $registeredVersion
            expectVersion        = $ExpectVersion
            expectVersionMatched = $versionMatch
            noModify             = $noModifyValue
            noRepair             = $noRepairValue
        }
        $checks['installedTree'] = [ordered]@{
            installDirExists            = $installDirFacts['exists']
            exePresent                  = $installedExe['exists']
            exeSha256                   = $installedExe['sha256']
            exeProductName              = $installedExe['productName']
            exeCompanyName              = $installedExe['companyName']
            exeLegalCopyright           = $installedExe['legalCopyright']
            uninstallerPresent          = $installedUninstaller['exists']
            uninstallerBytes            = $installedUninstaller['bytes']
            changelogPresent            = Test-Path -LiteralPath (Join-Path $InstallDir 'CHANGELOG.md')
            resourcesPresent            = Test-Path -LiteralPath (Join-Path $InstallDir 'resources')
            compatibilityBackendPresent = Test-Path -LiteralPath (Join-Path $InstallDir 'compatibility-backend')
        }
        $checks['shortcuts'] = [ordered]@{
            startMenu     = $startMenuShortcut['exists']
            publicDesktop = $publicDesktopShortcut['exists']
            userDesktop   = $userDesktopShortcut['exists']
        }
        $checks['legacyRegistration'] = [ordered]@{
            hkcuPresent = $hkcuDump['present']
            expected    = 'absent after a successful install (stale registration removed)'
        }
        $checks['processes'] = [ordered]@{
            scheduledTasks = @($scheduledTasks)
            runValues      = $runValues
        }
    }
    'uninstalled' {
        $checks['absence'] = [ordered]@{
            installDirAbsent        = -not $installDirFacts['exists']
            installDirEntries       = @($installDirFacts['children'])
            hklmUninstallAbsent     = -not $hklmDump['present']
            hkcuLegacyAbsent        = -not $hkcuDump['present']
            startMenuShortcutAbsent = -not $startMenuShortcut['exists']
            desktopShortcutAbsent   = -not ($publicDesktopShortcut['exists'] -or $userDesktopShortcut['exists'])
            scheduledTasksAbsent    = ($scheduledTasks.Count -eq 0)
            runValuesAbsent         = -not ($runValues['ArcPower']['present'] -or $runValues['ArcPowerRTSS']['present'] -or $runValues['Arc Power']['present'])
            tempCleanupCmdAbsent    = -not (Test-Path -LiteralPath $tempCleanupPath)
        }
        $checks['appData'] = [ordered]@{
            profilePath              = $profilePath
            profileExists            = $profileFacts['exists']
            profileFileCount         = $profileFacts['fileCount']
            profileBytes             = $profileFacts['bytes']
            profileChildren          = @($profileFacts['children'])
            keepListPresent          = $keepList
            disposableCacheExists    = $disposableCacheFacts['exists']
            disposableCacheBytes     = $disposableCacheFacts['bytes']
            webviewUserDataPath      = $webviewUserDataPath
            webviewUserDataExists    = $webviewUserDataFacts['exists']
            webviewUserDataFileCount = $webviewUserDataFacts['fileCount']
            webviewUserDataBytes     = $webviewUserDataFacts['bytes']
            webviewUserDataResidue   = $webviewUserDataFacts['bytes']
        }
    }
    'legacy' {
        $installLocation = ''
        $uninstallString = ''
        foreach ($entry in @($hkcuDump['values'])) {
            if ($entry['name'] -eq 'InstallLocation') { $installLocation = [string] $entry['value'] }
            if ($entry['name'] -eq 'UninstallString') { $uninstallString = [string] $entry['value'] }
        }
        $normalizedLocation = Get-NormalizedPath $installLocation
        $normalizedInstallDir = Get-NormalizedPath $InstallDir
        $legacyPerUserDir = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Programs\Arc Power'
        $normalizedLegacyPerUser = Get-NormalizedPath $legacyPerUserDir
        # Mirrors build/setup.nsi: the stale key is removed only when its
        # InstallLocation normalizes to this install folder or to the 1.4.0
        # per-user folder. The key itself is never consulted for deletion scope.
        $matchesInstallDir = ($normalizedLocation -ne '') -and ($normalizedLocation -eq $normalizedInstallDir)
        $matchesLegacyPerUser = ($normalizedLocation -ne '') -and ($normalizedLocation -eq $normalizedLegacyPerUser)
        $checks['legacyRegistration'] = [ordered]@{
            hkcuPresent               = $hkcuDump['present']
            installLocationRaw        = $installLocation
            installLocationNormalized = $normalizedLocation
            installDirNormalized      = $normalizedInstallDir
            legacyPerUserNormalized   = $normalizedLegacyPerUser
            matchesInstallDir         = $matchesInstallDir
            matchesLegacyPerUser      = $matchesLegacyPerUser
            willBeRemovedBySetup      = ($hkcuDump['present'] -and ($matchesInstallDir -or $matchesLegacyPerUser))
            uninstallStringRaw        = $uninstallString
            uninstallStringShape      = Get-UninstallStringShape $uninstallString
        }
        $checks['hklmRegistration'] = [ordered]@{
            hklmUninstallPresent = $hklmDump['present']
            valueCount           = @($hklmDump['values']).Count
        }
    }
}

# ---------------------------------------------------------------------------
# Evidence document.
# ---------------------------------------------------------------------------
$capturedAt = (Get-Date).ToString('o')
$stamp = (Get-Date).ToString('yyyyMMdd-HHmmss')
$document = [ordered]@{
    schemaVersion     = 1
    checklist         = 'docs/manual-verification/installer.md'
    phase             = $Phase
    capturedAt        = $capturedAt
    computerName      = $env:COMPUTERNAME
    userName          = $identity.Name
    manufacturer      = $(if ($null -ne $computerSystem) { $computerSystem.Manufacturer } else { $null })
    model             = $(if ($null -ne $computerSystem) { $computerSystem.Model } else { $null })
    hypervisorPresent = $hypervisorPresent
    hypervisorEvidence = [ordered]@{
        source                  = 'Get-CimInstance Win32_ComputerSystem .HypervisorPresent'
        hypervisorPresent       = $hypervisorPresent
        processorVirtualization = $processorVirtualization
        virtualMachineHints     = $vmHints
    }
    isElevated        = $isElevated
    windowsBuild      = $windowsBuild
    windows           = [ordered]@{
        productName    = $(if ($null -ne $currentVersion) { $currentVersion.ProductName } else { $null })
        displayVersion = $(if ($null -ne $currentVersion) { $currentVersion.DisplayVersion } else { $null })
        editionId      = $(if ($null -ne $currentVersion) { $currentVersion.EditionID } else { $null })
        buildNumber    = $buildNumber
        ubr            = $buildRevision
        caption        = $(if ($null -ne $operatingSystem) { $operatingSystem.Caption } else { $null })
        version        = $(if ($null -ne $operatingSystem) { $operatingSystem.Version } else { $null })
        osArchitecture = $(if ($null -ne $operatingSystem) { $operatingSystem.OSArchitecture } else { $null })
    }
    installerPath     = $installerFacts['path']
    installerSha256   = $installerFacts['sha256']
    installer         = $installerFacts
    installDir        = $InstallDir
    expectVersion     = $ExpectVersion
    hklmUninstallKey  = $hklmDump
    hkcuUninstallKey  = $hkcuDump
    runKey            = [ordered]@{ path = $runKeyDump['path']; present = $runKeyDump['present']; values = $runValues }
    installTree       = [ordered]@{
        directory   = $installDirFacts
        exe         = $installedExe
        uninstaller = $installedUninstaller
    }
    shortcuts         = [ordered]@{
        startMenu     = $startMenuShortcut
        publicDesktop = $publicDesktopShortcut
        userDesktop   = $userDesktopShortcut
    }
    scheduledTasks    = [ordered]@{ available = $scheduledTasksAvailable; count = $scheduledTasks.Count; tasks = @($scheduledTasks) }
    appData           = [ordered]@{
        root            = $appDataRoot
        profile         = $profileFacts
        keepListPresent = $keepList
        disposableCache = $disposableCacheFacts
        webviewUserData = $webviewUserDataFacts
    }
    tempLeftovers     = [ordered]@{
        cleanupCommand         = [ordered]@{ path = $tempCleanupPath; exists = (Test-Path -LiteralPath $tempCleanupPath) }
        legacyUninstallScripts = $legacyTempScripts
    }
    checks            = $checks
    warnings          = @($warnings)
    collectionErrors  = @($collectionErrors)
}

$jsonPath = Join-Path $OutDir ($Phase + '-' + $stamp + '.json')
$document['outputPath'] = $jsonPath
$json = $document | ConvertTo-Json -Depth 12

$outDirCreated = $true
try {
    [System.IO.Directory]::CreateDirectory($OutDir) | Out-Null
    [System.IO.File]::WriteAllText($jsonPath, $json + [Environment]::NewLine, [System.Text.UTF8Encoding]::new($false))
} catch {
    $outDirCreated = $false
    Write-Error ('Writing the evidence document failed: ' + $_.Exception.Message)
}

# ---------------------------------------------------------------------------
# Markdown summary on stdout.
# ---------------------------------------------------------------------------
$rows = @()
$rows += , @('phase', $Phase)
$rows += , @('capturedAt', $capturedAt)
$rows += , @('computerName', $env:COMPUTERNAME)
$rows += , @('manufacturer', $(if ($null -ne $computerSystem) { $computerSystem.Manufacturer } else { '' }))
$rows += , @('model', $(if ($null -ne $computerSystem) { $computerSystem.Model } else { '' }))
$rows += , @('hypervisorPresent', $hypervisorPresent)
$rows += , @('virtualMachineHints', ($vmHints -join ', '))
$rows += , @('isElevated', $isElevated)
$rows += , @('windowsBuild', $windowsBuild)
$rows += , @('installDir', $InstallDir)
$rows += , @('installerPath', $installerFacts['path'])
$rows += , @('installerSha256', $installerFacts['sha256'])
$rows += , @('installerFileVersion', $installerFacts['fileVersion'])

switch ($Phase) {
    'pre' {
        foreach ($key in $checks['expectedCleanState'].Keys) {
            $rows += , @(('expectedCleanState.' + $key), $checks['expectedCleanState'][$key])
        }
    }
    'installed' {
        $rows += , @('hklm.valueCount', $checks['registration']['valueCount'])
        $rows += , @('hklm.registeredVersion', $checks['registration']['registeredVersion'])
        $rows += , @('hklm.expectVersionMatched', $checks['registration']['expectVersionMatched'])
        $rows += , @('hklm.NoModify', $checks['registration']['noModify'])
        $rows += , @('hklm.NoRepair', $checks['registration']['noRepair'])
        $rows += , @('tree.installDirExists', $checks['installedTree']['installDirExists'])
        $rows += , @('tree.exePresent', $checks['installedTree']['exePresent'])
        $rows += , @('tree.exeSha256', $checks['installedTree']['exeSha256'])
        $rows += , @('tree.exeProductName', $checks['installedTree']['exeProductName'])
        $rows += , @('tree.exeCompanyName', $checks['installedTree']['exeCompanyName'])
        $rows += , @('tree.exeLegalCopyright', $checks['installedTree']['exeLegalCopyright'])
        $rows += , @('tree.uninstallerPresent', $checks['installedTree']['uninstallerPresent'])
        $rows += , @('shortcut.startMenu', $checks['shortcuts']['startMenu'])
        $rows += , @('shortcut.publicDesktop', $checks['shortcuts']['publicDesktop'])
        $rows += , @('hkcuLegacyPresent', $checks['legacyRegistration']['hkcuPresent'])
        $rows += , @('scheduledTaskCount', $scheduledTasks.Count)
        $rows += , @('webviewUserDataBytes', $webviewUserDataFacts['bytes'])
        $rows += , @('profileFileCount', $profileFacts['fileCount'])
    }
    'uninstalled' {
        foreach ($key in $checks['absence'].Keys) {
            $value = $checks['absence'][$key]
            if ($value -is [array]) { $value = ($value -join ', ') }
            $rows += , @(('absence.' + $key), $value)
        }
        $rows += , @('appData.profileExists', $checks['appData']['profileExists'])
        $rows += , @('appData.profileFileCount', $checks['appData']['profileFileCount'])
        $rows += , @('appData.profileBytes', $checks['appData']['profileBytes'])
        $rows += , @('appData.profileChildren', (@($checks['appData']['profileChildren']) -join ', '))
        foreach ($keptName in $keepList.Keys) {
            $rows += , @(('appData.keepList.' + $keptName), $keepList[$keptName])
        }
        $rows += , @('appData.disposableCacheExists', $checks['appData']['disposableCacheExists'])
        $rows += , @('appData.webviewUserDataFileCount', $checks['appData']['webviewUserDataFileCount'])
        $rows += , @('appData.webviewUserDataResidueBytes', $checks['appData']['webviewUserDataResidue'])
    }
    'legacy' {
        foreach ($key in $checks['legacyRegistration'].Keys) {
            $rows += , @(('legacy.' + $key), $checks['legacyRegistration'][$key])
        }
        foreach ($key in $checks['hklmRegistration'].Keys) {
            $rows += , @(('hklm.' + $key), $checks['hklmRegistration'][$key])
        }
    }
}

foreach ($warning in $warnings) { $rows += , @('warning', $warning) }
foreach ($errorMessage in $collectionErrors) { $rows += , @('collectionError', $errorMessage) }

Write-Output '| Field | Value |'
Write-Output '| --- | --- |'
foreach ($row in $rows) {
    Write-Output ('| ' + (Format-MarkdownCell $row[0]) + ' | ' + (Format-MarkdownCell $row[1]) + ' |')
}
Write-Output ''
if ($outDirCreated) {
    Write-Output ('Evidence JSON: ' + $jsonPath)
} else {
    Write-Output 'Evidence JSON: not written'
}

if (-not $outDirCreated) { exit 1 }
exit 0