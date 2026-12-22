# Myrmeon - local install / uninstall / rollback helper.
#
# Installs a packaged release zip (or an extracted package directory) into a local
# prefix under %LOCALAPPDATA%\Myrmeon\installation by default. It NEVER changes system
# state: no PATH edits, no registry, no services, no scheduled tasks, no global
# install. Everything lives under the chosen -Prefix and is recorded in:
#
#   <prefix>\current.json            pointer to the active version/tag
#   <prefix>\history.json            append-only install history (version, tag, hashes)
#   <prefix>\rollback-log.json       rollback events
#   <prefix>\versions\<version>[-<tag>]\   installed tree + install-manifest.json
#
# Install steps: verify the package (SHA256SUMS / every shipped file), verify the
# RELEASE-MANIFEST identity, extract into a staging directory, run the package's own
# clean-environment smoke, then publish the version directory and update the pointer.
# Uninstall verifies installed hashes before removal; rollback re-verifies the
# previous version's manifest hashes before repointing.
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools/install_release.ps1 -PackagePath <zip> [-Prefix <dir>] [-Tag baseline]
#   ... -Status
#   ... -Uninstall [-Tag baseline]
#   ... -Rollback
[CmdletBinding()]
param(
    [string]$Root = '',
    [string]$PackagePath = '',
    [string]$Prefix = '',
    [string]$Tag = 'default',
    [switch]$Uninstall,
    [switch]$Rollback,
    [switch]$Status,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$scriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Root) { $Root = Split-Path -Parent $scriptDir }
$Root = (Resolve-Path $Root).Path
if (-not $Prefix) { $Prefix = Join-Path $env:LOCALAPPDATA 'Myrmeon\installation' }
$Prefix = [System.IO.Path]::GetFullPath($Prefix)
$versionsRoot = Join-Path $Prefix 'versions'
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-JsonFile {
    param([string]$Path, [object]$Value, [int]$Depth = 30)
    $json = $Value | ConvertTo-Json -Depth $Depth
    [System.IO.File]::WriteAllText($Path, $json + "`n", $utf8NoBom)
}
function Write-TextFile {
    param([string]$Path, [string]$Value)
    [System.IO.File]::WriteAllText($Path, $Value, $utf8NoBom)
}
function Read-JsonFile {
    param([string]$Path)
    return (Get-Content -Path $Path -Raw | ConvertFrom-Json)
}
function Get-Sha256Hex {
    param([string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [System.IO.File]::OpenRead($Path)
        try { return [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '').ToLowerInvariant() }
        finally { $stream.Dispose() }
    } finally { $sha.Dispose() }
}
function Invoke-NativeCapture {
    param([string]$FilePath, [string[]]$Arguments, [string]$WorkingDirectory, [string]$StdOutPath, [string]$StdErrPath)
    $quoted = @()
    foreach ($argument in $Arguments) {
        if ($argument -match '[\s"]') { $quoted += ('"{0}"' -f $argument.Replace('"', '\"')) }
        else { $quoted += $argument }
    }
    if ($quoted.Count -gt 0) {
        $process = Start-Process -FilePath $FilePath -ArgumentList ($quoted -join ' ') -WorkingDirectory $WorkingDirectory `
            -PassThru -NoNewWindow -RedirectStandardOutput $StdOutPath -RedirectStandardError $StdErrPath
    } else {
        $process = Start-Process -FilePath $FilePath -WorkingDirectory $WorkingDirectory `
            -PassThru -NoNewWindow -RedirectStandardOutput $StdOutPath -RedirectStandardError $StdErrPath
    }
    # Cache the handle before waiting; Windows PowerShell 5.1 otherwise loses ExitCode.
    $null = $process.Handle
    $process.WaitForExit()
    return $process.ExitCode
}

function Get-PackageSource {
    param([string]$Path)
    if (-not $Path) {
        $distDir = Join-Path $Root 'evidence\release\dist'
        $candidates = Get-ChildItem -Path $distDir -Filter '*.zip' -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending
        if (-not $candidates -or $candidates.Count -eq 0) {
            throw "no -PackagePath given and no release zip found under $distDir"
        }
        $Path = $candidates[0].FullName
        Write-Host "using latest release zip: $Path"
    }
    $Path = (Resolve-Path $Path).Path
    if (-not (Test-Path $Path)) { throw "package not found: $Path" }
    $item = Get-Item $Path
    if ($item.PSIsContainer) {
        return [pscustomobject]@{ kind = 'directory'; path = $item.FullName; sha256 = $null }
    }
    if ($item.Extension -ne '.zip') { throw "package must be a .zip or an extracted directory: $Path" }
    return [pscustomobject]@{ kind = 'zip'; path = $item.FullName; sha256 = (Get-Sha256Hex -Path $item.FullName) }
}

function Get-PackageIdentity {
    param([string]$DirectoryToCheck)
    $manifestPath = Join-Path $DirectoryToCheck 'RELEASE-MANIFEST.json'
    if (-not (Test-Path $manifestPath)) { throw "RELEASE-MANIFEST.json missing in $DirectoryToCheck" }
    $manifest = Read-JsonFile -Path $manifestPath
    if (-not $manifest.package_name -or -not $manifest.version) {
        throw "RELEASE-MANIFEST.json invalid (missing package_name/version)"
    }
    return $manifest
}

function Test-PackageFileSums {
    param([string]$DirectoryToCheck)
    $sumsPath = Join-Path $DirectoryToCheck 'SHA256SUMS'
    if (-not (Test-Path $sumsPath)) { throw "SHA256SUMS missing in $DirectoryToCheck" }
    $lines = Get-Content $sumsPath | Where-Object { $_.Trim() -ne '' }
    $mismatches = New-Object System.Collections.Generic.List[string]
    $count = 0
    foreach ($line in $lines) {
        if ($line -notmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') { continue }
        $expected = $Matches[1].ToLowerInvariant()
        $relative = $Matches[2].Trim()
        $full = Join-Path $DirectoryToCheck ($relative.Replace('/', '\'))
        if (-not (Test-Path $full)) { $mismatches.Add("missing: $relative"); continue }
        if ((Get-Sha256Hex -Path $full) -ne $expected) { $mismatches.Add("hash: $relative"); continue }
        $count++
    }
    return [pscustomobject]@{ checked = $count; mismatches = $mismatches.ToArray() }
}

function Read-History {
    $historyPath = Join-Path $Prefix 'history.json'
    if (Test-Path $historyPath) { return (Read-JsonFile -Path $historyPath) }
    return [pscustomobject]@{ schema = 'myrmeon-install-history/1'; prefix = $Prefix; entries = @() }
}

function Write-History {
    param([object]$History)
    Write-JsonFile -Path (Join-Path $Prefix 'history.json') -Value $History
}

function Get-Entries {
    param([object]$History)
    if ($History -and $History.entries) { return [object[]]$History.entries }
    return @()
}

function Publish-InstallFile {
    param([string]$Path, [string]$Value)
    if ([IO.File]::Exists($Path) -and [IO.File]::ReadAllText($Path) -ceq $Value) { return }
    $pending = $Path + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    try {
        Write-TextFile -Path $pending -Value $Value
        if ([IO.File]::Exists($Path)) { [IO.File]::Replace($pending, $Path, [NullString]::Value) }
        else { [IO.File]::Move($pending, $Path) }
    } finally {
        if ([IO.File]::Exists($pending)) { [IO.File]::Delete($pending) }
    }
}

function Install-McpLauncher {
    $launcher = @'
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Python,
    [Parameter(Mandatory)][string]$ConfigRoot,
    [Parameter(Mandatory)][string]$DataRoot,
    [string]$StorageConfig,
    [string]$Principal = 'local-research'
)
$ErrorActionPreference = 'Stop'
$pointer = Join-Path $PSScriptRoot 'current.json'
if (-not (Test-Path -LiteralPath $pointer -PathType Leaf)) {
    throw 'Myrmeon has no active installation at this prefix.'
}
$current = Get-Content -LiteralPath $pointer -Raw -Encoding UTF8 | ConvertFrom-Json
if ($current.schema -cne 'myrmeon-install-current/1' -or $current.dir -cnotmatch '^versions/[A-Za-z0-9][A-Za-z0-9._-]*$') {
    throw 'Invalid Myrmeon installation pointer. Check install_release.ps1 -Status.'
}
$program = Join-Path $PSScriptRoot $current.dir
$setup = Join-Path $program 'scripts/Use-Myrmeon.ps1'
$server = Join-Path $program 'src/myrmeon/runtime/mcp_server.py'
foreach ($file in @($Python, $setup, $server)) {
    if (-not [IO.Path]::IsPathRooted($file) -or -not (Test-Path -LiteralPath $file -PathType Leaf)) {
        throw "Myrmeon MCP startup file is missing: $file"
    }
}
$workspace = @{ ConfigRoot = $ConfigRoot; DataRoot = $DataRoot; Principal = $Principal; Python = $Python }
if ($StorageConfig) { $workspace.StorageConfig = $StorageConfig }
. $setup @workspace | Out-Null
$env:PYTHONUTF8 = '1'
Set-Location -LiteralPath $program
& $Python -u $server
exit $LASTEXITCODE
'@
    Publish-InstallFile -Path (Join-Path $Prefix 'start-mcp.ps1') -Value ($launcher + "`n")
}

function Set-CurrentPointer {
    param([object]$Entry)
    $current = [ordered]@{
        schema           = 'myrmeon-install-current/1'
        version          = $Entry.version
        tag              = $Entry.tag
        dir              = $Entry.dir
        install_manifest = $Entry.install_manifest
        updated_at_utc   = (Get-Date).ToUniversalTime().ToString('o')
    }
    Publish-InstallFile -Path (Join-Path $Prefix 'current.json') -Value (($current | ConvertTo-Json) + "`n")
    return $current
}

function Verify-InstalledEntry {
    param([object]$Entry)
    $entryDir = Join-Path $Prefix ($Entry.dir.Replace('/', '\'))
    $manifestPath = Join-Path $entryDir 'install-manifest.json'
    if (-not (Test-Path $manifestPath)) {
        return [pscustomobject]@{ ok = $false; error = "install-manifest.json missing for $($Entry.version)/$($Entry.tag)"; path = $entryDir }
    }
    $manifest = Read-JsonFile -Path $manifestPath
    $bad = New-Object System.Collections.Generic.List[string]
    foreach ($file in $manifest.files) {
        $full = Join-Path $entryDir ($file.path.Replace('/', '\'))
        if (-not (Test-Path $full)) { $bad.Add("missing: $($file.path)"); continue }
        if ((Get-Sha256Hex -Path $full) -ne $file.sha256) { $bad.Add("hash: $($file.path)") }
    }
    return [pscustomobject]@{
        ok      = ($bad.Count -eq 0)
        error   = $(if ($bad.Count -eq 0) { '' } else { ($bad.ToArray() -join '; ') })
        path    = $entryDir
        version = $manifest.version
        tag     = $manifest.tag
        files   = $manifest.files.Count
    }
}

# ======================================================================================
# Mode: Status
# ======================================================================================
if ($Status) {
    $result = [ordered]@{ schema = 'myrmeon-install-status/1'; prefix = $Prefix; current = $null; history = @(); integrity = @() }
    $history = Read-History
    $entries = Get-Entries -History $history; if ($null -eq $entries) { $entries = @() }
    $result.history = $entries
    $currentPath = Join-Path $Prefix 'current.json'
    if (Test-Path $currentPath) { $result.current = Read-JsonFile -Path $currentPath }
    foreach ($entry in $entries) {
        $verify = Verify-InstalledEntry -Entry $entry
        $result.integrity += [ordered]@{ version = $entry.version; tag = $entry.tag; ok = $verify.ok; error = $verify.error; files = $verify.files }
    }
    Write-Output ($result | ConvertTo-Json -Depth 12)
    exit 0
}

# ======================================================================================
# Mode: Rollback
# ======================================================================================
if ($Rollback) {
    if (-not (Test-Path $Prefix)) { throw "install prefix does not exist: $Prefix" }
    $history = Read-History
    $entries = Get-Entries -History $history; if ($null -eq $entries) { $entries = @() }
    if ($entries.Count -lt 1) { throw "no installed versions to roll back from in $Prefix" }
    $currentPath = Join-Path $Prefix 'current.json'
    if (-not (Test-Path $currentPath)) { throw "current.json missing in $Prefix; cannot determine the active version" }
    $current = Read-JsonFile -Path $currentPath
    $currentIndex = -1
    for ($index = 0; $index -lt $entries.Count; $index++) {
        if ($entries[$index].version -eq $current.version -and $entries[$index].tag -eq $current.tag) {
            $currentIndex = $index
            break
        }
    }
    if ($currentIndex -lt 0) { throw "current pointer does not match any history entry (current $($current.version)/$($current.tag))" }
    if ($currentIndex -eq 0) { throw "no previous version to roll back to (current is the first install: $($current.version)/$($current.tag))" }
    $target = $entries[$currentIndex - 1]
    $verify = Verify-InstalledEntry -Entry $target
    if (-not $verify.ok -and -not $Force) {
        throw "rollback target failed integrity verification: $($verify.error) (use -Force to override)"
    }
    $newCurrent = Set-CurrentPointer -Entry $target
    $rollbackLogPath = Join-Path $Prefix 'rollback-log.json'
    $log = [pscustomobject]@{ schema = 'myrmeon-install-rollback-log/1'; events = @() }
    if (Test-Path $rollbackLogPath) { $log = Read-JsonFile -Path $rollbackLogPath }
    $events = New-Object System.Collections.Generic.List[object]
    if ($log.events) { foreach ($existing in $log.events) { $events.Add($existing) } }
    $events.Add([pscustomobject][ordered]@{
        at_utc     = (Get-Date).ToUniversalTime().ToString('o')
        from       = [ordered]@{ version = $current.version; tag = $current.tag }
        to         = [ordered]@{ version = $target.version; tag = $target.tag }
        forced     = [bool]$Force
        integrity_ok = $verify.ok
    })
    $log = [pscustomobject]@{ schema = 'myrmeon-install-rollback-log/1'; prefix = $Prefix; events = $events.ToArray() }
    Write-JsonFile -Path $rollbackLogPath -Value $log
    $result = [ordered]@{
        schema         = 'myrmeon-install-action/1'
        action         = 'rollback'
        ok             = $true
        prefix         = $Prefix
        from           = [ordered]@{ version = $current.version; tag = $current.tag }
        to             = [ordered]@{ version = $target.version; tag = $target.tag }
        integrity_ok   = $verify.ok
        current        = $newCurrent
        rollback_log   = 'rollback-log.json'
    }
    Write-Output ($result | ConvertTo-Json -Depth 12)
    exit 0
}

# ======================================================================================
# Mode: Uninstall
# ======================================================================================
if ($Uninstall) {
    if (-not (Test-Path $Prefix)) {
        Write-Output ([ordered]@{ schema = 'myrmeon-install-action/1'; action = 'uninstall'; ok = $true; prefix = $Prefix; removed = @(); note = 'prefix does not exist; nothing to do' } | ConvertTo-Json -Depth 10)
        exit 0
    }
    $history = Read-History
    $entries = Get-Entries -History $history; if ($null -eq $entries) { $entries = @() }
    $keep = New-Object System.Collections.Generic.List[object]
    $remove = New-Object System.Collections.Generic.List[object]
    foreach ($entry in $entries) {
        if ($Tag -eq 'default' -or $entry.tag -eq $Tag) { $remove.Add($entry) } else { $keep.Add($entry) }
    }
    if ($remove.Count -eq 0) { throw "no installed versions matched uninstall request (tag '$Tag') in $Prefix" }
    $verified = New-Object System.Collections.Generic.List[object]
    foreach ($entry in $remove) {
        $verify = Verify-InstalledEntry -Entry $entry
        if (-not $verify.ok -and -not $Force) {
            throw "refusing to uninstall $($entry.version)/$($entry.tag): installed files are modified or missing: $($verify.error) (use -Force)"
        }
        $verified.Add([pscustomobject]@{ entry = $entry; verify = $verify })
    }
    $removed = New-Object System.Collections.Generic.List[object]
    foreach ($item in $verified) {
        $entryPath = Join-Path $Prefix ($item.entry.dir.Replace('/', '\'))
        $resolved = [System.IO.Path]::GetFullPath($entryPath)
        if (-not $resolved.StartsWith(([System.IO.Path]::GetFullPath($versionsRoot)) + '\')) {
            throw "refusing to remove path outside the versions root: $resolved"
        }
        if (Test-Path $resolved) { Remove-Item $resolved -Recurse -Force }
        $removed.Add([ordered]@{
            version = $item.entry.version
            tag     = $item.entry.tag
            dir     = $item.entry.dir
            integrity_ok = $item.verify.ok
        })
    }
    $newHistory = [pscustomobject]@{ schema = 'myrmeon-install-history/1'; prefix = $Prefix; entries = $keep.ToArray() }
    Write-History -History $newHistory
    $currentPath = Join-Path $Prefix 'current.json'
    $clearedCurrent = $false
    if (Test-Path $currentPath) {
        $current = Read-JsonFile -Path $currentPath
        $stillPresent = $false
        foreach ($entry in $keep) {
            if ($entry.version -eq $current.version -and $entry.tag -eq $current.tag) { $stillPresent = $true; break }
        }
        if (-not $stillPresent) { Remove-Item $currentPath -Force; $clearedCurrent = $true }
    }
    $result = [ordered]@{
        schema         = 'myrmeon-install-action/1'
        action         = 'uninstall'
        ok             = $true
        prefix         = $Prefix
        removed        = $removed.ToArray()
        kept           = $keep.ToArray()
        current_cleared = $clearedCurrent
        forced         = [bool]$Force
    }
    Write-Output ($result | ConvertTo-Json -Depth 12)
    exit 0
}

# ======================================================================================
# Mode: Install
# ======================================================================================
$source = Get-PackageSource -Path $PackagePath
New-Item -ItemType Directory -Force $Prefix, $versionsRoot | Out-Null
$stagingRoot = Join-Path $Prefix 'staging'
if (Test-Path $stagingRoot) { Remove-Item $stagingRoot -Recurse -Force -ErrorAction SilentlyContinue }
New-Item -ItemType Directory -Force $stagingRoot | Out-Null
$stagingDir = Join-Path $stagingRoot ([guid]::NewGuid().ToString('N'))
$installed = $null
try {
    if ($source.kind -eq 'zip') {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [System.IO.Compression.ZipFile]::ExtractToDirectory($source.path, $stagingDir)
    } else {
        New-Item -ItemType Directory -Force $stagingDir | Out-Null
        Copy-Item -Path (Join-Path $source.path '*') -Destination $stagingDir -Recurse -Force
    }
    $identity = Get-PackageIdentity -DirectoryToCheck $stagingDir
    $sums = Test-PackageFileSums -DirectoryToCheck $stagingDir
    if ($sums.mismatches.Count -gt 0) {
        throw "package integrity verification failed: $($sums.mismatches -join '; ')"
    }
    $entryName = if ($Tag -eq 'default') { $identity.version } else { "$($identity.version)-$Tag" }
    $versionDir = Join-Path $versionsRoot $entryName
    if (Test-Path $versionDir) {
        if (-not $Force) { throw "version/tag already installed: $versionDir (use -Force to replace, or choose another -Tag)" }
        Remove-Item $versionDir -Recurse -Force
    }
    New-Item -ItemType Directory -Force $versionsRoot | Out-Null
    Move-Item -Path $stagingDir -Destination $versionDir -Force

    # Run the package's own clean-environment smoke against the installed copy.
    $smokeScript = Join-Path $versionDir 'scripts\smoke.ps1'
    $smokeResultPath = Join-Path $stagingRoot ('smoke-' + [guid]::NewGuid().ToString('N') + '.json')
    $smokeOut = Join-Path $stagingRoot ('smoke-' + [guid]::NewGuid().ToString('N') + '.out')
    $smokeErr = $smokeOut + '.err'
    $powershellExe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $smokeExit = Invoke-NativeCapture -FilePath $powershellExe `
        -Arguments @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $smokeScript, '-OutFile', $smokeResultPath) `
        -WorkingDirectory $versionDir -StdOutPath $smokeOut -StdErrPath $smokeErr
    $smokeVerdict = 'UNKNOWN'
    if (Test-Path $smokeResultPath) {
        $smokeJson = Read-JsonFile -Path $smokeResultPath
        $smokeVerdict = $smokeJson.summary.verdict
    }
    if ($smokeExit -ne 0) {
        Remove-Item $versionDir -Recurse -Force -ErrorAction SilentlyContinue
        throw "installed copy failed its clean-environment smoke (exit $smokeExit, verdict $smokeVerdict); installation rolled back"
    }

    # Build the install manifest for the installed copy.
    $files = New-Object System.Collections.Generic.List[object]
    $versionFiles = Get-ChildItem -Path $versionDir -Recurse -File | Sort-Object FullName
    foreach ($file in $versionFiles) {
        $relative = $file.FullName.Substring($versionDir.Length + 1).Replace('\', '/')
        if ($relative -eq 'install-manifest.json') { continue }
        $files.Add([pscustomobject][ordered]@{
            path   = $relative
            bytes  = [int64]$file.Length
            sha256 = (Get-Sha256Hex -Path $file.FullName)
        })
    }
    $installManifest = [pscustomobject][ordered]@{
        schema             = 'myrmeon-install-manifest/1'
        version            = $identity.version
        tag                = $Tag
        installed_at_utc   = (Get-Date).ToUniversalTime().ToString('o')
        prefix             = $Prefix
        dir                = ("versions/" + $entryName)
        source             = [ordered]@{
            kind   = $source.kind
            path   = $source.path
            sha256 = $source.sha256
        }
        package_manifest   = [ordered]@{
            package_name = $identity.package_name
            toolchain    = $identity.toolchain
            source       = $identity.source
        }
        smoke              = [ordered]@{
            verdict    = $smokeVerdict
            exit_code  = $smokeExit
            checks_total = $(if (Test-Path $smokeResultPath) { (Read-JsonFile -Path $smokeResultPath).summary.checks_total } else { $null })
        }
        file_count         = $files.Count
        files              = $files.ToArray()
    }
    Write-JsonFile -Path (Join-Path $versionDir 'install-manifest.json') -Value $installManifest

    $history = Read-History
    $entries = New-Object System.Collections.Generic.List[object]
    foreach ($existing in (Get-Entries -History $history)) { $entries.Add($existing) }
    $entry = [pscustomobject][ordered]@{
        version          = $identity.version
        tag              = $Tag
        dir              = ("versions/" + $entryName)
        install_manifest = ("versions/" + $entryName + "/install-manifest.json")
        installed_at_utc = $installManifest.installed_at_utc
        package_sha256   = $source.sha256
        package_kind     = $source.kind
        file_count       = $files.Count
    }
    $entries.Add($entry)
    $newHistory = [pscustomobject]@{ schema = 'myrmeon-install-history/1'; prefix = $Prefix; entries = $entries.ToArray() }
    Write-History -History $newHistory
    Install-McpLauncher
    $current = Set-CurrentPointer -Entry $entry

    $result = [ordered]@{
        schema           = 'myrmeon-install-action/1'
        action           = 'install'
        ok               = $true
        prefix           = $Prefix
        version          = $identity.version
        tag              = $Tag
        install_dir      = $versionDir
        mcp_launcher     = Join-Path $Prefix 'start-mcp.ps1'
        node             = $entry.dir
        files            = $files.Count
        integrity_checked = $sums.checked
        source           = [ordered]@{ kind = $source.kind; path = $source.path; sha256 = $source.sha256 }
        smoke            = [ordered]@{ verdict = $smokeVerdict; exit_code = $smokeExit }
        current          = $current
        history_entries  = $entries.Count
    }
    Write-Output ($result | ConvertTo-Json -Depth 12)
    exit 0
}
finally {
    if (Test-Path $stagingRoot) { Remove-Item $stagingRoot -Recurse -Force -ErrorAction SilentlyContinue }
}



