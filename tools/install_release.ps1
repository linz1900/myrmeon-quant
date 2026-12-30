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
#   ... -Uninstall [-Tag baseline] [-TargetVersion 2.5.0]
# Omit -TargetVersion only when exactly one slot has that tag (default is literal).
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
    [switch]$Force,
    [ValidateNotNullOrEmpty()][string]$TargetVersion
)

$ErrorActionPreference = 'Stop'
if ($TargetVersion -and -not $Uninstall) { throw '-TargetVersion requires -Uninstall.' }
if ($Uninstall -and ($Rollback -or $Status)) { throw 'Choose one installation action.' }
$scriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Root) { $Root = Split-Path -Parent $scriptDir }
$Root = (Resolve-Path -LiteralPath $Root).Path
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
    return (Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json)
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
    $Path = (Resolve-Path -LiteralPath $Path).Path
    if (-not (Test-Path -LiteralPath $Path)) { throw "package not found: $Path" }
    $item = Get-Item -LiteralPath $Path
    if ($item.PSIsContainer) {
        return [pscustomobject]@{ kind = 'directory'; path = $item.FullName; sha256 = $null }
    }
    if ($item.Extension -ne '.zip') { throw "package must be a .zip or an extracted directory: $Path" }
    return [pscustomobject]@{ kind = 'zip'; path = $item.FullName; sha256 = (Get-Sha256Hex -Path $item.FullName) }
}

function Get-PackageIdentity {
    param([string]$DirectoryToCheck)
    $manifestPath = Join-Path $DirectoryToCheck 'RELEASE-MANIFEST.json'
    if (-not (Test-Path -LiteralPath $manifestPath)) { throw "RELEASE-MANIFEST.json missing in $DirectoryToCheck" }
    $manifest = Read-JsonFile -Path $manifestPath
    if (-not $manifest.package_name -or -not $manifest.version) {
        throw "RELEASE-MANIFEST.json invalid (missing package_name/version)"
    }
    return $manifest
}

function Test-PackageFileSums {
    param([string]$DirectoryToCheck)
    $files = @(Get-PlainFiles $DirectoryToCheck)
    $sumsPath = Join-Path $DirectoryToCheck 'SHA256SUMS'
    Assert-PlainItem ([IO.FileInfo]$sumsPath)
    $lines = [IO.File]::ReadAllLines($sumsPath)
    $index = @{}
    foreach ($line in $lines) {
        if (!$line.Trim()) { continue }
        if ($line -cnotmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') { throw 'Invalid package checksum row.' }
        $relative = $Matches[2]
        Assert-RelativeFile $relative
        if ($index.ContainsKey($relative) -or $relative -in 'install-manifest.json','SHA256SUMS') {
            throw 'Duplicate or reserved package checksum path.'
        }
        $index[$relative] = $Matches[1]
    }
    foreach ($required in 'RELEASE-MANIFEST.json','scripts/smoke.ps1') {
        if (!$index.ContainsKey($required)) { throw "Missing required package checksum: $required" }
    }
    $mismatches = New-Object System.Collections.Generic.List[string]
    $count = 0
    foreach ($file in $files) {
        $relative = $file.FullName.Substring($DirectoryToCheck.Length + 1).Replace('\', '/')
        if ($relative -in 'SHA256SUMS','PACKAGE-MANIFEST.json' -and !$index.ContainsKey($relative)) { continue }
        if (!$index.ContainsKey($relative)) { throw "Unlisted package file: $relative" }
        if ((Get-Sha256Hex -Path $file.FullName) -ne $index[$relative]) { $mismatches.Add("hash: $relative") }
        $index.Remove($relative)
        $count++
    }
    foreach ($missing in $index.Keys) { $mismatches.Add("missing: $missing") }
    return [pscustomobject]@{ checked = $count; mismatches = $mismatches.ToArray(); digest = Get-Sha256Hex $sumsPath }
}

function Read-History {
    $historyPath = Join-Path $Prefix 'history.json'
    if (Test-Path -LiteralPath $historyPath) { return (Read-JsonFile -Path $historyPath) }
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
        $stream = [IO.File]::Open($pending, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try {
            $bytes = $utf8NoBom.GetBytes($Value)
            $stream.Write($bytes, 0, $bytes.Length)
            $stream.Flush($true)
        } finally { $stream.Dispose() }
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
$pending = Join-Path $PSScriptRoot 'selection.pending.json'
if (Test-Path -LiteralPath $pending) { throw 'Installation selection pending. Run install_release.ps1 -Status first.' }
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
$selected = Get-Content -LiteralPath $pointer -Raw -Encoding UTF8 | ConvertFrom-Json
if ((Test-Path -LiteralPath $pending) -or $selected.dir -cne $current.dir) { throw 'Myrmeon selection changed. Restart MCP.' }
& $Python -u $server
exit $LASTEXITCODE
'@
    Publish-InstallFile -Path (Join-Path $Prefix 'start-mcp.ps1') -Value ($launcher + "`n")
}

function New-CurrentPointer {
    param([object]$Entry)
    $current = [ordered]@{
        schema           = 'myrmeon-install-current/1'
        version          = $Entry.version
        tag              = $Entry.tag
        dir              = $Entry.dir
        install_manifest = $Entry.install_manifest
        updated_at_utc   = (Get-Date).ToUniversalTime().ToString('o')
    }
    if ($Entry.slot_id) { $current.slot_id = $Entry.slot_id }
    return $current
}

# Store just the identity of the active copy. History can contain newer
# installations than the copy being replaced after an earlier rollback.
function Get-SlotReference {
    param([object]$Entry)
    return [pscustomobject]@{
        version = $Entry.version; tag = $Entry.tag; dir = $Entry.dir
        install_manifest = $Entry.install_manifest; slot_id = $Entry.slot_id
        installed_at_utc = $Entry.installed_at_utc
        package_kind = $Entry.package_kind; package_sha256 = $Entry.package_sha256; file_count = $Entry.file_count
        install_manifest_sha256 = $Entry.install_manifest_sha256
    }
}

function Get-RollbackTarget {
    param([object[]]$Entries, [int]$CurrentIndex)
    $row = $Entries[$CurrentIndex]
    if (!$row.PSObject.Properties['previous_slot']) {
        if ($row.PSObject.Properties['install_manifest_sha256']) { throw 'Missing previous selection record.' }
        # Older installers recorded only chronological order.
        if ($CurrentIndex -eq 0) { throw 'No previous installation to roll back to.' }
        return $Entries[$CurrentIndex - 1]
    }
    $prior = $row.previous_slot
    if ($null -eq $prior) { throw 'No program was selected before this installation.' }
    Assert-SlotIdentity $prior
    # Assert-SelectionPair already established unique physical directories.
    for ($index = 0; $index -lt $CurrentIndex; $index++) {
        $candidate = $Entries[$index]
        if (!$candidate.dir.Equals($prior.dir)) { continue }
        if ($candidate.version.Equals($prior.version) -and $candidate.tag.Equals($prior.tag) -and
            $candidate.install_manifest.Equals($prior.install_manifest) -and
            $candidate.slot_id -ceq $prior.slot_id -and $candidate.installed_at_utc -ceq $prior.installed_at_utc -and
            $candidate.package_kind -ceq $prior.package_kind -and $candidate.package_sha256 -ceq $prior.package_sha256 -and
            $candidate.file_count -eq $prior.file_count -and
            $candidate.install_manifest_sha256 -ceq $prior.install_manifest_sha256) { return $candidate }
        break
    }
    throw 'The previously selected installation is missing or has changed. Selection unchanged.'
}

# Enumerate the physical names first. Extra files and modified payloads
# belong to the user. Even a forced uninstall leaves both in place.
function Compare-SlotFiles {
    param([object[]]$Files, [hashtable]$Inventory)
    $expected = @{}
    foreach ($row in $Files) {
        Assert-RelativeFile $row.path
        if ($row.path -eq 'install-manifest.json' -or $expected.ContainsKey($row.path) -or
            $row.sha256 -isnot [string] -or $row.sha256 -notmatch '\A[0-9a-f]{64}\z') {
            throw 'Invalid or duplicate file in installation manifest.'
        }
        $expected[$row.path] = $row.sha256
    }
    $bad = New-Object System.Collections.Generic.List[string]
    $owned = @{}
    foreach ($name in $Inventory.psbase.Keys) {
        if (!$expected.ContainsKey($name)) { continue }
        $full = $Inventory[$name]
        if ((Get-Sha256Hex -Path $full) -ne $expected[$name]) { $bad.Add("hash: $name") }
        else { $owned[$full] = $expected[$name] }
        $expected.Remove($name)
    }
    foreach ($name in $expected.psbase.Keys) { $bad.Add("missing: $name") }
    return [pscustomobject]@{ owned = $owned; errors = $bad.ToArray(); preserved = $Inventory.psbase.Count - $owned.psbase.Count }
}

function Verify-InstalledEntry {
    param([object]$Entry)
    Assert-SlotIdentity $Entry
    $entryDir = Join-Path $Prefix ($Entry.dir.Replace('/', '\'))
    $inventory = @{}
    foreach ($file in Get-PlainFiles $entryDir) {
        $name = $file.FullName.Substring($entryDir.Length + 1).Replace('\', '/')
        if ($name -eq 'install-manifest.json') { continue }
        if ($inventory.ContainsKey($name)) { throw 'Ambiguous filenames in installation directory.' }
        $inventory[$name] = $file.FullName
    }
    $manifestPath = Join-Path $entryDir 'install-manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath)) {
        return [pscustomobject]@{ ok = $false; error = "install-manifest.json missing for $($Entry.version)/$($Entry.tag)"; path = $entryDir }
    }
    $manifestHash = Get-Sha256Hex -Path $manifestPath
    if (($Entry.PSObject.Properties['install_manifest_sha256'] -or $Entry.PSObject.Properties['previous_slot']) -and
        !$manifestHash.Equals($Entry.install_manifest_sha256)) {
        throw 'Installation manifest changed since this copy was installed.'
    }
    $Manifest = Read-JsonFile -Path $manifestPath
    Assert-UninstallRoot $Prefix $Manifest 'myrmeon-install-manifest/1'
    if ($Manifest.version -cne $Entry.version -or $Manifest.tag -cne $Entry.tag -or
        !$Entry.dir.Equals($Manifest.dir) -or $Manifest.slot_id -cne $Entry.slot_id -or $Manifest.files -isnot [array] -or !$Manifest.files.Count) {
        throw 'Installed manifest identity does not match the requested slot.'
    }
    if (($Entry.PSObject.Properties['file_count'] -and $Entry.file_count -ne $Manifest.files.Count) -or
        ($Manifest.PSObject.Properties['file_count'] -and $Manifest.file_count -ne $Manifest.files.Count)) {
        throw 'Installed file count does not match the installation record.'
    }
    if (($Entry.PSObject.Properties['package_kind'] -and $Entry.package_kind -cne $Manifest.source.kind) -or
        ($Entry.PSObject.Properties['package_sha256'] -and $Entry.package_sha256 -cne $Manifest.source.sha256) -or
        ($Entry.PSObject.Properties['installed_at_utc'] -and
            [datetimeoffset]$Entry.installed_at_utc -ne [datetimeoffset]$Manifest.installed_at_utc)) {
        throw 'Installed package does not match the installation record.'
    }
    $check = Compare-SlotFiles $Manifest.files $inventory
    return [pscustomobject]@{
        ok      = ($check.errors.Count -eq 0)
        error   = ($check.errors -join '; ')
        owned   = $check.owned
        preserved = $check.preserved
        manifest_sha256 = $manifestHash
        path    = $entryDir
        version = $manifest.version
        tag     = $manifest.tag
        files   = $manifest.files.Count
    }
}

function Assert-SlotIdentity {
    param([object]$Entry)
    foreach ($token in @($Entry.version, $Entry.tag)) {
        if ($token -isnot [string] -or $token -cnotmatch '\A[A-Za-z0-9][A-Za-z0-9._-]*\z' -or $token.EndsWith('.')) {
            throw 'Invalid installation version or tag.'
        }
    }
    # Match the installer's directory convention, including its default suffix rule.
    $dir = "versions/$($Entry.version)"
    if ($Entry.tag -ne 'default') { $dir += "-$($Entry.tag)" }
    if ($null -ne $Entry.slot_id) {
        if ($Entry.slot_id -isnot [string] -or $Entry.slot_id -cnotmatch '\A[a-f0-9]{32}\z') { throw 'Invalid physical slot ID.' }
        $dir += "-g$($Entry.slot_id)"
    }
    if (!$dir.Equals($Entry.dir) -or !"$dir/install-manifest.json".Equals($Entry.install_manifest)) {
        throw 'Installation paths do not match the slot identity.'
    }
}

function Assert-UninstallRoot {
    param([string]$Prefix, [object]$Record, [string]$Schema)
    if (!$Schema.Equals($Record.schema) -or $Record.prefix -isnot [string] -or
        !$Prefix.TrimEnd('\').Equals($Record.prefix.TrimEnd('\'), [StringComparison]::OrdinalIgnoreCase)) {
        throw "Invalid $Schema metadata or wrong installation prefix."
    }
}

function Assert-PlainItem {
    param([IO.FileSystemInfo]$Item)
    if (!$Item.Exists -or ($Item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Missing item or reparse point in uninstall path: $($Item.FullName)"
    }
}

function Get-PlainFiles {
    param([IO.DirectoryInfo]$Root)
    for ($parent = $Root; $parent; $parent = $parent.Parent) { Assert-PlainItem $parent }
    $pending = New-Object 'System.Collections.Generic.Stack[IO.DirectoryInfo]'
    $pending.Push($Root)
    while ($pending.Count) {
        $folder = $pending.Pop()
        Assert-PlainItem $folder
        foreach ($item in $folder.EnumerateFileSystemInfos()) {
            Assert-PlainItem $item
            if ($item -is [IO.DirectoryInfo]) { $pending.Push($item) }
            else { $item }
        }
    }
}

function Assert-RelativeFile {
    param([object]$Name)
    if ($Name -isnot [string]) { throw 'Unsafe relative file path in install manifest.' }
    $invalid = [IO.Path]::GetInvalidFileNameChars()
    foreach ($part in $Name.Split('/')) {
        if (!$part -or $part.IndexOfAny($invalid) -ge 0 -or $part.EndsWith('.') -or $part.EndsWith(' ')) {
            throw 'Unsafe relative file path in install manifest.'
        }
    }
}

function Resolve-UninstallSlot {
    param([string]$Prefix, [string]$Tag = 'default', [string]$TargetVersion)
    # Finish all identity and path checks before any mutation, including with -Force.
    $versions = [IO.DirectoryInfo](Join-Path $Prefix 'versions')
    for ($parent = $versions; $parent; $parent = $parent.Parent) { Assert-PlainItem $parent }
    $historyPath = Join-Path $Prefix 'history.json'
    Assert-PlainItem ([IO.FileInfo]$historyPath)
    $record = Read-JsonFile -Path $historyPath
    Assert-UninstallRoot $Prefix $record 'myrmeon-install-history/1'
    if ($record.entries -isnot [array]) { throw 'Invalid installation history.' }
    $keep = New-Object System.Collections.Generic.List[object]
    $selected = $null
    foreach ($entry in $record.entries) {
        Assert-SlotIdentity $entry
        if ($entry.retained -ne $true -and $entry.tag.Equals($Tag) -and (!$TargetVersion -or $entry.version.Equals($TargetVersion))) {
            if ($selected) { throw 'Ambiguous uninstall request. Check -Status and specify one -Tag and -TargetVersion.' }
            $selected = $entry
        } else {
            $keep.Add($entry)
        }
    }
    if (!$selected) { throw "No matching uninstall slot for tag '$Tag' and version '$TargetVersion' in $Prefix." }
    foreach ($other in $keep) {
        if ($other.dir.Equals($selected.dir, [StringComparison]::OrdinalIgnoreCase)) {
            throw 'Another installation entry shares the selected directory.'
        }
    }
    $currentPath = Join-Path $Prefix 'current.json'
    $clearCurrent = $false
    if (Test-Path -LiteralPath $currentPath) {
        Assert-PlainItem ([IO.FileInfo]$currentPath)
        $current = Read-JsonFile -Path $currentPath
        Assert-SlotIdentity $current
        $active = @($record.entries | Where-Object {
            $_.version.Equals($current.version) -and $_.tag.Equals($current.tag) -and $_.dir.Equals($current.dir) -and $_.retained -ne $true
        })
        if (!'myrmeon-install-current/1'.Equals($current.schema) -or $active.Count -ne 1) {
            throw 'Current pointer does not identify one installation history entry.'
        }
        $clearCurrent = $current.dir.Equals($selected.dir)
    }

    $slot = [IO.DirectoryInfo](Join-Path $Prefix $selected.dir)
    # Check every ancestor and descendant before reading the slot manifest.
    $null = Get-PlainFiles $slot
    $manifest = Read-JsonFile -Path (Join-Path $Prefix $selected.install_manifest)
    Assert-UninstallRoot $Prefix $manifest 'myrmeon-install-manifest/1'
    if (!$selected.version.Equals($manifest.version) -or !$selected.tag.Equals($manifest.tag) -or
        !$selected.dir.Equals($manifest.dir) -or $manifest.files -isnot [array] -or !$manifest.files.Count) {
        throw 'Install manifest does not identify the selected slot.'
    }
    foreach ($file in $manifest.files) { Assert-RelativeFile $file.path }
    return [pscustomobject]@{
        entry = $selected; path = $slot.FullName; manifest = $manifest
        kept = $keep.ToArray(); currentPath = $currentPath; clearCurrent = $clearCurrent
    }
}

# ======================================================================================
# Mode: Status
# ======================================================================================
# Publish history first. The selected directory changes only at the atomic
# current.json replacement. A pending marker keeps consumers out until the
# selected side is known. No executable path is taken from the marker.
function Read-SelectionText {
    param([string]$Path)
    if ([IO.File]::Exists($Path)) {
        Assert-PlainItem ([IO.FileInfo]$Path)
        return [IO.File]::ReadAllText($Path)
    }
    if ([IO.Directory]::Exists($Path)) { throw "Expected an installation file: $Path" }
    return $null
}

function Write-SelectionText {
    param([string]$Path, [object]$Value)
    if ($null -eq $Value) {
        if ([IO.File]::Exists($Path)) {
            Assert-PlainItem ([IO.FileInfo]$Path)
            [IO.File]::Delete($Path)
        }
    } else {
        Publish-InstallFile -Path $Path -Value $Value
    }
}

function Assert-SelectionPair {
    param([object]$History, [object]$Current)
    if ($null -eq $History) {
        if ($null -ne $Current) { throw 'Selected program has no history.' }
        return
    }
    Assert-UninstallRoot $Prefix $History 'myrmeon-install-history/1'
    if ($History.entries -isnot [array]) { throw 'Invalid selection history.' }
    if ($null -ne $Current) {
        if (!'myrmeon-install-current/1'.Equals($Current.schema)) { throw 'Invalid selection pointer.' }
        Assert-SlotIdentity $Current
    }
    $dirs = @{}
    $found = $false
    foreach ($entry in $History.entries) {
        Assert-SlotIdentity $entry
        if ($entry.PSObject.Properties['retained'] -and $entry.retained -isnot [bool]) { throw 'Invalid retention flag.' }
        if ($dirs.ContainsKey($entry.dir)) { throw 'Duplicate installation directory.' }
        $dirs[$entry.dir] = $true
        if ($null -ne $Current -and !$entry.retained -and $entry.dir.Equals($Current.dir) -and
            $entry.version.Equals($Current.version) -and $entry.tag.Equals($Current.tag) -and
            $entry.slot_id -ceq $Current.slot_id) { $found = $true }
    }
    if ($null -ne $Current -and !$found) { throw 'Selected program is not active in its installation history.' }
}

function Assert-SelectionRecord {
    param([object]$Pending)
    foreach ($side in 'old','new') {
        $pair = @{}
        foreach ($name in 'history','current') {
            $field = $side + '_' + $name
            if (!$Pending.PSObject.Properties[$field]) { throw 'Incomplete selection record.' }
            $saved = $Pending.$field
            if ($null -eq $saved -and $field -ne 'new_history') { continue }
            if ($saved -isnot [string] -or !$saved.Trim().StartsWith('{')) { throw 'Malformed selection record.' }
            $pair[$name] = ConvertFrom-Json -InputObject $saved
        }
        Assert-SelectionPair $pair.history $pair.current
    }
}

function Repair-Selection {
    $marker = Join-Path $Prefix 'selection.pending.json'
    $text = Read-SelectionText $marker
    if ($null -eq $text) { return }
    $pending = $text | ConvertFrom-Json
    Assert-UninstallRoot $Prefix $pending 'myrmeon-install-selection/1'
    Assert-SelectionRecord $pending
    $history = Join-Path $Prefix 'history.json'
    $current = Read-SelectionText (Join-Path $Prefix 'current.json')
    $seen = Read-SelectionText $history
    if (($seen -cne $pending.old_history -and $seen -cne $pending.new_history) -or
        ($current -cne $pending.old_current -and $current -cne $pending.new_current)) {
        throw 'Installation changed during selection. Inspect selection.pending.json and the selected version before starting.'
    }
    if ($pending.old_current -cne $pending.new_current) {
        if ($current -ceq $pending.new_current) {
            if ($seen -cne $pending.new_history) { throw 'Selected program lacks its committed history.' }
        } elseif ($seen -cne $pending.old_history) {
            Write-SelectionText $history $pending.old_history
        }
    }
    # Without a pointer change the atomic history write is itself the commit.
    [IO.File]::Delete($marker)
}

# A running image can outlive the read handle used to load it. Check the
# executable path, never a process name alone or an operator command line.
function Assert-WriterImageIdle {
    param([string]$Installed, [string]$Running)
    if (!$Running -or ![IO.Path]::IsPathRooted($Running)) {
        throw 'Cannot identify a running Myrmeon writer. Selection unchanged.'
    }
    $paths = foreach ($path in $Installed, $Running) {
        if ($path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) { $path = '\\' + $path.Substring(8) }
        elseif ($path.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) { $path = $path.Substring(4) }
        [IO.Path]::GetFullPath($path)
    }
    if ($paths[0].Equals($paths[1], [StringComparison]::OrdinalIgnoreCase)) {
        throw "Installed writer is still running. Stop it before changing selection: $Installed"
    }
}

function Enter-WriterHandoff {
    param([object]$Current, [System.Collections.Generic.List[System.IO.FileStream]]$Handles)
    Assert-SlotIdentity $Current
    $slot = Join-Path $Prefix $Current.dir
    # Hold the old entry points through the selector commit and marker repair.
    # This also covers older programs that never opened current.json. Leave
    # the control client available for emergency STOP and diagnostics.
    foreach ($relative in 'bin\myrmeon-supervisor.exe','bin\myrmeon-trading-service.exe',
             'bin\myrmeon-strategy-worker.exe','bin\myrmeon-journal.exe','bin\myrmeon-reader.exe',
             'bin\myrmeon-sim-venue.exe','bin\myrmeon-paper-exit.exe','desktop\Myrmeon.exe') {
        $image = [IO.FileInfo](Join-Path $slot $relative)
        if (!$image.Exists) { continue }
        Assert-PlainItem $image.Directory
        Assert-PlainItem $image
        try {
            $Handles.Add([IO.File]::Open($image.FullName, [IO.FileMode]::Open,
                [IO.FileAccess]::Read, [IO.FileShare]::None))
        } catch {
            throw "Cannot exclude an active installation writer: $($image.FullName)"
        }
        $name = [IO.Path]::GetFileNameWithoutExtension($image.Name)
        $owners = [Diagnostics.Process]::GetProcessesByName($name)
        try {
            foreach ($owner in $owners) {
                try { $running = $owner.MainModule.FileName }
                catch {
                    if ($owner.HasExited) { continue }
                    throw "Cannot identify a running $name process. Selection unchanged."
                }
                if (!$running -and $owner.HasExited) { continue }
                Assert-WriterImageIdle $image.FullName $running
            }
        } finally {
            foreach ($owner in $owners) { $owner.Dispose() }
        }
    }
}

function Publish-Selection {
    param([object]$History, [object]$Current, [switch]$KeepCurrent)
    $marker = Join-Path $Prefix 'selection.pending.json'
    $historyPath = Join-Path $Prefix 'history.json'
    $currentPath = Join-Path $Prefix 'current.json'
    $newHistoryText = (ConvertTo-Json -InputObject $History -Depth 30) + [Environment]::NewLine
    # A branch with no output serializes as {} on Windows PowerShell 5.1.
    # Use an explicit JSON null for an intentionally absent selector.
    $newCurrentText = $null
    if ($KeepCurrent) { $newCurrentText = Read-SelectionText $currentPath }
    elseif ($null -ne $Current) { $newCurrentText = (ConvertTo-Json -InputObject $Current -Depth 8) + [Environment]::NewLine }
    $pending = [ordered]@{
        schema = 'myrmeon-install-selection/1'; prefix = $Prefix
        old_history = Read-SelectionText $historyPath
        new_history = $newHistoryText
        old_current = Read-SelectionText $currentPath
        new_current = $newCurrentText
    }
    $recordText = ConvertTo-Json -InputObject $pending -Depth 5
    Assert-SelectionRecord (ConvertFrom-Json -InputObject $recordText)
    $images = New-Object 'System.Collections.Generic.List[System.IO.FileStream]'
    try {
        if (!$KeepCurrent -and $null -ne $pending.old_current) {
            Enter-WriterHandoff (ConvertFrom-Json -InputObject $pending.old_current) $images
        }
        Publish-InstallFile $marker $recordText
        try {
            Write-SelectionText $historyPath $newHistoryText
            if (!$KeepCurrent) { Write-SelectionText $currentPath $newCurrentText }
        } finally {
            Repair-Selection
        }
    } finally {
        foreach ($image in $images) { $image.Dispose() }
    }
}

function Assert-SlotWritable {
    param([object]$Entry, [hashtable]$Owned)
    Assert-SlotIdentity $Entry
    $dir = Join-Path $Prefix $Entry.dir
    Assert-PlainItem ([IO.DirectoryInfo]$dir)
    foreach ($file in Get-PlainFiles $dir) {
        Assert-PlainItem $file
        if ($null -ne $Owned) {
            if (!$Owned.ContainsKey($file.FullName) -and $file.FullName -ine (Join-Path $dir 'install-manifest.json')) { continue }
            if ($file.IsReadOnly) { throw "Cannot remove read-only installation file: $($file.FullName)" }
        }
        try {
            $handle = [IO.File]::Open($file.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
            $handle.Dispose()
        } catch {
            throw "Installation file in use or inaccessible. Stop the previous application first: $($file.FullName)"
        }
    }
}

function Remove-VerifiedSlotFiles {
    param([string]$Directory, [object]$Verified)
    $root = [IO.DirectoryInfo]$Directory
    if (!$root.FullName.Equals($Verified.path, [StringComparison]::OrdinalIgnoreCase) -or
        !$root.Parent.FullName.Equals($versionsRoot, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Cannot remove files outside the verified installation directory.'
    }
    $manifest = Join-Path $root.FullName 'install-manifest.json'
    $parents = @{}
    # Keep the manifest until every matching payload has been removed.
    foreach ($name in (@($Verified.owned.Keys) + $manifest)) {
        $file = [IO.FileInfo]$name
        if (!$file.FullName.StartsWith($root.FullName + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw 'File outside the verified installation directory.'
        }
        for ($folder = $file.Directory; $folder; $folder = $folder.Parent) {
            Assert-PlainItem $folder
            if ($folder.FullName.Length -ge $root.FullName.Length) { $parents[$folder.FullName] = $true }
        }
        Assert-PlainItem $file
        $hash = if ($name -eq $manifest) { $Verified.manifest_sha256 } else { $Verified.owned[$name] }
        if ((Get-Sha256Hex $file.FullName) -ne $hash) { throw "File changed during cleanup: $name" }
        [IO.File]::Delete($file.FullName)
    }
    # Only empty directories that contained verified files are eligible.
    foreach ($name in ($parents.Keys | Sort-Object Length -Descending)) {
        for ($folder = [IO.DirectoryInfo]$name; $folder; $folder = $folder.Parent) { Assert-PlainItem $folder }
        if ([IO.Directory]::GetFileSystemEntries($name).Length -eq 0) { [IO.Directory]::Delete($name, $false) }
    }
}

function Enter-Selection {
    $key = [Text.Encoding]::UTF8.GetBytes($Prefix.TrimEnd('\').ToUpperInvariant())
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $name = 'Local\MyrmeonInstall-' + [BitConverter]::ToString($sha.ComputeHash($key)) }
    finally { $sha.Dispose() }
    $guard = [Threading.Mutex]::new($false, $name)
    try {
        if (!$guard.WaitOne(0)) { throw 'Another installation change is in progress.' }
    } catch [Threading.AbandonedMutexException] {
        # This caller owns the abandoned lock and will resolve the marker.
    } catch { $guard.Dispose(); throw }
    return $guard
}

$selectionGuard = Enter-Selection
try {
if (Test-Path -LiteralPath $Prefix) {
    for ($folder = [IO.DirectoryInfo]$Prefix; $folder; $folder = $folder.Parent) { Assert-PlainItem $folder }
    Repair-Selection
}
if ($Status) {
    $result = [ordered]@{ schema = 'myrmeon-install-status/1'; prefix = $Prefix; current = $null; history = @(); integrity = @() }
    $history = Read-History
    $entries = Get-Entries -History $history; if ($null -eq $entries) { $entries = @() }
    $result.history = $entries
    $currentPath = Join-Path $Prefix 'current.json'
    if (Test-Path -LiteralPath $currentPath) { $result.current = Read-JsonFile -Path $currentPath }
    Assert-SelectionPair $history $result.current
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
    if (-not (Test-Path -LiteralPath $Prefix)) { throw "install prefix does not exist: $Prefix" }
    $history = Read-History
    $entries = Get-Entries -History $history; if ($null -eq $entries) { $entries = @() }
    if ($entries.Count -lt 1) { throw "no installed versions to roll back from in $Prefix" }
    $currentPath = Join-Path $Prefix 'current.json'
    if (-not (Test-Path -LiteralPath $currentPath)) { throw "current.json missing in $Prefix; cannot determine the active version" }
    $current = Read-JsonFile -Path $currentPath
    Assert-UninstallRoot $Prefix $history 'myrmeon-install-history/1'
    Assert-SelectionPair $history $current
    if ($current.schema -cne 'myrmeon-install-current/1') { throw 'Invalid installed pointer.' }
    $entries = @($history.entries)
    $currentIndex = -1
    for ($index = 0; $index -lt $entries.Count; $index++) {
        Assert-SlotIdentity $entries[$index]
        if ($entries[$index].dir -ceq $current.dir -and $entries[$index].retained -ne $true) {
            if ($currentIndex -ne -1) { throw 'Duplicate current slot.' }
            $currentIndex = $index
        }
    }
    if ($currentIndex -lt 0) { throw "current pointer does not match any history entry (current $($current.version)/$($current.tag))" }
    $target = Get-RollbackTarget -Entries $entries -CurrentIndex $currentIndex
    Assert-SlotWritable $current
    $verify = Verify-InstalledEntry -Entry $target
    if (-not $verify.ok) { throw "rollback target failed integrity verification: $($verify.error)" }
    foreach ($entry in $entries) {
        if ($entry.tag -ceq $target.tag -and $entry.version -ceq $target.version) {
            $entry | Add-Member -NotePropertyName retained -NotePropertyValue ($entry.dir -cne $target.dir) -Force
        }
    }
    $newCurrent = New-CurrentPointer -Entry $target
    Publish-Selection $history $newCurrent
    $rollbackLogPath = Join-Path $Prefix 'rollback-log.json'
    $log = [pscustomobject]@{ schema = 'myrmeon-install-rollback-log/1'; events = @() }
    if (Test-Path -LiteralPath $rollbackLogPath) { $log = Read-JsonFile -Path $rollbackLogPath }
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
    $plan = Resolve-UninstallSlot -Prefix $Prefix -Tag $Tag -TargetVersion $TargetVersion
    $verify = Verify-InstalledEntry -Entry $plan.entry
    if (!$verify.manifest_sha256) { throw 'Cannot uninstall without a verified installation manifest.' }
    if (-not $verify.ok -and -not $Force) {
        throw "refusing to uninstall $($plan.entry.version)/$($plan.entry.tag): installed files are modified or missing: $($verify.error) (use -Force)"
    }
    Assert-SlotWritable $plan.entry -Owned $verify.owned
    if ((Get-Sha256Hex (Join-Path $plan.path 'install-manifest.json')) -cne $verify.manifest_sha256) {
        throw 'Installation manifest changed during uninstall. Selection unchanged.'
    }
    $nextHistory = [pscustomobject]@{ schema = 'myrmeon-install-history/1'; prefix = $Prefix; entries = $plan.kept }
    # Leave the slot intact until it cannot be selected through this prefix.
    $pointer = if (!$plan.clearCurrent -and [IO.File]::Exists($plan.currentPath)) {
        Read-JsonFile -Path $plan.currentPath
    }
    Publish-Selection $nextHistory $pointer -KeepCurrent:(!$plan.clearCurrent)
    try { Remove-VerifiedSlotFiles $plan.path $verify }
    catch { throw "Selection removed but cleanup incomplete. Inspect $($plan.path) before further changes. $($_.Exception.Message)" }
    $result = [ordered]@{
        schema         = 'myrmeon-install-action/1'
        action         = 'uninstall'
        ok             = $true
        prefix         = $Prefix
        removed        = @([ordered]@{
            version = $plan.entry.version; tag = $plan.entry.tag
            dir = $plan.entry.dir; integrity_ok = $verify.ok
            preserved_files = $verify.preserved; directory_retained = [IO.Directory]::Exists($plan.path)
        })
        kept           = $plan.kept
        current_cleared = $plan.clearCurrent
        forced         = [bool]$Force
    }
    Write-Output ($result | ConvertTo-Json -Depth 12)
    exit 0
}

# ======================================================================================
# Mode: Install
# ======================================================================================
$source = Get-PackageSource -Path $PackagePath
if ($source.kind -eq 'directory') {
    $src = $source.path.TrimEnd('\') + '\'
    $dest = $Prefix.TrimEnd('\') + '\'
    if ($dest.StartsWith($src, [StringComparison]::OrdinalIgnoreCase)) { throw 'Cannot stage an installation inside its package.' }
    $null = Get-PlainFiles $source.path
}
$null = [IO.Directory]::CreateDirectory($versionsRoot)
for ($folder = [IO.DirectoryInfo]$versionsRoot; $folder; $folder = $folder.Parent) { Assert-PlainItem $folder }
$history = Read-History
$selected = Read-SelectionText (Join-Path $Prefix 'current.json')
$active = $null
$previousSlot = $null
if ($null -ne $selected) {
    $active = $selected | ConvertFrom-Json
    if ($null -eq $active) { throw 'Invalid current selection.' }
}
Assert-SelectionPair $history $active
if ($null -ne $active) {
    Assert-SlotWritable $active
    $prior = @($history.entries | Where-Object { $_.dir -ceq $active.dir })
    $previousSlot = Get-SlotReference $prior[0]
}
$stagingBase = Join-Path $Prefix 'staging'
$null = [IO.Directory]::CreateDirectory($stagingBase)
Assert-PlainItem ([IO.DirectoryInfo]$stagingBase)
$stagingRoot = Join-Path $stagingBase ([guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($stagingRoot)
$stagingDir = Join-Path $stagingRoot 'payload'
$unpublished = $null
try {
    if ($source.kind -eq 'zip') {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [System.IO.Compression.ZipFile]::ExtractToDirectory($source.path, $stagingDir)
    } else {
        $null = [IO.Directory]::CreateDirectory($stagingDir)
        foreach ($item in Get-ChildItem -LiteralPath $source.path -Force) {
            Assert-PlainItem $item
            Copy-Item -LiteralPath $item.FullName -Destination $stagingDir -Recurse -Force
        }
    }
    $identity = Get-PackageIdentity -DirectoryToCheck $stagingDir
    $sums = Test-PackageFileSums -DirectoryToCheck $stagingDir
    if ($sums.mismatches.Count -gt 0) {
        throw "package integrity verification failed: $($sums.mismatches -join '; ')"
    }
    if ($sums.checked -eq 0) { throw 'Package has no verified files.' }
    $entryName = if ($Tag -eq 'default') { $identity.version } else { "$($identity.version)-$Tag" }
    $expected = "versions/$entryName"
    Assert-SlotIdentity ([pscustomobject]@{
        version = $identity.version; tag = $Tag; dir = $expected; install_manifest = "$expected/install-manifest.json"
    })
    $same = @($history.entries | Where-Object {
        $_.tag -ceq $Tag -and $_.version -ceq $identity.version -and $_.retained -ne $true
    })
    if ($same.Count -gt 1) { throw 'Ambiguous installation slot. Inspect -Status.' }
    if ($same.Count) {
        if (!$Force) { throw 'Version and tag already installed. Choose a different tag or use -Force.' }
        Assert-SlotWritable $same[0]
    }
    # Never reuse a path that could be held by the running desktop or a stale bridge.
    $slotID = [guid]::NewGuid().ToString('N')
    $entryName += "-g$slotID"
    $versionDir = Join-Path $versionsRoot $entryName
    [IO.Directory]::Move($stagingDir, $versionDir)
    $unpublished = $versionDir
    $candidate = [IO.DirectoryInfo]$versionDir
    Assert-PlainItem $candidate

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
    if (Test-Path -LiteralPath $smokeResultPath) {
        $smokeJson = Read-JsonFile -Path $smokeResultPath
        $smokeVerdict = $smokeJson.summary.verdict
    }
    if ($smokeExit -ne 0 -or $smokeVerdict -cne 'PASS') {
        throw "Candidate failed its clean-environment smoke (exit $smokeExit, verdict $smokeVerdict). Selection unchanged."
    }
    $afterSmoke = Test-PackageFileSums -DirectoryToCheck $versionDir
    if ($afterSmoke.digest -cne $sums.digest -or $afterSmoke.checked -ne $sums.checked -or $afterSmoke.mismatches.Count -gt 0) {
        throw 'Package changed during smoke. Selection unchanged.'
    }

    # Build the install manifest for the installed copy.
    $files = New-Object System.Collections.Generic.List[object]
    $versionFiles = Get-PlainFiles $versionDir | Sort-Object FullName
    foreach ($file in $versionFiles) {
        Assert-PlainItem $file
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
        slot_id            = $slotID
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
            checks_total = $(if (Test-Path -LiteralPath $smokeResultPath) { (Read-JsonFile -Path $smokeResultPath).summary.checks_total } else { $null })
        }
        file_count         = $files.Count
        files              = $files.ToArray()
    }
    Write-JsonFile -Path (Join-Path $versionDir 'install-manifest.json') -Value $installManifest

    $entries = New-Object System.Collections.Generic.List[object]
    foreach ($existing in $history.entries) {
        if ($same.Count -and $same[0].dir -ceq $existing.dir) {
            $existing | Add-Member -NotePropertyName retained -NotePropertyValue $true -Force
        }
        $entries.Add($existing)
    }
    $entry = [pscustomobject][ordered]@{
        slot_id          = $slotID
        version          = $identity.version
        tag              = $Tag
        dir              = ("versions/" + $entryName)
        install_manifest = ("versions/" + $entryName + "/install-manifest.json")
        install_manifest_sha256 = Get-Sha256Hex (Join-Path $versionDir 'install-manifest.json')
        previous_slot    = $previousSlot
        installed_at_utc = $installManifest.installed_at_utc
        package_sha256   = $source.sha256
        package_kind     = $source.kind
        file_count       = $files.Count
    }
    $entries.Add($entry)
    $newHistory = [pscustomobject]@{ schema = 'myrmeon-install-history/1'; prefix = $Prefix; entries = $entries.ToArray() }
    Assert-SlotIdentity $entry
    if (!(Verify-InstalledEntry -Entry $entry).ok) { throw 'New install manifest verification failed.' }
    if ($null -ne $selected) { Assert-SlotWritable $active }
    Install-McpLauncher
    $current = New-CurrentPointer -Entry $entry
    Publish-Selection $newHistory $current
    $unpublished = $null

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
    # Cleanup is confined to this invocation's private staging directory.
    $scratch = [IO.DirectoryInfo]$stagingRoot
    if ($scratch.Exists -and $scratch.Parent.FullName -ceq [IO.Path]::GetFullPath($stagingBase) -and
        $scratch.Name -cmatch '\A[0-9a-f]{32}\z' -and !($scratch.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        # Never remove a committed copy, an unresolved candidate or another invocation's work.
        $null = Get-PlainFiles $scratch
        if ($unpublished -and $unpublished -ceq (Join-Path $versionsRoot $entryName) -and
            $entryName.EndsWith("-g$slotID") -and $slotID -cmatch '\A[a-f0-9]{32}\z') {
            try {
                $marker = Read-SelectionText (Join-Path $Prefix 'selection.pending.json')
                $pointer = Read-SelectionText (Join-Path $Prefix 'current.json')
                $ledger = Read-SelectionText (Join-Path $Prefix 'history.json')
                if ($null -eq $marker -and $pointer -notmatch $slotID -and $ledger -notmatch $slotID) {
                    $null = Get-PlainFiles $unpublished
                    [IO.Directory]::Move($unpublished, (Join-Path $scratch.FullName 'rejected'))
                }
            } catch {
                Write-Warning "Leaving unverified candidate for inspection: $unpublished"
            }
        }
        Remove-Item -LiteralPath $scratch.FullName -Recurse -Force -ErrorAction SilentlyContinue
    }
}
} finally {
    $selectionGuard.ReleaseMutex()
    $selectionGuard.Dispose()
}



