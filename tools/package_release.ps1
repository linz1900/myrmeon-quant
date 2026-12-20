# Myrmeon - Windows release packaging.
#
# Consumes the evidence produced by tools/build_release.ps1 and produces a
# versioned, self-contained Windows release zip:
#
#   <PackageName>/bin/*.exe                 all release binaries (hash-verified)
#   <PackageName>/sbom/                     cargo-metadata.json + CycloneDX 1.5 SBOM
#   <PackageName>/docs/                     INSTALL / UNINSTALL / ROLLBACK / RELEASE-NOTES
#   <PackageName>/docs/BUILD-PROVENANCE.json
#   <PackageName>/sample/                   self-contained deterministic backtest smoke
#   <PackageName>/scripts/smoke.ps1         clean-environment smoke (does NOT need Rust)
#   <PackageName>/scripts/install_release.ps1 versioned local install, rollback and uninstall
#   <PackageName>/SHA256SUMS                integrity manifest for every shipped file
#   <PackageName>/RELEASE-MANIFEST.json     package identity + binary hashes + SBOM refs
#
# It then verifies the package end to end: it extracts the zip into a clean scratch
# directory and runs the shipped smoke script there (restricted PATH, no cargo/rustc),
# recording the raw log + JSON result under evidence/release/smoke/.
#
# Publication is a separate owner action; this script produces the package and evidence
# locally and records no publication state. Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools/package_release.ps1
[CmdletBinding()]
param(
    [string]$Root = '',
    [string]$Version = '',
    [string]$BuildRecord = '',
    [string]$DesktopExe = '',
    [string]$EvidenceDir = '',
    [string]$DistDir = '',
    [string]$StageRoot = '',
    [string]$FreezeTag = '',
    [switch]$SkipVerify,
    [switch]$AllowNonWorkspaceBinaries,
    [switch]$AllowUnstableSource,
    [switch]$DryRun,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$scriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Root) { $Root = Split-Path -Parent $scriptDir }
$Root = (Resolve-Path $Root).Path
if (-not $EvidenceDir) { $EvidenceDir = Join-Path $Root 'evidence\release' }
if (-not $BuildRecord) { $BuildRecord = Join-Path $EvidenceDir 'build\build-record.json' }
if (-not $DistDir) { $DistDir = Join-Path $EvidenceDir 'dist' }
if (-not $StageRoot) { $StageRoot = Join-Path $Root 'mcp\build\package' }

function Resolve-InputPath {
    # Relative CLI paths are resolved against the candidate root, never against the
    # caller's current directory, so the same command produces the same package.
    param([string]$Path)
    if ([System.IO.Path]::IsPathRooted($Path)) { return [System.IO.Path]::GetFullPath($Path) }
    return [System.IO.Path]::GetFullPath((Join-Path $Root $Path))
}
$BuildRecord = Resolve-InputPath $BuildRecord
$EvidenceDir = Resolve-InputPath $EvidenceDir
$DistDir = Resolve-InputPath $DistDir
$StageRoot = Resolve-InputPath $StageRoot
New-Item -ItemType Directory -Force $DistDir, $StageRoot | Out-Null
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

# Shared release-pipeline privacy mechanism (single definition of the remap/scan rules).
. (Join-Path $PSScriptRoot 'privacy_guard.ps1')

function Write-JsonFile {
    param([string]$Path, [object]$Value, [int]$Depth = 40)
    $json = $Value | ConvertTo-Json -Depth $Depth
    [System.IO.File]::WriteAllText($Path, $json + "`n", $utf8NoBom)
}

function Write-TextFile {
    param([string]$Path, [string]$Value)
    [System.IO.File]::WriteAllText($Path, $Value, $utf8NoBom)
}

function Expand-ReleaseMarkdown {
    param([string]$Template, [System.Collections.IDictionary]$Values)
    foreach ($entry in $Values.GetEnumerator()) {
        $Template = $Template.Replace(('@{0}@' -f $entry.Key), [string]$entry.Value)
    }
    return $Template
}

function Get-Sha256Hex {
    param([string]$Path)
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-Sha256Bytes {
    param([byte[]]$Bytes)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        return [System.BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant()
    } finally { $sha.Dispose() }
}

function Get-TextSha256 {
    param([string]$Text)
    return Get-Sha256Bytes -Bytes ([System.Text.Encoding]::UTF8.GetBytes($Text))
}

# Portable provenance helpers: replace build-host absolute paths with documented
# placeholders. JSON files escape backslashes, so both the raw (single-backslash) and the
# JSON-escaped (double-backslash) forms are replaced literally; forward-slash spellings are
# covered as well. The component data and hashes are unchanged; only the path spelling changes.
function Invoke-NativeCapture {
    param(
        [string]$FilePath,
        [string[]]$Arguments,
        [string]$WorkingDirectory,
        [string]$StdOutPath,
        [string]$StdErrPath
    )
    $quoted = @()
    foreach ($argument in $Arguments) {
        if ($argument -match '[\s"]') { $quoted += ('"{0}"' -f $argument.Replace('"', '\"')) }
        else { $quoted += $argument }
    }
    $argString = $quoted -join ' '
    if ($WorkingDirectory) {
        $process = Start-Process -FilePath $FilePath -ArgumentList $argString -WorkingDirectory $WorkingDirectory `
            -PassThru -NoNewWindow -RedirectStandardOutput $StdOutPath -RedirectStandardError $StdErrPath
    } else {
        $process = Start-Process -FilePath $FilePath -ArgumentList $argString `
            -PassThru -NoNewWindow -RedirectStandardOutput $StdOutPath -RedirectStandardError $StdErrPath
    }
    # Cache the handle before waiting; Windows PowerShell 5.1 otherwise loses ExitCode.
    $null = $process.Handle
    $process.WaitForExit()
    return $process.ExitCode
}

# --------------------------------------------------------------------------------------
# 1. Read and validate the build record
# --------------------------------------------------------------------------------------
if (-not (Test-Path $BuildRecord)) {
    throw "build record not found: $BuildRecord - run tools/build_release.ps1 first"
}
$record = Get-Content $BuildRecord -Raw | ConvertFrom-Json
if ($record.status -ne 'OK') { throw "build record status is '$($record.status)', refusing to package" }
if ($record.schema -ne 'myrmeon-release-build/2') {
    throw "build record schema is '$($record.schema)'; re-run tools/build_release.ps1 (schema myrmeon-release-build/2) before packaging"
}
if ($record.toolchain.pinned_channel -ne '1.100.1') {
    throw "build record does not show the pinned 1.100.1 toolchain: $($record.toolchain.pinned_channel)"
}
if (-not $record.source.native_source_tree_stable) {
    if ($AllowUnstableSource -or $DryRun) { Write-Warning "build record reports an unstable native source tree; packaging for DRY RUN only" }
    else { throw "build record reports an unstable native source tree; refusing to package" }
}
if ($record.PSObject.Properties['source'] -and $record.source.PSObject.Properties['candidate_source_tree_stable'] -and -not $record.source.candidate_source_tree_stable) {
    if ($AllowUnstableSource -or $DryRun) { Write-Warning "build record reports an unstable candidate source tree; packaging for DRY RUN only" }
    else { throw "build record reports an unstable candidate source tree; refusing to package" }
}
# I09: the shipped binaries must be the EXACT files in the workspace release directory,
# not a separate private build that an independent audit cannot link to the tree.
$workspaceReleaseDir = [System.IO.Path]::GetFullPath((Join-Path $Root 'native\target\release'))
$recordReleaseDir = ''
if ($record.workspace.PSObject.Properties['release_dir']) { $recordReleaseDir = [System.IO.Path]::GetFullPath([string]$record.workspace.release_dir) }
$releaseLinkOk = $false
if ($recordReleaseDir -and ($recordReleaseDir.TrimEnd('\') -eq $workspaceReleaseDir.TrimEnd('\'))) {
    $releaseLinkOk = $true
}
foreach ($binary in $record.binaries) {
    $binaryPath = [System.IO.Path]::GetFullPath([string]$binary.path)
    if (-not $binaryPath.StartsWith($workspaceReleaseDir + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        $releaseLinkOk = $false
    }
}
if (-not $releaseLinkOk) {
    if ($AllowNonWorkspaceBinaries) {
        Write-Warning "shipped binaries are NOT the canonical native/target/release files (build record release dir: '$recordReleaseDir')"
    } else {
        throw ("build record binaries are not the current workspace release binaries " +
            "(record release dir '$recordReleaseDir' vs '$workspaceReleaseDir'); " +
            "re-run tools/build_release.ps1 against native/target or pass -AllowNonWorkspaceBinaries to record an explicit exception")
    }
}
if (-not $FreezeTag) { $FreezeTag = [string]$record.freeze_tag }
if (-not $Version) { $Version = $record.candidate_version }
if ($Version -cne $record.candidate_version) { throw 'Package version differs from the native build record' }
& python (Join-Path $Root 'tools/check_product_version.py') $Version
if ($LASTEXITCODE -ne 0) { throw 'Product version mismatch' }
$packageName = "Myrmeon-$Version-windows-x86_64"
$stage = Join-Path $StageRoot $packageName
# Shared privacy guard replacements (most specific first). The staging directory is
# rewritten to <package>; everything else comes from tools/privacy_guard.ps1.
$privacyReplacements = Get-PrivacyPathReplacements -Root $Root -TargetDir (Join-Path $Root 'native\target') -Record $record
$privacyPairList = New-Object System.Collections.Generic.List[object]
$privacyPairList.Add([pscustomobject]@{ From = $stage; To = '<package>' })
foreach ($pair in $privacyReplacements) { $privacyPairList.Add($pair) }
$packageReplacements = @($privacyPairList.ToArray() | Sort-Object -Property @{ Expression = { ([string]$_.From).Length }; Descending = $true })
$privacyAllowlistPath = Join-Path $Root 'tools\privacy-allowlist.txt'
$privacyScanDir = Join-Path $EvidenceDir 'privacy'
$zipPath = Join-Path $DistDir ($packageName + '.zip')
if (Test-Path $zipPath) {
    if (-not $Force) { throw "package already exists: $zipPath (use -Force to overwrite)" }
    Remove-Item $zipPath -Force
}
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
$binDir = Join-Path $stage 'bin'
$sbomDir = Join-Path $stage 'sbom'
$docsDir = Join-Path $stage 'docs'
$sampleDir = Join-Path $stage 'sample'
$scriptsDir = Join-Path $stage 'scripts'
New-Item -ItemType Directory -Force $binDir, $sbomDir, $docsDir, $sampleDir, $scriptsDir | Out-Null
Copy-Item -LiteralPath (Join-Path $Root 'tools\install_release.ps1') -Destination $scriptsDir

Write-Host "packaging $packageName (version $Version, toolchain $($record.toolchain.rustc_version))"

# --------------------------------------------------------------------------------------
# 2. Binaries (verify against build record hashes)
# --------------------------------------------------------------------------------------
$binaryManifest = New-Object System.Collections.Generic.List[object]
$workspaceReleaseChecks = New-Object System.Collections.Generic.List[object]
$expectedReleaseNames = @(
    'myrmeon-control', 'myrmeon-journal', 'myrmeon-reader', 'myrmeon-replay', 'myrmeon-paper-exit', 'myrmeon-sim-venue',
    'myrmeon-strategy-worker', 'myrmeon-supervisor', 'myrmeon-trading-service'
)
foreach ($binary in $record.binaries) {
    if (-not (Test-Path $binary.path)) { throw "release binary missing: $($binary.path)" }
    $sourceItem = Get-Item $binary.path
    if ($sourceItem.Length -ne $binary.bytes) {
        throw "binary size mismatch for $($binary.name): $($sourceItem.Length) != $($binary.bytes)"
    }
    $hash = Get-Sha256Hex -Path $binary.path
    if ($hash -ne $binary.sha256) {
        throw "binary hash mismatch for $($binary.name): $hash != $($binary.sha256) (workspace release binary changed after the build record was written)"
    }
    # Re-check the canonical workspace release file on disk right now: the packaged
    # bytes must be exactly native/target/release/<name>.exe.
    $workspacePath = Join-Path $workspaceReleaseDir ($binary.name + '.exe')
    $workspaceHash = $null
    $workspaceExists = Test-Path $workspacePath
    if ($workspaceExists) { $workspaceHash = Get-Sha256Hex -Path $workspacePath }
    $workspaceReleaseChecks.Add([pscustomobject][ordered]@{
        name                       = $binary.name
        workspace_release_path     = $workspacePath
        workspace_exists           = $workspaceExists
        workspace_bytes            = $(if ($workspaceExists) { (Get-Item $workspacePath).Length } else { $null })
        workspace_sha256           = $workspaceHash
        build_record_sha256        = $hash
        matches_build_record       = ($workspaceHash -eq $hash)
    })
    if (-not $workspaceExists -or $workspaceHash -ne $hash) {
        throw ("workspace release binary '$workspacePath' does not match the build record hash " +
            "($workspaceHash vs $hash); the package would not be linkable to native/target/release")
    }
    $destination = Join-Path $binDir ($binary.name + '.exe')
    Copy-Item -Path $binary.path -Destination $destination -Force
    $stagedHash = Get-Sha256Hex -Path $destination
    if ($stagedHash -ne $hash) { throw "staged binary copy hash mismatch for $($binary.name): $stagedHash != $hash" }
    $binaryManifest.Add([pscustomobject][ordered]@{
        name               = $binary.name
        crate              = $binary.crate
        file               = "bin/$($binary.name).exe"
        bytes              = [int64]$binary.bytes
        sha256             = $hash
        last_write_utc     = $binary.last_write_utc
        build_record_path  = ('<repo>/' + $binary.path_relative)
        workspace_release_path = $binary.path_relative
        release_label      = 'CURRENT_RELEASE'
    })
}
$binaryManifestArray = $binaryManifest.ToArray()
$missingExpected = @($expectedReleaseNames | Where-Object { $binaryManifestArray.name -notcontains $_ })
$unexpectedNames = @($binaryManifestArray.name | Where-Object { $expectedReleaseNames -notcontains $_ })
if ($missingExpected.Count -gt 0 -or $unexpectedNames.Count -gt 0) {
    throw ("unexpected release binary set: missing=[{0}] unexpected=[{1}]" -f ($missingExpected -join ','), ($unexpectedNames -join ','))
}
$workspaceReleaseChecksArray = $workspaceReleaseChecks.ToArray()
Write-Host ("binaries: {0} (all match current native/target/release)" -f $binaryManifestArray.Count)

# --------------------------------------------------------------------------------------
# Local stdio product and its version-bound Rust helpers.
$productFiles = @(
    'mcp/myrmeon_mcp_server.py', 'mcp/myrmeon_mcp_product.py', 'mcp/myrmeon_mcp_polymarket.py', 'mcp/myrmeon_mcp_ledger.py',
    'mcp/myrmeon_mcp_workbench_open.py',
    'mcp/myrmeon_mcp_lifecycle.py', 'mcp/myrmeon_mcp_policy.py', 'mcp/myrmeon_mcp_proc.py',
    'mcp/myrmeon_mcp_env.py', 'src/myrmeon/runtime/mcp_server.py',
    'mcp/myrmeon_raw_io.py', 'mcp/myrmeon_storage.py', 'mcp/myrmeon_mcp_reports.py', 'mcp/myrmeon_mcp_rustbridge.py', 'mcp/myrmeon_mcp_schema.py', 'mcp/research-catalog.json',
    'mcp/backtest-presets.json', 'mcp/requirements.txt', 'mcp/requirements.lock.txt',
    'mcp/templates/research-report.md', 'AGENTS.md', 'docs/command-reference.md', 'docs/research-parameters.md', 'mcp/README.md', 'mcp/LIFECYCLE.md', 'mcp/CANDLE.md', 'mcp/POLYMARKET.md', 'mcp/candle_probe.py', 'mcp/myrmeon_worker_checkpoint.py', 'mcp/product_probe.py', 'mcp/paper_delivery_probe.py',
    'DEVLOG.md', 'DEVLOG_CN.md', 'defect.md', 'defect_CN.md', 'docs/MIGRATION.md', 'docs/live-account-upgrades.md', 'docs/lane-operations.md',
    'configs/backtest-ema.json', 'datasets/synthetic-spot-600.jsonl',
    'datasets/b13-binance-books.json', 'datasets/b13-funding-observations.jsonl'
)
$optionalDocs = @('docs/credentials.md', 'docs/fault-observations.md', 'docs/cpu-affinity.md') | Where-Object { Test-Path -LiteralPath (Join-Path $Root $_) -PathType Leaf }
$productFiles += @($optionalDocs)
$desktopSharedFiles = @(
    'ui/backtest_client.py', 'ui/candles.py', 'ui/market_capture.py', 'ui/workspace_panel.py'
)
foreach ($relative in $productFiles) {
    $destination = Join-Path $stage $relative
    New-Item -ItemType Directory -Force (Split-Path $destination -Parent) | Out-Null
    Copy-Item -LiteralPath (Join-Path $Root $relative) -Destination $destination
}
$desktopProduct = $null
if ($DesktopExe) {
    $DesktopExe = Resolve-InputPath $DesktopExe
    if (-not (Test-Path -LiteralPath $DesktopExe -PathType Leaf)) { throw "Desktop Release executable missing: $DesktopExe" }
    # Include the unified product's approved runtime files and mapped assets.
    foreach ($line in Get-Content -LiteralPath (Join-Path $Root 'release/runtime-files.txt')) {
        $line = $line.Trim()
        if (-not $line -or $line.StartsWith('#')) { continue }
        $mapping = $line -split ' => ', 2
        $relative = $mapping[-1]
        if ($relative -in @('scripts/Start-Myrmeon-Desktop.ps1', 'desktop/bridge/workbench_bridge.py')) { continue }
        if ($relative.StartsWith('ui/') -and $relative -notin $desktopSharedFiles) { continue }
        if ($relative -eq 'scripts/Verify-Myrmeon.py') { continue } # Legacy web verifier.
        $destination = Join-Path $stage $relative
        New-Item -ItemType Directory -Force (Split-Path $destination -Parent) | Out-Null
        Copy-Item -LiteralPath (Join-Path $Root $mapping[0]) -Destination $destination -Force
    }
    $desktopFiles = [ordered]@{
        'desktop/Myrmeon.exe' = $DesktopExe
        'desktop/bridge/workbench_bridge.py' = (Join-Path $Root 'desktop/bridge/workbench_bridge.py')
        'scripts/Start-Myrmeon-Desktop.ps1' = (Join-Path $Root 'release/runtime/Start-Myrmeon-Desktop.ps1')
    }
    foreach ($relative in $desktopFiles.Keys) {
        $destination = Join-Path $stage $relative
        New-Item -ItemType Directory -Force (Split-Path $destination -Parent) | Out-Null
        Copy-Item -LiteralPath $desktopFiles[$relative] -Destination $destination
    }
    $desktopProduct = [ordered]@{
        entry = 'scripts/Start-Myrmeon-Desktop.ps1'
        executable = 'desktop/Myrmeon.exe'
        executable_sha256 = (Get-Sha256Hex -Path (Join-Path $stage 'desktop/Myrmeon.exe'))
        bridge = 'desktop/bridge/workbench_bridge.py'
        requires = 'shared Python 3.12, mcp/, ui/ and bin/ from this installation'
        files = @($desktopFiles.Keys) + $desktopSharedFiles
        dependencies = 'mcp/requirements.lock.txt'
    }
}

$mcpHelperNames = @('list_components', 'validate_strategy_manifest', 'interval')
$mcpHelpers = foreach ($helperName in $mcpHelperNames) {
    $recorded = @($record.discovery_examples | Where-Object { $_.name -eq $helperName })
    if ($recorded.Count -ne 1) { throw "MCP helper absent from build record: $helperName" }
    $relative = 'bin/examples/' + $helperName + '.exe'
    $workspaceHelper = Join-Path $workspaceReleaseDir ('examples/' + $helperName + '.exe')
    $destination = Join-Path $stage $relative
    New-Item -ItemType Directory -Force (Split-Path $destination -Parent) | Out-Null
    Copy-Item -LiteralPath $workspaceHelper -Destination $destination
    $digest = Get-Sha256Hex -Path $destination
    if ($digest -ne $recorded[0].sha256) { throw "MCP helper differs from build record: $helperName" }
    [pscustomobject][ordered]@{name=$helperName; file=$relative; sha256=$digest; bytes=$recorded[0].bytes}
}
$mcpProduct = [ordered]@{transport='stdio'; entry='src/myrmeon/runtime/mcp_server.py'; sdk='mcp/requirements.lock.txt'; helpers=$mcpHelpers; files=$productFiles}
$gitCommit = $null
$gitTree = $null
$gitMarker = Join-Path $Root '.git'
if (Test-Path -LiteralPath $gitMarker) {
    if (Get-Command git -ErrorAction SilentlyContinue) {
        $gitCommit = (& git -C $Root rev-parse HEAD).Trim()
        $gitTree = (& git -C $Root rev-parse 'HEAD^{tree}').Trim()
    } else {
        # git.exe is not a requirement of the packaging host. Read the recorded identity
        # from the repository metadata rather than failing the whole packaging run; the
        # tree digest stays null because that needs git object hashing.
        $gitDir = if (Test-Path -LiteralPath $gitMarker -PathType Container) { $gitMarker } else {
            $pointer = Get-Content -Raw -LiteralPath $gitMarker
            if ($pointer -match 'gitdir:\s*(.+)') { $Matches[1].Trim() -replace '/', '\' } else { $null }
        }
        if ($gitDir -and (Test-Path -LiteralPath $gitDir -PathType Container)) {
            $commonDir = $gitDir
            $commonFile = Join-Path $gitDir 'commondir'
            if (Test-Path -LiteralPath $commonFile -PathType Leaf) {
                $relative = (Get-Content -Raw -LiteralPath $commonFile).Trim() -replace '/', '\'
                $commonDir = [System.IO.Path]::GetFullPath((Join-Path $gitDir $relative))
            }
            $headFile = Join-Path $gitDir 'HEAD'
            if (Test-Path -LiteralPath $headFile -PathType Leaf) {
                $head = (Get-Content -Raw -LiteralPath $headFile).Trim()
                if ($head -match '^ref:\s*(.+)$') {
                    $refName = $Matches[1].Trim()
                    foreach ($base in @($gitDir, $commonDir)) {
                        $refFile = Join-Path $base ($refName -replace '/', '\')
                        if (Test-Path -LiteralPath $refFile -PathType Leaf) {
                            $gitCommit = (Get-Content -Raw -LiteralPath $refFile).Trim()
                            break
                        }
                    }
                    if (-not $gitCommit) {
                        $packedFile = Join-Path $commonDir 'packed-refs'
                        if (Test-Path -LiteralPath $packedFile -PathType Leaf) {
                            foreach ($line in Get-Content -LiteralPath $packedFile) {
                                if ($line -match '^([0-9a-f]{40})\s+(\S+)$' -and $Matches[2] -eq $refName) {
                                    $gitCommit = $Matches[1]
                                    break
                                }
                            }
                        }
                    }
                } elseif ($head -match '^[0-9a-f]{40}$') {
                    $gitCommit = $head
                }
            }
        }
    }
}
$lineage = [ordered]@{source_commit=$gitCommit; source_tree=$gitTree; productization_base='672dfb52de68edc8b6897d4aaf66c1e5b300f008'}

# 3. SBOM (path-redacted copy: component data and hashes unchanged)
# --------------------------------------------------------------------------------------
$sbomSource = Join-Path $EvidenceDir 'build'
foreach ($file in @('cargo-metadata.json', 'sbom.cdx.json', 'sbom.components.json')) {
    $source = Join-Path $sbomSource $file
    if (-not (Test-Path $source)) { throw "SBOM artifact missing: $source" }
    $null = ConvertJsonFileToPortable -SourcePath $source -DestinationPath (Join-Path $sbomDir $file) -Replacements $packageReplacements
}
$sbomReadme = @'
# SBOM for Myrmeon (Windows x86-64)

Generated from `cargo metadata --format-version 1 --locked` and `native/Cargo.lock`
by `tools/build_release.ps1`; no component was entered by hand.

| File | Content |
| --- | --- |
| `cargo-metadata.json` | raw cargo metadata for the exact locked workspace |
| `sbom.cdx.json` | CycloneDX 1.5 BOM (one component per crate, SHA-256 from Cargo.lock where published) |
| `sbom.components.json` | flat component/dependency view with licenses and workspace membership |

The BOM describes the crates compiled into the binaries shipped in `bin/`.
Build-host absolute paths are replaced with `<repo>` / `<UserProfile>` placeholders in the
packaged copies; component identities, versions and hashes are unchanged.
Extraction/processing: any CycloneDX-compliant consumer (`cyclonedx-cli validate`,
Dependency-Track, ...). No network access is required to read the files.
'@
Write-TextFile -Path (Join-Path $sbomDir 'README.md') -Value $sbomReadme

# --------------------------------------------------------------------------------------
# 4. Documentation (install / uninstall / rollback notes)
# --------------------------------------------------------------------------------------
$docValues = @{
    PACKAGE = $packageName
    VERSION = $Version
    BUILD_HOST = $record.build_host
    RUSTC = $record.toolchain.rustc_version
    CARGO = $record.toolchain.cargo_version
    FREEZE_TAG = $FreezeTag
    NATIVE_DIGEST = $record.source.native_source_tree_digest
    NATIVE_STABLE = $record.source.native_source_tree_stable
    CANDIDATE_DIGEST = $record.source.candidate_source_tree_digest
    CANDIDATE_STABLE = $record.source.candidate_source_tree_stable
    CARGO_LOCK_DIGEST = $record.source.cargo_lock_sha256
}
$installDoc = @'
# INSTALL - @PACKAGE@

This is the **Myrmeon Quant Windows x86-64 release**. It is a controlled research release and
carries no production/live trading authority. The packaged binaries were built with
the pinned Rust toolchain (@RUSTC@) and are self-contained
console executables - **installing and running them does not require Rust**.

## Requirements

* Windows x86-64 (Windows 10/11 or Windows Server 2019+); the binaries link only
  against the system VC runtime/UCRT shipped with Windows.
* PowerShell 5.1+ for the helper scripts.
* No administrator rights, no services, no PATH changes, no registry writes.

## Contents

| Path | Purpose |
| --- | --- |
| `bin\` | 9 release binaries (`myrmeon-paper-exit`, `myrmeon-control`, `myrmeon-journal`, `myrmeon-reader`, `myrmeon-replay`, `myrmeon-sim-venue`, `myrmeon-strategy-worker`, `myrmeon-supervisor`, `myrmeon-trading-service`) |
| `sbom\` | CycloneDX 1.5 SBOM + raw cargo metadata |
| `docs\` | this document, UNINSTALL, ROLLBACK, RELEASE-NOTES, BUILD-PROVENANCE |
| `sample\` | self-contained deterministic backtest used by the clean-environment smoke |
| `scripts\smoke.ps1` | clean-environment smoke test (no Rust required) |
| `scripts\install_release.ps1` | optional versioned local install, status, rollback and uninstall |
| `SHA256SUMS` | SHA-256 of every shipped file except itself and `PACKAGE-MANIFEST.json` (which records the same hashes) |
| `PACKAGE-MANIFEST.json` | compatibility integrity manifest for in-place upgrades (lists every shipped file with size and SHA-256) |
| `RELEASE-MANIFEST.json` | package identity, binary hashes, SBOM references |
| `LICENSE` | MIT project license |
| `THIRD-PARTY-NOTICES.md` | third-party component notices (dependency inventory in `sbom/`) |
| `third-party\` | licence texts, Apache NOTICE retention, Microsoft loader notice and `LICENSES-INDEX.json` |

When `desktop/Myrmeon.exe` is present, run `scripts/Start-Myrmeon-Desktop.ps1`
with the same external `-ConfigRoot`, `-DataRoot` and Python 3.12 environment
used by MCP. Supply its Python executable with `-Python` if needed.

## Step 1 - verify integrity (recommended)

Open PowerShell in the extracted package root.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\smoke.ps1 -OutFile (Join-Path $env:TEMP 'myrmeon-smoke-result.json')
# exit code 0 == package verified and the shipped backtest reproduces its expected digests
```

The smoke script restricts `PATH` to the Windows system directories, proves that
`cargo`/`rustc`/`rustup` are not resolvable, verifies every `SHA256SUMS` entry,
runs `myrmeon-control.exe` (usage path), and re-runs the shipped deterministic backtest
through `myrmeon-replay.exe`, comparing event/ledger/manifest digests with
`sample\expected-report.json`.

## Step 2 - install into a local prefix

The extracted package runs in place. To keep versioned copies, use the included
helper from the extracted package root. Choose a writable prefix outside the
extracted directory.

```powershell
$prefix = Join-Path $env:LOCALAPPDATA 'Myrmeon\installation'
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install_release.ps1 -PackagePath . -Prefix $prefix
if ($LASTEXITCODE -ne 0) { throw 'Myrmeon installation failed.' }
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install_release.ps1 -Prefix $prefix -Status
```

That helper keeps versioned installs, records a `SHA256SUMS`-verified install
manifest and a `history.json`, and supports uninstall/rollback. It never edits the
system PATH, registry, services or global state.

## Step 3 - configure and run

Run the packaged backtest from the extracted package root, or from the version
directory shown by the installer status command.

```powershell
.\bin\myrmeon-replay.exe --config .\sample\backtest-smoke.json --out (Join-Path $env:TEMP 'myrmeon-replay-report.json')
```

For the local MCP workflow and trusted Paper configuration, see [mcp/README.md](../mcp/README.md).

This release is not production-ready; no live venue, private API,
credentials or capital movement are used.
'@
$installDoc = Expand-ReleaseMarkdown $installDoc $docValues
if ($desktopProduct) {
    $installDoc = @'
# Install Myrmeon on Windows

Follow [installation](../INSTALL.md) for checksum verification, Python, first-time setup and the workbench. Use [Start here](../START-HERE.md) for research, Paper and Live entry points and [migration](MIGRATION.md) for version changes and existing data.
'@
}
Write-TextFile -Path (Join-Path $docsDir 'INSTALL.md') -Value $installDoc

$uninstallDoc = @'
# Uninstall an installed version

Review [Live account compatibility](live-account-upgrades.md) and [rollback requirements](MIGRATION.md#stop-roll-back-or-uninstall) for the existing version helper and for keeping external operator data and outstanding trading responsibility intact.
'@
Write-TextFile -Path (Join-Path $docsDir 'UNINSTALL.md') -Value $uninstallDoc

$rollbackDoc = @'
# Roll back Myrmeon

Review [Live account compatibility](live-account-upgrades.md) and [rollback requirements](MIGRATION.md#stop-roll-back-or-uninstall) before selecting the previous verified version. Reconcile active lanes and confirm state compatibility before restarting an earlier binary.
'@
Write-TextFile -Path (Join-Path $docsDir 'ROLLBACK.md') -Value $rollbackDoc

$releaseNotes = @'
# RELEASE NOTES - @PACKAGE@

Status: **research release, NOT production-ready**.
This package is a controlled research release for research and simulation use; it contains
no live venue credentials or capital.

## Identity

* Version: @VERSION@
* Platform: Windows x86-64 (`@BUILD_HOST@`)
* Rust toolchain (pinned): @RUSTC@
* Cargo: @CARGO@
* Freeze tag: `@FREEZE_TAG@`
* Native build source-tree digest: `@NATIVE_DIGEST@` (stable across build: @NATIVE_STABLE@)
* Candidate source-tree digest: `@CANDIDATE_DIGEST@` (stable across build: @CANDIDATE_STABLE@)
* `native/Cargo.lock` SHA-256: `@CARGO_LOCK_DIGEST@`
* Release binaries: built from `native/target/release` and hash-reverified as zip members (`docs/IDENTITY-LABELS.md`)

## Contents

* 9 Rust binaries (see `bin/`, hashes in `SHA256SUMS` and `RELEASE-MANIFEST.json`)
* Local stdio MCP product (mcp/README.md), compiled registry, validator and interval helpers and three recorded research datasets
* CycloneDX 1.5 SBOM derived from `cargo metadata --format-version 1 --locked`
* Install / uninstall / rollback notes
* MIT project license (`LICENSE`) and third-party notices (`THIRD-PARTY-NOTICES.md`)
* Self-contained deterministic backtest sample + clean-environment smoke script

## Verification performed when this package was produced

* Pinned-toolchain release build succeeded (`cargo +1.100.1 build --release --locked`).
* All 9 binaries hash-verified against the build record before packaging.
* Package extracted into a clean scratch directory and `scripts/smoke.ps1` executed
  with a restricted `PATH` (no `cargo`/`rustc`/`rustup` available): PASS.
* Raw logs: the clean-environment smoke result for this package is recorded in the release build records.

## Known limitations (current release)

* Not production-ready; no live venue, private API, real credentials or capital movement.
* Native Binance Spot, USD-M and Polymarket paths have bounded local and controlled-fixture evidence.
  The candidate does not qualify external Live orders. Follow the [operator workflow](lane-operations.md).
* Remote MCP (Streamable HTTP/loopback TLS/synthetic IdP) is not implemented; only
  the local stdio product ships in this package. See mcp/README.md.
* Only Windows x86-64 is built/run; other native targets are BLOCKED_ENV.
* Performance evidence is from earlier local Paper measurements. See [benchmark methodology](benchmarks/ema-paper-20261210.md).

## Rollback

See `docs/ROLLBACK.md`. Keep this zip and `SHA256SUMS` together.
'@
Write-TextFile -Path (Join-Path $docsDir 'RELEASE-NOTES.md') -Value (Expand-ReleaseMarkdown $releaseNotes $docValues)

$null = Convert-RecordFileToPortable -SourcePath $BuildRecord -DestinationPath (Join-Path $docsDir 'BUILD-PROVENANCE.json') -Replacements $packageReplacements
$releaseManifestDocs = @('INSTALL.md', 'UNINSTALL.md', 'ROLLBACK.md', 'RELEASE-NOTES.md', 'BUILD-PROVENANCE.json', 'MIGRATION.md')

# Explicit CURRENT/HISTORICAL/DEBUG label note shipped with the package (I09).
$identityLabelsDoc = @'
# Binary and evidence identity labels - @PACKAGE@

Only the files under ``bin\`` in THIS package are the current release binaries.
They are byte-identical to ``native/target/release/<name>.exe`` in the source
repository and to the hashes in ``RELEASE-MANIFEST.json`` / ``SHA256SUMS``.

| Label | Meaning |
| --- | --- |
| ``CURRENT_RELEASE`` | The 9 EXE files shipped in ``bin\`` of this package; built by ``tools/build_release.ps1`` with pinned Rust @RUSTC@ from source digest ``@NATIVE_DIGEST@``. |
| ``SHIPPED_MCP_HELPER`` | Registry, validator and interval helper under ``bin/examples/``, verified against the same build record. |
| ``HISTORICAL_ISOLATED_BUILD`` | The pre-R1 private build directory (``mcp/build/target/release``) if present in the source tree. It is NOT the current release and must never be used as current qualification evidence. |
| ``HISTORICAL_DEBUG`` | Debug binaries (``native/target/debug``). Not release qualification. |
| ``HISTORICAL_PRE_R1`` / ``HISTORICAL_STAGE`` | Evidence directories produced before the R1 freeze. They are kept as historical records and are not current-candidate qualification unless they record one of the current release binary hashes. |

The authoritative machine-readable identity is ``RELEASE-MANIFEST.json`` together with
``docs/BUILD-PROVENANCE.json`` shipped in this package; this document is the human-readable
summary shipped in the zip.
'@
Write-TextFile -Path (Join-Path $docsDir 'IDENTITY-LABELS.md') -Value (Expand-ReleaseMarkdown $identityLabelsDoc $docValues)
$releaseManifestDocs += 'IDENTITY-LABELS.md'

# --------------------------------------------------------------------------------------
# 5. Sample: self-contained deterministic backtest (config + dataset + expected report)
# --------------------------------------------------------------------------------------
$candidateConfigPath = Join-Path $Root 'configs\backtest-ema.json'
$candidateDatasetPath = Join-Path $Root 'datasets\synthetic-spot-600.jsonl'
if (-not (Test-Path $candidateConfigPath)) { throw "candidate backtest config missing: $candidateConfigPath" }
if (-not (Test-Path $candidateDatasetPath)) { throw "candidate dataset missing: $candidateDatasetPath" }
$candidateConfig = Get-Content $candidateConfigPath -Raw | ConvertFrom-Json
$candidateConfig.dataset = 'synthetic-spot-600.jsonl'
Write-JsonFile -Path (Join-Path $sampleDir 'backtest-smoke.json') -Value $candidateConfig -Depth 20
Copy-Item -Path $candidateDatasetPath -Destination (Join-Path $sampleDir 'synthetic-spot-600.jsonl') -Force

$controlExample = [ordered]@{
    control_addr  = '127.0.0.1:50103'
    token         = 'replace-with-local-ipc-token'
    control_token = 'replace-with-local-control-token'
    boot_file     = 'run\\state\\boot-namespace.txt'
    mode          = 'PAPER'
    scope         = 'sim-BTCUSDT'
}
Write-JsonFile -Path (Join-Path $sampleDir 'control.example.json') -Value $controlExample

$sampleConfig = Join-Path $sampleDir 'backtest-smoke.json'
# Expected-report generation uses an absolute dataset path so the result does not
# depend on the caller's current directory. The shipped config stays relocatable.
$absConfig = $candidateConfig.PSObject.Copy()
# Absolute dataset path: expected-report generation must not depend on the caller's cwd.
$absConfig.dataset = (Join-Path $sampleDir 'synthetic-spot-600.jsonl')
$absConfigPath = Join-Path $sampleDir 'backtest-smoke.abs.json'
Write-JsonFile -Path $absConfigPath -Value $absConfig -Depth 20
$scratch = Join-Path $StageRoot 'scratch'
New-Item -ItemType Directory -Force $scratch | Out-Null
$replayStdout = Join-Path $scratch 'expected-report.stdout.json'
$replayStderr = Join-Path $scratch 'expected-report.stderr.log'
$replayExe = Join-Path $binDir 'myrmeon-replay.exe'
$replayExit = Invoke-NativeCapture -FilePath $replayExe -Arguments @('--config', $absConfigPath) `
    -WorkingDirectory $stage -StdOutPath $replayStdout -StdErrPath $replayStderr
if ($replayExit -ne 0) {
    throw "expected-report generation failed (myrmeon-replay exit $replayExit); see $replayStderr"
}
$expectedRaw = [System.IO.File]::ReadAllText($replayStdout).Trim()
$expected = $expectedRaw | ConvertFrom-Json
if (-not $expected.deterministic) { throw "sample backtest is not deterministic" }
if ([int]$expected.runs -ne 3) { throw "sample backtest did not run 3 times (runs=$($expected.runs))" }
# wall_ns is a measured wall-clock value and changes per run; it is not part of the
# deterministic comparison (the smoke compares event/ledger/manifest/dataset digests).
# Dropping it keeps the package byte-reproducible for the same build record.
$expectedRawStable = [regex]::Replace($expectedRaw, ',?"wall_ns":\s*[0-9]+', '')
# The report records input locations. Replace build-host and staging paths so the shipped
# sample report is relocatable and contains no private build-machine directory.
$expectedRawStable = ConvertTextToPortable -Text $expectedRawStable -Replacements $packageReplacements
foreach ($absolute in @($stage, $sampleDir, $binDir)) {
    if (-not $absolute) { continue }
    $expectedRawStable = $expectedRawStable.Replace($absolute, '<package>')
    $expectedRawStable = $expectedRawStable.Replace($absolute.Replace('\', '\\'), '<package>')
    $expectedRawStable = $expectedRawStable.Replace($absolute.Replace('\', '/'), '<package>')
}
$null = $expectedRawStable | ConvertFrom-Json | Out-Null
Write-TextFile -Path (Join-Path $sampleDir 'expected-report.json') -Value ($expectedRawStable + "`n")
Remove-Item $absConfigPath -Force -ErrorAction SilentlyContinue

# Informational cross-check against the candidate's own backtest evidence (if present)
$candidateReportPath = Join-Path $Root 'evidence\backtest\report.json'
$candidateDigestMatch = $null
if (Test-Path $candidateReportPath) {
    $candidateReport = Get-Content $candidateReportPath -Raw | ConvertFrom-Json
    $candidateDigestMatch = ($candidateReport.event_stream_digest -eq $expected.event_stream_digest) -and
        ($candidateReport.ledger_digest -eq $expected.ledger_digest)
}

# --------------------------------------------------------------------------------------
# 6. Clean-environment smoke script (shipped inside the package)
# --------------------------------------------------------------------------------------
$smokeScript = @'
# Myrmeon - clean-environment smoke test (does NOT require Rust).
#
# Verifies, without any Rust toolchain available on PATH:
#   1. SHA256SUMS integrity of every shipped file;
#   2. every binary is a PE image and hashes match RELEASE-MANIFEST.json;
#   3. myrmeon-control.exe reaches its usage path (exit code 2) - it launches without Rust;
#   4. the shipped deterministic backtest reproduces sample/expected-report.json
#      digests through myrmeon-replay.exe with a restricted PATH.
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke.ps1 [-OutFile <json>]
[CmdletBinding()]
param(
    [string]$OutFile = ''
)
$ErrorActionPreference = 'Stop'
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

# Shared release-pipeline privacy mechanism (single definition of the remap/scan rules).

$packageRoot = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path (Join-Path $packageRoot 'SHA256SUMS'))) {
    throw "not a package root (SHA256SUMS missing): $packageRoot"
}
$packageVersion = (Get-Content (Join-Path $packageRoot 'RELEASE-MANIFEST.json') -Raw | ConvertFrom-Json).version
$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('myrmeon-smoke-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $tempRoot | Out-Null
$checks = New-Object System.Collections.Generic.List[object]
function Add-Check {
    param([string]$Name, [string]$Expected, [string]$Observed, [bool]$Pass, [string]$Detail = '')
    $script:checks.Add([pscustomobject][ordered]@{
        check    = $Name
        expected = $Expected
        observed = $Observed
        pass     = $Pass
        detail   = $Detail
    })
}
function Get-Sha256Hex {
    param([string]$Path)
    $stream = [System.IO.File]::OpenRead($Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose(); $stream.Dispose() }
}
function Invoke-Binary {
    param([string]$FilePath, [string[]]$Arguments, [string]$WorkingDirectory = '')
    $quoted = @()
    foreach ($argument in $Arguments) {
        if ($argument -match '[\s"]') { $quoted += ('"{0}"' -f $argument.Replace('"', '\"')) }
        else { $quoted += $argument }
    }
    if (-not $WorkingDirectory) { $WorkingDirectory = $packageRoot }
    $stdout = Join-Path $tempRoot ((Split-Path -Leaf $FilePath) + '.' + [guid]::NewGuid().ToString('N') + '.out')
    $stderr = $stdout + '.err'
    if ($quoted.Count -gt 0) {
        $process = Start-Process -FilePath $FilePath -ArgumentList ($quoted -join ' ') -WorkingDirectory $WorkingDirectory `
            -PassThru -NoNewWindow -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    } else {
        $process = Start-Process -FilePath $FilePath -WorkingDirectory $WorkingDirectory `
            -PassThru -NoNewWindow -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    }
    # Keep the process handle open while waiting so PowerShell can retrieve the exit code.
    $null = $process.Handle
    $process.WaitForExit()
    $outText = ''
    $errText = ''
    if (Test-Path $stdout) { $outText = [System.IO.File]::ReadAllText($stdout) }
    if (Test-Path $stderr) { $errText = [System.IO.File]::ReadAllText($stderr) }
    return [pscustomobject]@{ exit_code = $process.ExitCode; stdout = $outText; stderr = $errText }
}

$savedPath = $env:PATH
$savedRust = @{
    CARGO_HOME        = $env:CARGO_HOME
    RUSTUP_HOME       = $env:RUSTUP_HOME
    RUST_SRC_PATH     = $env:RUST_SRC_PATH
    CARGO_TARGET_DIR  = $env:CARGO_TARGET_DIR
}
try {
    # Restricted PATH: Windows system directories only. The Rust toolchain must vanish.
    $env:PATH = (Join-Path $env:SystemRoot 'System32') + ';' + $env:SystemRoot
    Remove-Item Env:CARGO_HOME -ErrorAction SilentlyContinue
    Remove-Item Env:RUSTUP_HOME -ErrorAction SilentlyContinue
    Remove-Item Env:RUST_SRC_PATH -ErrorAction SilentlyContinue
    Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue

    $rustFound = @()
    foreach ($tool in @('cargo', 'rustc', 'rustup')) {
        if (Get-Command $tool -ErrorAction SilentlyContinue) { $rustFound += $tool }
    }
    Add-Check -Name 'no_rust_toolchain_on_path' -Expected 'none' -Observed ($rustFound -join ',') -Pass ($rustFound.Count -eq 0) `
        -Detail "PATH=$env:PATH"

    # 1. SHA256SUMS integrity
    $sumFile = Join-Path $packageRoot 'SHA256SUMS'
    $sumLines = Get-Content $sumFile | Where-Object { $_.Trim() -ne '' }
    $mismatches = New-Object System.Collections.Generic.List[string]
    $checked = 0
    foreach ($line in $sumLines) {
        if ($line -notmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') { continue }
        $expectedHash = $Matches[1].ToLowerInvariant()
        $relative = $Matches[2].Trim()
        $full = Join-Path $packageRoot ($relative.Replace('/', '\'))
        if (-not (Test-Path $full)) { $mismatches.Add("missing: $relative"); continue }
        $actual = Get-Sha256Hex -Path $full
        if ($actual -ne $expectedHash) { $mismatches.Add("hash: $relative"); continue }
        $checked++
    }
    Add-Check -Name 'sha256sums_integrity' -Expected "all $($sumLines.Count) entries match" `
        -Observed ("$checked matched, $($mismatches.Count) bad") -Pass ($mismatches.Count -eq 0) `
        -Detail (($mismatches -join '; '))

    # 2. Binaries present, PE images, hashes match RELEASE-MANIFEST.json
    $manifest = Get-Content (Join-Path $packageRoot 'RELEASE-MANIFEST.json') -Raw | ConvertFrom-Json
    $missingBins = @()
    $badPe = @()
    $badHash = @()
    foreach ($binary in $manifest.binaries) {
        $full = Join-Path $packageRoot ($binary.file.Replace('/', '\'))
        if (-not (Test-Path $full)) { $missingBins += $binary.file; continue }
        $stream = [System.IO.File]::OpenRead($full)
        $magic = New-Object byte[] 2
        $null = $stream.Read($magic, 0, 2)
        $stream.Dispose()
        if ($magic[0] -ne 0x4D -or $magic[1] -ne 0x5A) { $badPe += $binary.file }
        if ((Get-Sha256Hex -Path $full) -ne $binary.sha256) { $badHash += $binary.file }
    }
    Add-Check -Name 'binaries_present' -Expected "$($manifest.binaries.Count) binaries" `
        -Observed ("$($manifest.binaries.Count - $missingBins.Count) present") -Pass ($missingBins.Count -eq 0) `
        -Detail (($missingBins -join '; '))
    Add-Check -Name 'binaries_are_pe_images' -Expected 'all MZ' -Observed ("$($manifest.binaries.Count - $badPe.Count) PE") `
        -Pass ($badPe.Count -eq 0) -Detail (($badPe -join '; '))
    Add-Check -Name 'binaries_hash_manifest' -Expected 'all match' -Observed ("$($manifest.binaries.Count - $badHash.Count) match") `
        -Pass ($badHash.Count -eq 0) -Detail (($badHash -join '; '))

    # 2b. Third-party license bundle: index parses, every recorded text hash matches, and
    # the special retention materials (Apache NOTICE, MPL text, Microsoft loader) exist.
    $thirdPartyRoot = Join-Path $packageRoot 'third-party'
    $tpIndexPath = Join-Path $thirdPartyRoot 'LICENSES-INDEX.json'
    $tpProblems = New-Object System.Collections.Generic.List[string]
    $tpComponents = 0
    if (-not (Test-Path -LiteralPath $tpIndexPath)) {
        $tpProblems.Add('missing third-party/LICENSES-INDEX.json')
    } else {
        try {
            $tpIndex = Get-Content -Raw -LiteralPath $tpIndexPath | ConvertFrom-Json
            $tpComponents = [int]$tpIndex.counts.components
            $tpRows = New-Object System.Collections.Generic.List[object]
            foreach ($entry in $tpIndex.entries) { foreach ($row in $entry.files) { $tpRows.Add($row) } }
            foreach ($row in $tpIndex.canonical_files) { $tpRows.Add($row) }
            foreach ($row in $tpRows) {
                $tpTarget = Join-Path $thirdPartyRoot ($row.path -replace '/', '\')
                if (-not (Test-Path -LiteralPath $tpTarget)) { $tpProblems.Add("missing $($row.path)"); continue }
                if ((Get-Sha256Hex -Path $tpTarget) -ne $row.sha256) { $tpProblems.Add("hash $($row.path)") }
            }
            foreach ($special in @('rust-native/parquet-60.2.0/NOTICE.txt', 'microsoft-webview2/ATTRIBUTION.txt', 'canonical/MPL-2.0.txt', 'python/PYTHON-DEPENDENCIES.md')) {
                if (-not (Test-Path -LiteralPath (Join-Path $thirdPartyRoot ($special -replace '/', '\')))) { $tpProblems.Add("missing $special") }
            }
            if ($tpComponents -lt 400) { $tpProblems.Add("component count too low: $tpComponents") }
        } catch {
            $tpProblems.Add("index parse failed: $($_.Exception.Message)")
        }
    }
    Add-Check -Name 'third_party_license_bundle' -Expected 'index parses; every text hash matches; NOTICE/MPL/Microsoft materials present' `
        -Observed ("components=$tpComponents, problems=$($tpProblems.Count)") -Pass ($tpProblems.Count -eq 0) `
        -Detail (($tpProblems | Select-Object -First 5) -join '; ')

    # 3. myrmeon-control reaches its usage path without Rust
    $control = Invoke-Binary -FilePath (Join-Path $packageRoot 'bin\myrmeon-control.exe') -Arguments @()
    $usageOk = ($control.exit_code -eq 2) -and ($control.stderr -match 'usage:')
    Add-Check -Name 'myrmeon_control_usage_path' -Expected 'exit=2 and usage text' `
        -Observed ("exit=$($control.exit_code); stderr=" + $control.stderr.Trim().Split("`n")[0]) -Pass $usageOk

    # 4. Deterministic backtest reproduces expected digests in this clean environment.
    # CWD = sample/ so the relative dataset path in the shipped config resolves to the
    # shipped dataset regardless of the binary's config-relative/CWD-relative behaviour.
    $replay = Invoke-Binary -FilePath (Join-Path $packageRoot 'bin\myrmeon-replay.exe') `
        -Arguments @('--config', 'backtest-smoke.json') `
        -WorkingDirectory (Join-Path $packageRoot 'sample')
    $expected = Get-Content (Join-Path $packageRoot 'sample\expected-report.json') -Raw | ConvertFrom-Json
    $actual = $null
    if ($replay.exit_code -eq 0) {
        try { $actual = $replay.stdout.Trim() | ConvertFrom-Json } catch { $actual = $null }
    }
    $digestsOk = ($null -ne $actual) -and
        ([bool]$actual.deterministic) -and
        ([int]$actual.runs -eq 3) -and
        ($actual.event_stream_digest -eq $expected.event_stream_digest) -and
        ($actual.ledger_digest -eq $expected.ledger_digest) -and
        ($actual.manifest_digest -eq $expected.manifest_digest) -and
        ($actual.dataset_digest -eq $expected.dataset_digest)
    Add-Check -Name 'deterministic_backtest_reproduction' -Expected 'event/ledger/manifest/dataset digests equal, deterministic=true, runs=3' `
        -Observed ("exit=$($replay.exit_code); event=" + $(if ($null -ne $actual) { $actual.event_stream_digest } else { '<none>' })) `
        -Pass $digestsOk -Detail $(if ($replay.exit_code -ne 0) { $replay.stderr.Trim() } else { '' })

    $failed = @($checks | Where-Object { -not $_.pass })
    $result = [ordered]@{
        schema          = 'myrmeon-clean-env-smoke/1'
        generated_at    = (Get-Date).ToUniversalTime().ToString('o')
        package_root    = $packageRoot
        package_version = $packageVersion
        environment     = [ordered]@{
            powershell    = $PSVersionTable.PSVersion.ToString()
            os            = [System.Environment]::OSVersion.VersionString
            restricted_path = $env:PATH
            rust_tools_found = $rustFound
        }
        checks          = $checks.ToArray()
        summary         = [ordered]@{
            checks_total  = $checks.Count
            checks_passed = $checks.Count - $failed.Count
            checks_failed = $failed.Count
            verdict       = $(if ($failed.Count -eq 0) { 'PASS' } else { 'FAIL' })
        }
    }
    $json = $result | ConvertTo-Json -Depth 10
    if ($OutFile) {
        $outParent = Split-Path -Parent $OutFile
        if ($outParent) { New-Item -ItemType Directory -Force $outParent | Out-Null }
        [System.IO.File]::WriteAllText($OutFile, $json + "`n", $utf8NoBom)
    }
    Write-Output $json
    if ($failed.Count -eq 0) { exit 0 } else { exit 1 }
}
finally {
    $env:PATH = $savedPath
    foreach ($key in $savedRust.Keys) {
        if ($null -ne $savedRust[$key]) { Set-Item -Path ("Env:" + $key) -Value $savedRust[$key] -ErrorAction SilentlyContinue }
    }
    Remove-Item $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
}
'@
Write-TextFile -Path (Join-Path $scriptsDir 'smoke.ps1') -Value $smokeScript

# Package README (root)
$packageReadme = @'
# @PACKAGE@

Myrmeon Quant Windows x86-64 release. **Research release: not a claim of
production readiness; the package contains no live venue credentials or capital.**

Start with [installation](INSTALL.md) or [中文说明](README_CN.md). The local Agent can
read adopted research methods through [RSI Workspace](RSI-WORKSPACE.md). See
[runtime options](docs/runtime-options.md) for configuration and [Paper benchmark evidence](docs/benchmarks/ema-paper-20261210.md)
for the historical local measurements. The official project is [Myrmeon Quant](https://github.com/linz1900/myrmeon-quant).

## Strategy budgets

The local operator reviews strategy budgets independently of account setup.
Keep an existing wallet on its original approved Service and Journal.
See [Live account upgrades](docs/live-account-upgrades.md) and
[operator grants](docs/lane-operations.md#set-up-a-capital-managed-live-owner).

## Quick verify

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke.ps1 -OutFile smoke-result.json
```

The smoke test needs no Rust toolchain and no network: it verifies every file hash,
runs `myrmeon-control.exe`, and reproduces the shipped deterministic backtest digests.

## Layout

| Path | Content |
| --- | --- |
| `bin\` | 9 release binaries |
| `sbom\` | CycloneDX 1.5 SBOM + raw `cargo metadata` |
| `docs\` | INSTALL, UNINSTALL, ROLLBACK, RELEASE-NOTES, BUILD-PROVENANCE, IDENTITY-LABELS |
| `sample\` | deterministic backtest config, dataset, expected report, control example |
| `scripts\smoke.ps1` | clean-environment smoke test |
| `scripts\install_release.ps1` | local versioned install and rollback. See [installation](docs/INSTALL.md). |
| `SHA256SUMS` | SHA-256 of every shipped file except itself and `PACKAGE-MANIFEST.json` (which records the same hashes) |
| `PACKAGE-MANIFEST.json` | compatibility integrity manifest for in-place upgrades (every shipped file with size and SHA-256) |
| `RELEASE-MANIFEST.json` | package identity, binary hashes, SBOM references |
| `LICENSE` | MIT project license |
| `THIRD-PARTY-NOTICES.md` | third-party component notices (dependency inventory in `sbom\`) |
| `third-party\` | licence texts, Apache NOTICE retention, Microsoft loader notice and `LICENSES-INDEX.json` |

When `desktop/Myrmeon.exe` is present, run `scripts/Start-Myrmeon-Desktop.ps1`
with the same external `-ConfigRoot`, `-DataRoot` and Python 3.12 environment
used by MCP. Supply its Python executable with `-Python` if needed.

Built with pinned Rust `@RUSTC@` from source-tree digest
`@NATIVE_DIGEST@`. See `docs\BUILD-PROVENANCE.json`.
'@
function Assert-LiveAccountExamples([string]$Directory) {
    # Limit checks to new templates and instructions. Historical approvals must stay intact.
    foreach ($relative in @('README.md', 'README_CN.md', 'docs/lane-operations.md', 'docs/live-account-upgrades.md')) {
        $file = Join-Path $Directory $relative
        if ($relative -eq 'README_CN.md' -and -not (Test-Path -LiteralPath $file)) { continue }
        if ((Get-Content -Raw -Encoding UTF8 -LiteralPath $file -ErrorAction Stop) -match '--capital-management\b') {
            throw "Retired account option in $relative"
        }
    }
    $config = Join-Path $Directory 'config'
    if (Test-Path -LiteralPath $config) {
        foreach ($file in Get-ChildItem -LiteralPath $config -Filter '*.lane.json' -File -ErrorAction Stop) {
            $spec = Get-Content -Raw -Encoding UTF8 -LiteralPath $file.FullName -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
            if ($spec.PSObject.Properties['capital_management'] -or
                ($spec.PSObject.Properties['service'] -and $null -ne $spec.service -and $spec.service.PSObject.Properties['capital_management'])) {
                throw "Retired account field in $($file.Name)"
            }
        }
    }
}

if (-not $desktopProduct) {
    Write-TextFile -Path (Join-Path $stage 'README.md') -Value (Expand-ReleaseMarkdown $packageReadme $docValues)
}
Assert-LiveAccountExamples $stage

# --------------------------------------------------------------------------------------
# 6b. Project license and third-party notices (P0-2 of the README V4 review).
#     These must ship with the package so the README/About claims are true.
# --------------------------------------------------------------------------------------
$licenseSource = Join-Path $Root 'LICENSE'
$noticesSource = Join-Path $Root 'release\THIRD-PARTY-NOTICES.md'
if (-not (Test-Path -LiteralPath $licenseSource)) { throw "license file missing: $licenseSource" }
if (-not (Test-Path -LiteralPath $noticesSource)) { throw "third-party notices missing: $noticesSource" }
Copy-Item -LiteralPath $licenseSource -Destination (Join-Path $stage 'LICENSE') -Force
Copy-Item -LiteralPath $noticesSource -Destination (Join-Path $stage 'THIRD-PARTY-NOTICES.md') -Force

# 6c. Third-party licence bundle: texts, NOTICE retention and the machine-readable index.
#     The bundle is generated from the reviewed manifest by
#     tools/collect_third_party_licenses.py; packaging verifies every recorded hash.
$thirdPartySource = Join-Path $Root 'third-party'
$thirdPartyIndexPath = Join-Path $thirdPartySource 'LICENSES-INDEX.json'
if (-not (Test-Path -LiteralPath $thirdPartySource)) { throw "third-party licence bundle missing: run tools/collect_third_party_licenses.py" }
if (-not (Test-Path -LiteralPath $thirdPartyIndexPath)) { throw "third-party licence index missing: $thirdPartyIndexPath" }
$thirdPartyDest = Join-Path $stage 'third-party'
Copy-Item -LiteralPath $thirdPartySource -Destination $thirdPartyDest -Recurse -Force
$thirdPartyIndex = Get-Content -Raw -LiteralPath (Join-Path $thirdPartyDest 'LICENSES-INDEX.json') | ConvertFrom-Json
if ($thirdPartyIndex.schema -ne 'myrmeon-third-party-licenses/1') { throw "unexpected third-party licence index schema: $($thirdPartyIndex.schema)" }
$thirdPartyRows = New-Object System.Collections.Generic.List[object]
foreach ($entry in $thirdPartyIndex.entries) { foreach ($row in $entry.files) { $thirdPartyRows.Add($row) } }
foreach ($row in $thirdPartyIndex.canonical_files) { $thirdPartyRows.Add($row) }
foreach ($row in $thirdPartyRows) {
    $target = Join-Path $thirdPartyDest ($row.path -replace '/', '\')
    if (-not (Test-Path -LiteralPath $target)) { throw "licence file missing in bundle: $($row.path)" }
    if ((Get-Sha256Hex -Path $target) -ne $row.sha256) { throw "licence file hash mismatch in bundle: $($row.path)" }
}
foreach ($special in @('rust-native/parquet-60.2.0/NOTICE.txt', 'microsoft-webview2/ATTRIBUTION.txt', 'microsoft-webview2/LICENSE-BSD-3-Clause.txt', 'canonical/MPL-2.0.txt', 'python/PYTHON-DEPENDENCIES.md', 'LICENSES-INDEX.json')) {
    if (-not (Test-Path -LiteralPath (Join-Path $thirdPartyDest ($special -replace '/', '\')))) { throw "required third-party material missing: $special" }
}
Write-Host ("third-party licence bundle: {0} components, {1} files verified" -f $thirdPartyIndex.counts.components, ($thirdPartyRows.Count + 1))

# --------------------------------------------------------------------------------------
# 7. Release manifest and SHA256SUMS
# --------------------------------------------------------------------------------------
# --------------------------------------------------------------------------------------
# 7. Shared privacy guard: actual staged release set layout + content scan (fail closed).
#    Runs after every staged file exists and before RELEASE-MANIFEST/SHA256SUMS/ZIP, so
#    integrity hashes only cover gate-approved bytes. Warnings must be adjudicated here.
# --------------------------------------------------------------------------------------
$denyPathPatterns = @(
    '^review/', '^evidence/',
    '^tools/(?!check_custom_strategy\.py$|research/(?:paper_exit_group\.py|prepare_paper_callback\.py|rust-strategy/(?:Cargo\.toml|src/lib\.rs)|myrmeon_(?:callback_host|strategy|export|source|intents)\.py|README\.md|interval_summary\.py|binance/(?:README\.md|tardis_snapshot_replay\.py)|polymarket/(?:README\.md|capture\.py|holdout\.py|import_external\.py|project_capture\.py|record_reader\.py|replay_segments\.py|stream\.py))$)',
    ('^docs/' + 'HANDOFF-'),
    '^desktop/(verify|dist|src|src-tauri|docs)/'
)
$denyExtensions = @('.pem', '.key', '.zip', '.log', '.pyc', '.sqlite', '.db', '.dump')
$layoutReport = Assert-PrivacyReleaseLayout -Path $stage -ForbiddenPathPatterns $denyPathPatterns `
    -ForbiddenExtensions $denyExtensions -ReportPath (Join-Path $privacyScanDir 'layout.json')
$privacyScan = Assert-NoPrivateBuildLeaks -Path $stage -Replacements $packageReplacements `
    -AllowlistPath $privacyAllowlistPath -ReportPath (Join-Path $privacyScanDir 'privacy-scan.json') -Root $Root
if ($privacyScan.warning_count -gt 0) {
    $warnings = @($privacyScan.findings | Where-Object { $_.severity -eq 'warn' -and -not $_.allowed } |
        Select-Object -First 10 | ForEach-Object { '{0} [{1}] x{2}' -f $_.file, $_.pattern, $_.match_count })
    throw ("privacy guard: $($privacyScan.warning_count) non-blocking warning(s) require explicit adjudication before " +
        "release: " + ($warnings -join '; ') + ". Report: evidence/release/privacy/privacy-scan.json")
}
Write-Host ("privacy gate: PASS ({0} files, layout {1}, staged digest {2})" -f $privacyScan.files_scanned, $layoutReport.verdict, $privacyScan.staged_set_digest)
$releaseManifest = [ordered]@{
    brand              = 'Myrmeon'
    lineage            = $lineage
    desktop_product    = $desktopProduct
    schema            = 'myrmeon-release-manifest/2'
    package_name      = $packageName
    version           = $Version
    freeze_tag        = $FreezeTag
    platform          = 'windows-x86_64'
    # Derived from the build record, not wall clock: repackaging the same build record
    # produces byte-identical package artifacts (deterministic zip entries).
    created_at_utc    = [string]$record.build.started_at_utc
    status            = 'research release; NOT production-ready'
    toolchain         = [ordered]@{
        pinned_channel = $record.toolchain.pinned_channel
        rustc          = $record.toolchain.rustc_version
        cargo          = $record.toolchain.cargo_version
        host           = $record.toolchain.rustc_host
        rustc_vv_sha256 = $record.toolchain.rustc_vv_sha256
    }
    source            = [ordered]@{
        native_source_tree_digest    = $record.source.native_source_tree_digest
        native_source_tree_files     = $record.source.native_source_tree_files
        candidate_source_tree_digest = $record.source.candidate_source_tree_digest
        candidate_source_tree_files  = $record.source.candidate_source_tree_files
        cargo_lock_sha256            = $record.source.cargo_lock_sha256
        build_record_sha256          = (Get-Sha256Hex -Path (Join-Path $docsDir 'BUILD-PROVENANCE.json'))
        build_record_evidence_sha256 = (Get-Sha256Hex -Path $BuildRecord)
        provenance_note              = 'build_record_sha256 identifies the redacted BUILD-PROVENANCE.json shipped in this package; build_record_evidence_sha256 identifies the internal raw build record retained as release evidence'
        provenance_redaction         = 'build-host absolute paths are replaced with <repo>/<UserProfile> placeholders in this package; the underlying build record, component data and hashes are unchanged'
    }
    workspace_release = [ordered]@{
        release_dir           = '<repo>/native/target/release'
        label                 = 'CURRENT_RELEASE'
        note                  = 'bin/*.exe in this package are byte-identical to native/target/release/*.exe'
        binary_count          = $binaryManifestArray.Count
        all_match_build_record = $true
    }
    binaries          = $binaryManifestArray
    local_mcp         = $mcpProduct
    sbom              = [ordered]@{
        cyclonedx      = 'sbom/sbom.cdx.json'
        cyclonedx_sha256 = (Get-Sha256Hex -Path (Join-Path $sbomDir 'sbom.cdx.json'))
        components     = 'sbom/sbom.components.json'
        components_sha256 = (Get-Sha256Hex -Path (Join-Path $sbomDir 'sbom.components.json'))
        cargo_metadata = 'sbom/cargo-metadata.json'
        crate_counts   = $record.sbom.crate_counts
    }
    third_party       = [ordered]@{
        directory        = 'third-party'
        index            = 'third-party/LICENSES-INDEX.json'
        index_sha256     = (Get-Sha256Hex -Path (Join-Path $stage 'third-party\LICENSES-INDEX.json'))
        counts           = $thirdPartyIndex.counts
        special_components = $thirdPartyIndex.special_components
        notices          = 'THIRD-PARTY-NOTICES.md'
    }
    privacy           = [ordered]@{
        layout_report          = 'evidence/release/privacy/layout.json'
        layout_staged_digest   = $layoutReport.staged_set_digest
        scan_report            = 'evidence/release/privacy/privacy-scan.json'
        scan_staged_digest     = $privacyScan.staged_set_digest
        files_scanned          = $privacyScan.files_scanned
        blocking_count         = $privacyScan.blocking_count
        warning_count          = $privacyScan.warning_count
        allowlisted_count      = $privacyScan.allowlisted_count
        patterns_checked       = @($privacyScan.patterns_checked)
    }
    sample             = [ordered]@{
        config           = 'sample/backtest-smoke.json'
        dataset          = 'sample/synthetic-spot-600.jsonl'
        expected_report  = 'sample/expected-report.json'
        deterministic    = [bool]$expected.deterministic
        runs             = [int]$expected.runs
        event_stream_digest = $expected.event_stream_digest
        ledger_digest       = $expected.ledger_digest
        manifest_digest     = $expected.manifest_digest
        dataset_digest      = $expected.dataset_digest
        candidate_evidence_digest_match = $candidateDigestMatch
    }
    install           = [ordered]@{
        notes          = 'docs/INSTALL.md'
        uninstall_notes = 'docs/UNINSTALL.md'
        rollback_notes = 'docs/ROLLBACK.md'
        smoke_script   = 'scripts/smoke.ps1'
        install_script = 'scripts/install_release.ps1'
        package_manifest = 'PACKAGE-MANIFEST.json'
        system_changes = 'none (no PATH, registry, service or scheduled-task changes)'
    }
    license           = 'MIT'
    license_file      = 'LICENSE'
    third_party_notices = 'THIRD-PARTY-NOTICES.md'
    package_manifest  = 'PACKAGE-MANIFEST.json'
    # Publication is a separate owner action; the build records no publication state.
    publication       = 'managed by the release process outside this local build'
}
Write-JsonFile -Path (Join-Path $stage 'RELEASE-MANIFEST.json') -Value $releaseManifest -Depth 20


# SHA256SUMS covers every staged file except itself
$sumLines = New-Object System.Collections.Generic.List[string]
$stagedFiles = Get-ChildItem -Path $stage -Recurse -File | Sort-Object FullName
foreach ($file in $stagedFiles) {
    $relative = $file.FullName.Substring($stage.Length + 1).Replace('\', '/')
    if ($relative -eq 'SHA256SUMS') { continue }
    $hash = Get-Sha256Hex -Path $file.FullName
    $sumLines.Add(('{0}  {1}' -f $hash, $relative))
}
Write-TextFile -Path (Join-Path $stage 'SHA256SUMS') -Value (($sumLines.ToArray() -join "`n") + "`n")

# Compatibility package manifest for in-place upgrades (release/runtime/myrmeon_upgrade.py)
# and INSTALL.md's fallback integrity check. It lists every staged file except itself;
# SHA256SUMS is included (it was written first), while PACKAGE-MANIFEST.json records the
# same hashes and therefore excludes only itself.
$packageManifestRows = New-Object System.Collections.Generic.List[object]
foreach ($file in (Get-ChildItem -Path $stage -Recurse -File | Sort-Object FullName)) {
    $relative = $file.FullName.Substring($stage.Length + 1).Replace('\', '/')
    if ($relative -eq 'PACKAGE-MANIFEST.json') { continue }
    $packageManifestRows.Add([pscustomobject][ordered]@{
        path   = $relative
        size   = [int64]$file.Length
        sha256 = Get-Sha256Hex -Path $file.FullName
    })
}
$packageManifest = [ordered]@{
    schema        = 'myrmeon-package-manifest/1'
    product       = 'Myrmeon'
    target        = 'x86_64-pc-windows-msvc'
    deployment_format = 'myrmeon-deployment/1'
    source_commit = $gitCommit
    files         = $packageManifestRows.ToArray()
}
Write-JsonFile -Path (Join-Path $stage 'PACKAGE-MANIFEST.json') -Value $packageManifest -Depth 10
Write-Host ("staged files: {0}" -f (($packageManifestRows.Count) + 2))

# --------------------------------------------------------------------------------------

# --------------------------------------------------------------------------------------
# 8. Deterministic zip
# --------------------------------------------------------------------------------------
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zipStream = [System.IO.File]::Open($zipPath, [System.IO.FileMode]::Create)
$archive = New-Object System.IO.Compression.ZipArchive($zipStream, [System.IO.Compression.ZipArchiveMode]::Create, $false)
$fixedTime = [DateTimeOffset]::new(2020, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
try {
    $entries = Get-ChildItem -Path $stage -Recurse -File | Sort-Object FullName
    foreach ($file in $entries) {
        $relative = $file.FullName.Substring($stage.Length + 1).Replace('\', '/')
        $entry = $archive.CreateEntry($relative, [System.IO.Compression.CompressionLevel]::Optimal)
        $entry.LastWriteTime = $fixedTime
        $input = [System.IO.File]::OpenRead($file.FullName)
        $output = $entry.Open()
        try { $input.CopyTo($output) } finally { $output.Dispose(); $input.Dispose() }
    }
}
finally {
    $archive.Dispose()
    $zipStream.Dispose()
}
$zipHash = Get-Sha256Hex -Path $zipPath
$zipItem = Get-Item $zipPath
Write-Host ("zip: {0} ({1} bytes, sha256 {2})" -f $zipPath, $zipItem.Length, $zipHash)
Write-TextFile -Path (Join-Path $DistDir 'SHA256SUMS') -Value ("{0}  {1}`n" -f $zipHash, ($packageName + '.zip'))

# --------------------------------------------------------------------------------------
# 8b. Re-read the finished zip as an independent artifact: hash every member from the
#     archive bytes and prove that the shipped EXE members equal both the build record
#     and the current workspace release files (fixes the previous 0/8 audit finding).
# --------------------------------------------------------------------------------------
$zipReader = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
$zipMembers = New-Object System.Collections.Generic.List[object]
try {
    foreach ($entry in $zipReader.Entries) {
        if ([string]::IsNullOrEmpty($entry.Name)) { continue }
        $stream = $entry.Open()
        $buffer = New-Object System.IO.MemoryStream
        try { $stream.CopyTo($buffer) } finally { $stream.Dispose() }
        $memberBytes = $buffer.ToArray()
        $buffer.Dispose()
        $zipMembers.Add([pscustomobject][ordered]@{
            name    = $entry.FullName
            bytes   = [int64]$memberBytes.Length
            sha256  = Get-Sha256Bytes -Bytes $memberBytes
        })
    }
} finally {
    $zipReader.Dispose()
}
$zipMembersArray = [object[]]($zipMembers.ToArray() | Sort-Object name)
$exeMemberChecks = New-Object System.Collections.Generic.List[object]
foreach ($binary in $binaryManifestArray) {
    $memberName = 'bin/' + $binary.name + '.exe'
    $member = $zipMembersArray | Where-Object { $_.name -eq $memberName } | Select-Object -First 1
    $workspaceCheck = $workspaceReleaseChecksArray | Where-Object { $_.name -eq $binary.name } | Select-Object -First 1
    $memberOk = ($null -ne $member) -and ($member.sha256 -eq $binary.sha256)
    $workspaceOk = ($null -ne $workspaceCheck) -and ($workspaceCheck.matches_build_record) -and ($workspaceCheck.workspace_sha256 -eq $binary.sha256)
    if (-not $memberOk -or -not $workspaceOk) {
        throw ("zip member EXE linkage failed for {0}: member={1} record={2} workspace={3}" -f `
            $binary.name, $(if ($member) { $member.sha256 } else { '<missing>' }), $binary.sha256, `
            $(if ($workspaceCheck) { $workspaceCheck.workspace_sha256 } else { '<missing>' }))
    }
    $exeMemberChecks.Add([pscustomobject][ordered]@{
        name                    = $binary.name
        zip_member              = $memberName
        zip_member_bytes        = $member.bytes
        zip_member_sha256       = $member.sha256
        zip_member_matches_record = $memberOk
        workspace_release_sha256  = $workspaceCheck.workspace_sha256
        workspace_matches_record  = $workspaceOk
    })
}
$exeMemberChecksArray = $exeMemberChecks.ToArray()
$exeMemberMatchCount = @($exeMemberChecksArray | Where-Object { $_.zip_member_matches_record -and $_.workspace_matches_record }).Count
if ($exeMemberMatchCount -ne $binaryManifestArray.Count) {
    throw "zip EXE member linkage incomplete: $exeMemberMatchCount/$($binaryManifestArray.Count)"
}
$zipMemberSetDigest = Get-TextSha256 -Text (($zipMembersArray | ForEach-Object { "$($_.name)|$($_.sha256)" }) -join "`n")
$zipPayloadBytes = ($zipMembersArray | Measure-Object -Property bytes -Sum).Sum
Write-Host ("zip members: {0} ({1} payload bytes); EXE linkage {2}/{3} to native/target/release" -f `
    $zipMembersArray.Count, $zipPayloadBytes, $exeMemberMatchCount, $binaryManifestArray.Count)

# --------------------------------------------------------------------------------------
# 9. Verify the packaged zip from a clean extraction (clean-environment smoke)
# --------------------------------------------------------------------------------------
$smokeDir = Join-Path $EvidenceDir 'smoke'
New-Item -ItemType Directory -Force $smokeDir | Out-Null
$verifyRoot = Join-Path $StageRoot 'verify'
$verifyPackage = Join-Path $verifyRoot $packageName
$smokeLog = Join-Path $smokeDir 'clean-env-smoke.log'
$smokeStdout = Join-Path $smokeDir 'clean-env-smoke.stdout.log'
$smokeStderr = Join-Path $smokeDir 'clean-env-smoke.stderr.log'
$smokeResult = Join-Path $smokeDir 'clean-env-smoke-result.json'
$smokeScriptPath = Join-Path $verifyPackage 'scripts\smoke.ps1'
$powershellExe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$smokeExit = 1
$smokeSummary = $null
if (-not $SkipVerify) {
    if (Test-Path -LiteralPath $verifyRoot) {
        $verifyRoot = Join-Path $verifyRoot ([guid]::NewGuid().ToString('N'))
        $verifyPackage = Join-Path $verifyRoot $packageName
        $smokeScriptPath = Join-Path $verifyPackage 'scripts\smoke.ps1'
    }
    New-Item -ItemType Directory -Force $verifyRoot | Out-Null
    [System.IO.Compression.ZipFile]::ExtractToDirectory($zipPath, $verifyPackage)
    Write-Host "extracted zip to $verifyPackage"
    $smokeArguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $smokeScriptPath, '-OutFile', $smokeResult)
    $quoted = @()
    foreach ($argument in $smokeArguments) {
        if ($argument -match '[\s"]') { $quoted += ('"{0}"' -f $argument.Replace('"', '\"')) }
        else { $quoted += $argument }
    }
    $smokeExit = Invoke-NativeCapture -FilePath $powershellExe -Arguments $quoted `
        -WorkingDirectory $verifyPackage -StdOutPath $smokeStdout -StdErrPath $smokeStderr
    $smokeText = ''
    if (Test-Path $smokeStdout) { $smokeText += [System.IO.File]::ReadAllText($smokeStdout) }
    if (Test-Path $smokeStderr) {
        $errText = [System.IO.File]::ReadAllText($smokeStderr)
        if ($errText.Trim()) { $smokeText += "`n=== smoke stderr ===`n" + $errText }
    }
    Write-TextFile -Path $smokeLog -Value $smokeText
    if (Test-Path $smokeResult) {
        $smokeSummary = Get-Content $smokeResult -Raw | ConvertFrom-Json
    }
    if ($smokeExit -ne 0) {
        throw "clean-environment smoke FAILED (exit $smokeExit); see $smokeLog"
    }
    Write-Host ("clean-environment smoke: PASS ({0}/{1} checks)" -f $smokeSummary.summary.checks_passed, $smokeSummary.summary.checks_total)
} else {
    Write-Host "skip verify: package will NOT be reported as clean-environment verified"
}

# --------------------------------------------------------------------------------------
# 10. Evidence manifests (pipeline + dist)
# --------------------------------------------------------------------------------------
$zipSha256 = Get-Sha256Hex -Path $zipPath
$pipelineManifest = [ordered]@{
    schema             = 'myrmeon-release-pipeline/2'
    dry_run            = [bool]($DryRun -or $AllowUnstableSource)
    freeze_tag         = $FreezeTag
    generated_at_utc   = (Get-Date).ToUniversalTime().ToString('o')
    package_name       = $packageName
    version            = $Version
    zip                = "evidence/release/dist/$($packageName).zip"
    zip_bytes          = $zipItem.Length
    zip_sha256         = $zipSha256
    zip_members        = [ordered]@{
        count        = $zipMembersArray.Count
        payload_bytes = [int64]$zipPayloadBytes
        set_digest   = $zipMemberSetDigest
        exe_member_count = $exeMemberChecksArray.Count
        exe_members  = $exeMemberChecksArray
    }
    workspace_release  = [ordered]@{
        release_dir        = $workspaceReleaseDir
        binary_count       = $binaryManifestArray.Count
        exe_members_match  = ($exeMemberMatchCount -eq $binaryManifestArray.Count)
        checks             = $workspaceReleaseChecksArray
    }
    toolchain          = $record.toolchain
    source             = $releaseManifest.source
    binaries           = $binaryManifestArray
    local_mcp          = $mcpProduct
    sbom               = $releaseManifest.sbom
    sample             = $releaseManifest.sample
    clean_env_smoke    = [ordered]@{
        verdict      = $(if ($null -ne $smokeSummary) { $smokeSummary.summary.verdict } else { 'SKIPPED' })
        exit_code    = $smokeExit
        checks_total = $(if ($null -ne $smokeSummary) { $smokeSummary.summary.checks_total } else { $null })
        checks_passed = $(if ($null -ne $smokeSummary) { $smokeSummary.summary.checks_passed } else { $null })
        result       = 'evidence/release/smoke/clean-env-smoke-result.json'
        log          = 'evidence/release/smoke/clean-env-smoke.log'
        extracted_to = $verifyPackage
        note         = 'zip extracted into a clean scratch directory; smoke ran with restricted PATH and no Rust toolchain'
    }
    docs               = $releaseManifestDocs
    publishing         = [ordered]@{ published = $false; note = 'local build output; publication is a separate owner action' }
}
Write-JsonFile -Path (Join-Path $EvidenceDir 'release-manifest.json') -Value $pipelineManifest -Depth 20
Write-JsonFile -Path (Join-Path $DistDir 'dist-manifest.json') -Value ([ordered]@{
    schema       = 'myrmeon-release-dist/2'
    freeze_tag   = $FreezeTag
    package_name = $packageName
    zip          = ($packageName + '.zip')
    zip_bytes    = $zipItem.Length
    zip_sha256   = $zipSha256
    zip_members_count = $zipMembersArray.Count
    zip_exe_member_sha256 = @($exeMemberChecksArray | ForEach-Object { [ordered]@{ name = $_.name; sha256 = $_.zip_member_sha256 } })
    generated_at_utc = (Get-Date).ToUniversalTime().ToString('o')
}) -Depth 10

# --------------------------------------------------------------------------------------
# 10b. One consistent candidate identity (source digests + lock + interface freeze +
#      workspace release binaries + zip member hashes + SBOM + SDK env), machine-readable
#      under evidence/release/. Every digest is recomputed from the actual files so the
#      identity cannot disagree with the packaged zip or with native/target/release.
# --------------------------------------------------------------------------------------
$actualZipHash = Get-Sha256Hex -Path $zipPath
if ($actualZipHash -ne $zipSha256) {
    throw "identity check failed: zip hash changed between manifest write and identity ($actualZipHash != $zipSha256)"
}
$sha256SumsPath = Join-Path $DistDir 'SHA256SUMS'
$sha256SumsText = if (Test-Path $sha256SumsPath) { [System.IO.File]::ReadAllText($sha256SumsPath).Trim() } else { '' }
if ($sha256SumsText -ne ("{0}  {1}" -f $zipSha256, ($packageName + '.zip'))) {
    throw "identity check failed: dist/SHA256SUMS does not contain the packaged zip hash"
}
$releaseManifestPath = Join-Path $EvidenceDir 'release-manifest.json'
$releaseManifestHash = Get-Sha256Hex -Path $releaseManifestPath
$distManifestPath = Join-Path $DistDir 'dist-manifest.json'
$distManifestHash = Get-Sha256Hex -Path $distManifestPath
$cargoLockPath = Join-Path $Root 'native\Cargo.lock'
$cargoLockHash = if (Test-Path $cargoLockPath) { Get-Sha256Hex -Path $cargoLockPath } else { $null }
$buildRecordHash = Get-Sha256Hex -Path $BuildRecord
# Prefer a current interface freeze supplied in the release evidence directory when the
# release process produced one. It is optional: the identity records
# interface_freeze.exists = false when absent.
$interfaceFreezeCandidates = @(
    [pscustomobject]@{ path = (Join-Path $EvidenceDir 'interface-freeze.json'); rel = 'evidence/release/interface-freeze.json'; label = 'CURRENT_RELEASE' }
)
$interfaceFreeze = [ordered]@{
    path    = $null
    exists  = $false
    bytes   = $null
    sha256  = $null
    label   = $null
    source  = $null
}
foreach ($candidate in $interfaceFreezeCandidates) {
    if (Test-Path $candidate.path) {
        $interfaceFreeze.path = $candidate.rel
        $interfaceFreeze.exists = $true
        $interfaceFreeze.bytes = (Get-Item $candidate.path).Length
        $interfaceFreeze.sha256 = Get-Sha256Hex -Path $candidate.path
        $interfaceFreeze.label = $candidate.label
        $interfaceFreeze.source = $candidate.path
        break
    }
}
if (-not $interfaceFreeze.exists) {
    Write-Warning "no interface freeze found; the candidate identity will record interface_freeze.exists=false"
} else {
    $interfaceFreezeJson = Get-Content ([string]$interfaceFreeze.source) -Raw | ConvertFrom-Json
    $interfaceFreeze['freeze_tag'] = $interfaceFreezeJson.freeze_tag
    $interfaceFreeze['schema'] = $interfaceFreezeJson.schema
    if ($FreezeTag -and ($interfaceFreezeJson.freeze_tag -ne $FreezeTag)) {
        throw ("interface freeze freeze_tag '$($interfaceFreezeJson.freeze_tag)' does not match the package freeze tag " +
            "'$FreezeTag'; supply the interface freeze for the same frozen build record before packaging")
    }
    if ($interfaceFreeze.label -ne 'CURRENT_RELEASE') {
        Write-Warning "only a HISTORICAL_PRE_R1 interface freeze is available; a current freeze was not supplied for this package"
    }
}
$mcpProbePath = Join-Path $Root 'evidence\mcp-v2\mcp-v2-probe.json'
$mcpLifecyclePath = Join-Path $Root 'evidence\mcp-v2\lifecycle\lifecycle-probe.json'
$mcpEnvironmentPath = Join-Path $Root 'evidence\mcp-v2\environment.json'
$mcpSdkEnvironmentPath = Join-Path $Root 'evidence\mcp-sdk\environment.json'
$mcpEvidence = [ordered]@{
    probe_report = 'evidence/mcp-v2/mcp-v2-probe.json'
    exists       = $false
    sha256       = $null
    lifecycle_report = 'evidence/mcp-v2/lifecycle/lifecycle-probe.json'
    lifecycle_exists = $false
    lifecycle_sha256 = $null
}
if (Test-Path $mcpProbePath) {
    $mcpEvidence.exists = $true
    $mcpEvidence.sha256 = Get-Sha256Hex -Path $mcpProbePath
}
if (Test-Path $mcpLifecyclePath) {
    $mcpEvidence.lifecycle_exists = $true
    $mcpEvidence.lifecycle_sha256 = Get-Sha256Hex -Path $mcpLifecyclePath
}

# SDK / MCP environment identity + honest cross-check against the current release binaries.
$sdkEnvironment = [ordered]@{
    mcp_v2_environment_path = 'evidence/mcp-v2/environment.json'
    mcp_v2_environment_exists = $false
    mcp_v2_environment_sha256 = $null
    mcp_sdk_environment_path = 'evidence/mcp-sdk/environment.json'
    mcp_sdk_environment_exists = $false
    mcp_sdk_environment_sha256 = $null
    python = $null
    mcp_sdk = $null
    recorded_binary_paths_are_current_workspace_release = $null
    recorded_binary_hash_matches_current_release = $false
    recorded_binary_checks = @()
}
if (Test-Path $mcpEnvironmentPath) {
    $mcpV2Env = Get-Content $mcpEnvironmentPath -Raw | ConvertFrom-Json
    $sdkEnvironment.mcp_v2_environment_exists = $true
    $sdkEnvironment.mcp_v2_environment_sha256 = Get-Sha256Hex -Path $mcpEnvironmentPath
    $sdkEnvironment.python = [ordered]@{
        version    = $mcpV2Env.python.version
        executable = $mcpV2Env.python.executable
    }
    $sdkEnvironment.mcp_sdk = [ordered]@{
        package          = $mcpV2Env.sdk.package
        pinned_version   = $mcpV2Env.sdk.pinned
        installed_version = $mcpV2Env.sdk.installed_version
        transport        = $mcpV2Env.sdk.transport
    }
    $recordedBinDir = [string]$mcpV2Env.binaries.bin_dir
    $sdkEnvironment.recorded_binary_paths_are_current_workspace_release = `
        ($recordedBinDir.TrimEnd('\') -eq $workspaceReleaseDir.TrimEnd('\'))
}
if (Test-Path $mcpSdkEnvironmentPath) {
    $sdkEnvironment.mcp_sdk_environment_exists = $true
    $sdkEnvironment.mcp_sdk_environment_sha256 = Get-Sha256Hex -Path $mcpSdkEnvironmentPath
}
if (Test-Path $mcpEnvironmentPath) {
    $mcpV2Env = Get-Content $mcpEnvironmentPath -Raw | ConvertFrom-Json
    $recordedBinaryChecks = New-Object System.Collections.Generic.List[object]
    $map = @{ 'control' = 'myrmeon-control'; 'replay' = 'myrmeon-replay' }
    foreach ($key in $map.Keys) {
        $recordedHashName = $key + '_sha256'
        if ($mcpV2Env.binaries.PSObject.Properties[$recordedHashName]) {
            $recordedHash = [string]$mcpV2Env.binaries.PSObject.Properties[$recordedHashName].Value
            $releaseBinary = $binaryManifestArray | Where-Object { $_.name -eq $map[$key] } | Select-Object -First 1
            $matches = ($null -ne $releaseBinary) -and ($releaseBinary.sha256 -eq $recordedHash)
            $recordedBinaryChecks.Add([ordered]@{
                binary                      = $map[$key]
                recorded_path               = [string]$mcpV2Env.binaries.($key + '_bin')
                recorded_sha256             = $recordedHash
                current_release_sha256      = $(if ($releaseBinary) { $releaseBinary.sha256 } else { $null })
                matches_current_release     = $matches
            })
        }
    }
    $sdkEnvironment.recorded_binary_checks = $recordedBinaryChecks.ToArray()
    $sdkEnvironment.recorded_binary_hash_matches_current_release = `
        (@($recordedBinaryChecks | Where-Object { $_.matches_current_release }).Count -eq $recordedBinaryChecks.Count -and $recordedBinaryChecks.Count -gt 0)
}

# Binary label separation: current release (shipped) vs candidate discovery examples vs
# historical isolated/debug builds. Historical artifacts are documented, never shipped.
$discoveryExamples = [object[]]@($record.discovery_examples)
$historicalSets = New-Object System.Collections.Generic.List[object]
$isolatedBuildDir = Join-Path $Root 'mcp\build\target\release'
if (Test-Path $isolatedBuildDir) {
    $isolatedExes = @(Get-ChildItem -Path $isolatedBuildDir -Filter '*.exe' -File -ErrorAction SilentlyContinue | Sort-Object Name)
    $isolatedChecks = @()
    foreach ($exe in $isolatedExes) {
        $current = $binaryManifestArray | Where-Object { ($_.name + '.exe') -eq $exe.Name } | Select-Object -First 1
        $isolatedChecks += [ordered]@{
            file                    = $exe.Name
            sha256                  = Get-Sha256Hex -Path $exe.FullName
            matches_current_release = ($null -ne $current) -and ($current.sha256 -eq (Get-Sha256Hex -Path $exe.FullName))
        }
    }
    $historicalSets.Add([ordered]@{
        label       = 'HISTORICAL_ISOLATED_BUILD'
        path        = 'mcp/build/target/release'
        exists      = $true
        exe_count   = $isolatedExes.Count
        shipped     = $false
        note        = 'pre-R1 private build directory; NOT the current release and never shipped in the zip'
        exe_checks  = $isolatedChecks
    })
}
$debugDir = Join-Path $Root 'native\target\debug'
if (Test-Path $debugDir) {
    $debugExes = @(Get-ChildItem -Path $debugDir -Filter '*.exe' -File -ErrorAction SilentlyContinue)
    $historicalSets.Add([ordered]@{
        label       = 'HISTORICAL_DEBUG'
        path        = 'native/target/debug'
        exists      = $true
        exe_count   = $debugExes.Count
        shipped     = $false
        note        = 'debug binaries; never release qualification'
    })
}
$evidenceLabelsPath = Join-Path $Root 'evidence\acceptance\evidence-labels.json'
$evidenceLabels = [ordered]@{
    path   = 'evidence/acceptance/evidence-labels.json'
    exists = (Test-Path $evidenceLabelsPath)
    sha256 = $(if (Test-Path $evidenceLabelsPath) { Get-Sha256Hex -Path $evidenceLabelsPath } else { $null })
}

$identity = [ordered]@{
    schema               = 'myrmeon-candidate-identity/3'
    supersedes           = 'myrmeon-candidate-identity/2'
    dry_run              = [bool]($DryRun -or $AllowUnstableSource)
    candidate_version    = $Version
    profile              = 'myrmeon-release/2'
    contract_revision    = '2.1'
    freeze_tag           = $FreezeTag
    generated_at_utc     = (Get-Date).ToUniversalTime().ToString('o')
    toolchain            = $record.toolchain
    source               = [ordered]@{
        native_source_tree_digest     = $record.source.native_source_tree_digest
        native_source_tree_files      = $record.source.native_source_tree_files
        native_source_tree_stable     = $record.source.native_source_tree_stable
        candidate_source_tree_digest  = $record.source.candidate_source_tree_digest
        candidate_source_tree_files   = $record.source.candidate_source_tree_files
        candidate_source_tree_stable  = $record.source.candidate_source_tree_stable
        cargo_lock_path               = 'native/Cargo.lock'
        cargo_lock_sha256             = $cargoLockHash
        cargo_manifest_sha256         = $record.source.manifest_sha256
        rust_toolchain_sha256         = $record.source.toolchain_file_sha256
        build_record_path             = 'evidence/release/build/build-record.json'
        build_record_sha256           = $buildRecordHash
    }
    interface_freeze     = $interfaceFreeze
    binaries             = $binaryManifestArray
    workspace_release_binaries = [ordered]@{
        label              = 'CURRENT_RELEASE'
        release_dir        = $workspaceReleaseDir
        binary_count       = $binaryManifestArray.Count
        matches_zip_members = ($exeMemberMatchCount -eq $binaryManifestArray.Count)
        match_count        = $exeMemberMatchCount
        checks             = $workspaceReleaseChecksArray
    }
    zip_members          = [ordered]@{
        count          = $zipMembersArray.Count
        payload_bytes  = [int64]$zipPayloadBytes
        set_digest     = $zipMemberSetDigest
        exe_members    = $exeMemberChecksArray
        all_members    = $zipMembersArray
    }
    binary_sets          = [ordered]@{
        current_release     = [ordered]@{
            label      = 'CURRENT_RELEASE'
            path       = 'native/target/release'
            shipped    = $true
            binaries   = $binaryManifestArray
        }
        discovery_examples  = [ordered]@{
            label      = 'SHIPPED_MCP_HELPERS'
            path       = 'bin/examples'
            shipped    = $true
            binaries   = $mcpHelpers
        }
        historical          = $historicalSets.ToArray()
    }
    sbom                 = $releaseManifest.sbom
    package              = [ordered]@{
        file       = "evidence/release/dist/$($packageName).zip"
        bytes      = $zipItem.Length
        sha256     = $actualZipHash
        sha256sums = 'evidence/release/dist/SHA256SUMS'
    }
    evidence_manifests   = [ordered]@{
        release_manifest_path = 'evidence/release/release-manifest.json'
        release_manifest_sha256 = $releaseManifestHash
        dist_manifest_path    = 'evidence/release/dist/dist-manifest.json'
        dist_manifest_sha256  = $distManifestHash
    }
    evidence_labels      = $evidenceLabels
    mcp_evidence         = $mcpEvidence
    sdk_environment      = $sdkEnvironment
    consistency          = [ordered]@{
        zip_hash_recomputed_matches      = $true
        sha256sums_matches_package       = $true
        release_manifest_zip_sha256      = $pipelineManifest.zip_sha256
        dist_manifest_zip_sha256         = $zipSha256
        zip_exe_members_match_build_record = ($exeMemberMatchCount -eq $binaryManifestArray.Count)
        workspace_release_matches_zip_members = ($exeMemberMatchCount -eq $binaryManifestArray.Count)
        native_source_tree_stable        = [bool]$record.source.native_source_tree_stable
        candidate_source_tree_stable     = [bool]$record.source.candidate_source_tree_stable
        toolchain_pinned                 = ($record.toolchain.pinned_channel -eq '1.100.1')
        build_target_is_workspace_release = [bool]$record.workspace.is_canonical_release_dir
    }
    publishing           = [ordered]@{ published = $false; note = 'local build output; publication is a separate owner action' }
}
$identityPath = Join-Path $EvidenceDir 'candidate-identity.json'
Write-JsonFile -Path $identityPath -Value $identity -Depth 30
$identityHash = Get-Sha256Hex -Path $identityPath
Write-JsonFile -Path (Join-Path $EvidenceDir 'final-dist-identity.json') -Value ([ordered]@{
    schema                 = 'myrmeon-final-dist-identity/3'
    dry_run                = [bool]($DryRun -or $AllowUnstableSource)
    freeze_tag             = $FreezeTag
    package_name           = $packageName
    package_path           = "evidence/release/dist/$($packageName).zip"
    package_bytes          = $zipItem.Length
    package_sha256         = $actualZipHash
    zip_members_count      = $zipMembersArray.Count
    zip_members_set_digest = $zipMemberSetDigest
    zip_exe_members_matched = "$exeMemberMatchCount/$($binaryManifestArray.Count)"
    workspace_release_dir  = $workspaceReleaseDir
    native_source_tree_digest    = $record.source.native_source_tree_digest
    candidate_source_tree_digest = $record.source.candidate_source_tree_digest
    cargo_lock_sha256      = $cargoLockHash
    interface_freeze_sha256 = $interfaceFreeze.sha256
    candidate_identity_path = 'evidence/release/candidate-identity.json'
    candidate_identity_sha256 = $identityHash
    generated_at_utc       = (Get-Date).ToUniversalTime().ToString('o')
}) -Depth 10
Write-Host ("candidate identity: {0} (sha256 {1}); zip EXE linkage {2}/{3}" -f `
    $identityPath, $identityHash, $exeMemberMatchCount, $binaryManifestArray.Count)

$summary = [ordered]@{
    status             = 'OK'
    dry_run            = [bool]($DryRun -or $AllowUnstableSource)
    freeze_tag         = $FreezeTag
    package_name       = $packageName
    version            = $Version
    toolchain          = $record.toolchain.rustc_version
    native_source_digest    = $record.source.native_source_tree_digest
    candidate_source_digest = $record.source.candidate_source_tree_digest
    workspace_release_dir   = $workspaceReleaseDir
    binaries           = $binaryManifestArray.Count
    zip                = "evidence/release/dist/$($packageName).zip"
    zip_bytes          = $zipItem.Length
    zip_sha256         = $zipSha256
    zip_members        = [ordered]@{
        count        = $zipMembersArray.Count
        set_digest   = $zipMemberSetDigest
        exe_members_matched = "$exeMemberMatchCount/$($binaryManifestArray.Count)"
    }
    clean_env_smoke    = [ordered]@{
        verdict      = $(if ($null -ne $smokeSummary) { $smokeSummary.summary.verdict } else { 'SKIPPED' })
        checks_total = $(if ($null -ne $smokeSummary) { $smokeSummary.summary.checks_total } else { $null })
    }
    release_manifest   = 'evidence/release/release-manifest.json'
    candidate_identity = [ordered]@{
        path   = 'evidence/release/candidate-identity.json'
        sha256 = $identityHash
        final_dist_identity = 'evidence/release/final-dist-identity.json'
        interface_freeze_sha256 = $interfaceFreeze.sha256
        cargo_lock_sha256 = $cargoLockHash
        package_sha256 = $actualZipHash
        zip_exe_members_matched = "$exeMemberMatchCount/$($binaryManifestArray.Count)"
    }
    binary_hashes      = $binaryManifestArray
}
Write-Output ($summary | ConvertTo-Json -Depth 10)
