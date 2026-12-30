# Myrmeon - pinned Windows release build (R1 identity pipeline).
#
# Builds the Rust workspace with the pinned toolchain (native/rust-toolchain.toml,
# expected 1.100.1) directly into the workspace release target directory
# (native/target/release by default) so the release package and the candidate tree
# share ONE release binary set. The previous pipeline built into a private
# mcp/build target and packaged those bytes while native/target/release stayed
# stale, which is why an independent audit found 0/8 EXE matches.
#
# Records reproducibility provenance under evidence/release/build/:
#
#   build-record.json      schema/version, freeze tag, toolchain (rustc -vV),
#                          native source digest (build inputs), candidate source
#                          digest, Cargo.lock digest, workspace release binary set,
#                          sizes and SHA-256 hashes, discovery examples, SBOM refs
#   cargo-metadata.json    raw `cargo metadata --format-version 1 --locked`
#   sbom.cdx.json          CycloneDX 1.5 SBOM derived from cargo metadata + Cargo.lock
#   sbom.components.json   flat component/dependency view derived from cargo metadata
#   release-build.log      raw cargo build log
#
# The build is not published and uses no credentials/network services. Use
# -SkipBuild to re-derive the provenance record from already-built artifacts
# (e.g. to re-check identity without recompiling).
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools/build_release.ps1 -FreezeTag R1-FREEZE
#   ... -SkipBuild  (reuse artifacts already in the target dir)
[CmdletBinding()]
param(
    [string]$Root = '',
    [string]$Toolchain = '1.100.1',
    [string]$TargetDir = '',
    [string]$EvidenceDir = '',
    [string]$FreezeTag = '',
    [switch]$SkipBuild,
    [switch]$SkipExamples,
    [switch]$CandleCpu,
    [switch]$PolymarketNative,
    [switch]$AllowSourceDrift,
    [string]$ReleaseProfileDebugOverride = ''
)

$ErrorActionPreference = 'Stop'
$scriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Root) { $Root = Split-Path -Parent $scriptDir }
$Root = (Resolve-Path $Root).Path
$native = Join-Path $Root 'native'
# ONE release target: the workspace's own release directory. Packaging verifies the
# zip members against exactly these files.
if (-not $TargetDir) { $TargetDir = Join-Path $native 'target' }
if (-not [System.IO.Path]::IsPathRooted($TargetDir)) { $TargetDir = Join-Path $Root $TargetDir }
$TargetDir = [System.IO.Path]::GetFullPath($TargetDir)
$releaseDir = Join-Path $TargetDir 'release'
$workspaceReleaseDir = [System.IO.Path]::GetFullPath((Join-Path $native 'target\release'))
if (-not $EvidenceDir) { $EvidenceDir = Join-Path $Root 'evidence\release' }
# Relative CLI paths are resolved against the candidate root, never the caller's cwd.
if (-not [System.IO.Path]::IsPathRooted($EvidenceDir)) { $EvidenceDir = Join-Path $Root $EvidenceDir }
$EvidenceDir = [System.IO.Path]::GetFullPath($EvidenceDir)
$buildDir = Join-Path $EvidenceDir 'build'
New-Item -ItemType Directory -Force $buildDir | Out-Null
$buildLog = Join-Path $buildDir 'release-build.log'
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

# Shared release-pipeline privacy mechanism (single definition of the remap/scan rules).
. (Join-Path $PSScriptRoot 'privacy_guard.ps1')
$expectedBinaryNames = @(
    'myrmeon-control', 'myrmeon-journal', 'myrmeon-reader', 'myrmeon-replay', 'myrmeon-paper-exit', 'myrmeon-sim-venue',
    'myrmeon-strategy-worker', 'myrmeon-supervisor', 'myrmeon-trading-service'
)

function Write-JsonFile {
    param([string]$Path, [object]$Value, [int]$Depth = 40)
    $json = $Value | ConvertTo-Json -Depth $Depth
    [System.IO.File]::WriteAllText($Path, $json + "`n", $utf8NoBom)
}

function Write-TextFile {
    param([string]$Path, [string]$Value)
    [System.IO.File]::WriteAllText($Path, $Value, $utf8NoBom)
}

function Get-Sha256Hex {
    param([string]$Path)
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-TextSha256 {
    param([string]$Text)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        return [System.BitConverter]::ToString($sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($Text))).Replace('-', '').ToLowerInvariant()
    } finally { $sha.Dispose() }
}

function Invoke-NativeCapture {
    # Runs a native command with raw OS-level redirection (byte-faithful logs, no
    # PowerShell NativeCommandError noise) and returns its exit code.
    param(
        [string]$FilePath,
        [string[]]$Arguments,
        [string]$StdOutPath,
        [string]$StdErrPath
    )
    $quoted = @()
    foreach ($argument in $Arguments) {
        if ($argument -match '[\s"]') { $quoted += ('"{0}"' -f $argument.Replace('"', '\"')) }
        else { $quoted += $argument }
    }
    $argString = $quoted -join ' '
    $process = Start-Process -FilePath $FilePath -ArgumentList $argString -PassThru -NoNewWindow `
        -RedirectStandardOutput $StdOutPath -RedirectStandardError $StdErrPath
    # Cache the handle before waiting; Windows PowerShell 5.1 otherwise loses ExitCode.
    $null = $process.Handle
    $process.WaitForExit()
    return $process.ExitCode
}

function Get-TreeDigest {
    # Deterministic digest over selected source files: "relative/path|sha256" lines.
    param(
        [string]$BaseDir,
        [string[]]$Extensions,
        [string[]]$ExcludeRegex
    )
    $files = Get-ChildItem -Path $BaseDir -Recurse -File -ErrorAction Stop |
        Where-Object {
            $relative = $_.FullName.Substring($BaseDir.Length + 1).Replace('\', '/')
            if ($Extensions.Count -gt 0 -and -not ($Extensions -contains $_.Extension)) { return $false }
            foreach ($pattern in $ExcludeRegex) { if ($relative -match $pattern) { return $false } }
            return $true
        } | Sort-Object FullName
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($file in $files) {
        $relative = $file.FullName.Substring($BaseDir.Length + 1).Replace('\', '/')
        $hash = (Get-FileHash -Path $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $lines.Add(('{0}|{1}' -f $relative, $hash))
    }
    $payload = ($lines -join "`n") + "`n"
    return [pscustomobject]@{
        digest  = Get-TextSha256 -Text $payload
        files   = $lines.Count
        entries = $lines
    }
}

function Get-CandidateSourceDigest {
    # Candidate sources that are actually delivered/built: native workspace sources,
    # mcp Python/requirements/docs, src/, tools/, configs/, datasets/. Generated
    # evidence and build/VCS directories are deliberately excluded.
    param([string]$CandidateRoot)
    $specs = @(
        [pscustomobject]@{ dir = 'native'; ext = @('.rs', '.toml', '.lock'); exclude = @('^target/', '/target/', '^\.git/') },
        [pscustomobject]@{ dir = 'mcp'; ext = @('.py', '.txt', '.md', '.ps1', '.toml'); exclude = @('^\.venv/', '^build/', '/__pycache__/', '^logs/', '/\.git/') },
        [pscustomobject]@{ dir = 'src'; ext = @('.py'); exclude = @('/__pycache__/') },
        [pscustomobject]@{ dir = 'tools'; ext = @('.py', '.ps1', '.sh'); exclude = @() },
        [pscustomobject]@{ dir = 'docs'; ext = @('.md'); exclude = @() },
        [pscustomobject]@{ dir = 'ui'; ext = @('.py', '.ps1', '.sh', '.toml', '.txt', '.md', '.css'); exclude = @('(^|/)[.]venv[^/]*/', '(^|/)__pycache__/') },
        [pscustomobject]@{ dir = 'configs'; ext = @('.json'); exclude = @() },
        [pscustomobject]@{ dir = 'datasets'; ext = @('.jsonl', '.json'); exclude = @() }
    )
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($spec in $specs) {
        $baseDir = Join-Path $CandidateRoot $spec.dir
        if (-not (Test-Path $baseDir)) { continue }
        $tree = Get-TreeDigest -BaseDir $baseDir -Extensions $spec.ext -ExcludeRegex $spec.exclude
        foreach ($entry in $tree.entries) { $lines.Add(('{0}/{1}' -f $spec.dir, $entry)) }
    }
    # Use the shipped templates, never a mutable local catalog or presets.
    # Pin the exact allowlist, desktop build inputs and release provenance.
    $extra = @(
        'release/runtime-files.txt', 'release/third-party-manifest.json',
        'release/THIRD-PARTY-NOTICES.md',
        'desktop/build-release.ps1', 'desktop/package.json', 'desktop/pnpm-lock.yaml',
        'desktop/index.html', 'desktop/vite.config.ts', 'desktop/tsconfig.json',
        'desktop/src-tauri/Cargo.toml', 'desktop/src-tauri/Cargo.lock',
        'desktop/src-tauri/tauri.conf.json', 'desktop/src-tauri/build.rs', 'LICENSE'
    )
    foreach ($line in Get-Content -LiteralPath (Join-Path $CandidateRoot 'release/runtime-files.txt') -Encoding UTF8) {
        $line = $line.Trim()
        if (!$line -or $line.StartsWith('#')) { continue }
        $item = ($line -split ' => ')[0]
        if ($item -notmatch '\A[a-z0-9_./-]+\z' -or $item -match '^/|//|\.(/|$)|/$') { throw "Invalid release input: $item" }
        $extra += $item
    }
    foreach ($folder in @('desktop/src','desktop/src-tauri/src','desktop/src-tauri/icons','desktop/src-tauri/capabilities','release/sql','release/templates')) {
        $tree = Get-TreeDigest -BaseDir (Join-Path $CandidateRoot $folder) -Extensions @() -ExcludeRegex @()
        foreach ($entry in $tree.entries) { $lines.Add(('{0}/{1}' -f $folder, $entry)) }
    }
    foreach ($relative in ($extra | Sort-Object -Unique)) {
        $file = Join-Path $CandidateRoot $relative
        $digest = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        $lines.Add(("{0}|{1}" -f $relative, $digest))
    }
    $lines = [System.Collections.Generic.List[string]]($lines | Sort-Object -Unique)
    $payload = ($lines -join "`n") + "`n"
    return [pscustomobject]@{
        digest = Get-TextSha256 -Text $payload
        files  = $lines.Count
    }
}

# --------------------------------------------------------------------------------------
# 1. Manifest / toolchain assertions
# --------------------------------------------------------------------------------------
$toolchainFile = Join-Path $native 'rust-toolchain.toml'
$manifestFile = Join-Path $native 'Cargo.toml'
$lockFile = Join-Path $native 'Cargo.lock'
foreach ($required in @($toolchainFile, $manifestFile, $lockFile)) {
    if (-not (Test-Path $required)) { throw "missing required file: $required" }
}
$toolchainText = Get-Content $toolchainFile -Raw
if ($toolchainText -notmatch ('(?m)^\s*channel\s*=\s*"([^"]+)"')) {
    throw "cannot parse toolchain channel from $toolchainFile"
}
$pinnedChannel = $Matches[1]
if ($pinnedChannel -ne $Toolchain) {
    throw "toolchain mismatch: rust-toolchain.toml pins '$pinnedChannel', build requested '$Toolchain'"
}
$manifestText = Get-Content $manifestFile -Raw
if ($manifestText -notmatch '(?ms)\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
    throw "cannot parse workspace version from $manifestFile"
}
$candidateVersion = $Matches[1]
& python (Join-Path $Root 'tools/check_product_version.py') $candidateVersion
if ($LASTEXITCODE -ne 0) { throw 'Product version mismatch' }
if ($manifestText -notmatch '(?m)^\s*rust-version\s*=\s*"([^"]+)"') {
    throw "cannot parse rust-version from $manifestFile"
}
$rustVersion = $Matches[1]
if ($rustVersion -ne $Toolchain) {
    throw "rust-version mismatch: Cargo.toml declares '$rustVersion', build requested '$Toolchain'"
}
# --- R1 release profile constraint (MSVC cl D8050 / ring debug records) ----------------
# The R1 dependency graph (ureq/rustls) includes ring 0.17, whose C/asm objects are built by
# the MSVC compiler. Cargo-spawned cl.exe fails with D8050 "failed to get command line into
# debug records" whenever debug records (/Z7) are requested, so the release profile must not
# request debuginfo on this host. The tree sets [profile.release] debug = 0 explicitly
# (native/Cargo.toml, with the rationale comment); this preflight records/enforces that.
$releaseProfile = [ordered]@{
    source_debug_setting   = $null
    source_opt_level       = $null
    source_overflow_checks = $null
    source_panic           = $null
}
$profileBlock = ''
if ($manifestText -match '(?ms)\[profile\.release\]\s*(.*?)(?=\n\[|\Z)') {
    $profileBlock = $Matches[1]
    if ($profileBlock -match '(?m)^\s*debug\s*=\s*([^\r\n#]+)') { $releaseProfile.source_debug_setting = $Matches[1].Trim() }
    if ($profileBlock -match '(?m)^\s*opt-level\s*=\s*([^\r\n#]+)') { $releaseProfile.source_opt_level = $Matches[1].Trim() }
    if ($profileBlock -match '(?m)^\s*overflow-checks\s*=\s*([^\r\n#]+)') { $releaseProfile.source_overflow_checks = $Matches[1].Trim() }
    if ($profileBlock -match '(?m)^\s*panic\s*=\s*([^\r\n#]+)') { $releaseProfile.source_panic = $Matches[1].Trim() }
}
$inheritedProfileDebug = [string]$env:CARGO_PROFILE_RELEASE_DEBUG
$effectiveProfileDebug = ''
$profileDebugSource = ''
if ($ReleaseProfileDebugOverride) {
    $effectiveProfileDebug = $ReleaseProfileDebugOverride.Trim()
    $profileDebugSource = 'explicit -ReleaseProfileDebugOverride parameter'
    $env:CARGO_PROFILE_RELEASE_DEBUG = $effectiveProfileDebug
} elseif ($inheritedProfileDebug) {
    $effectiveProfileDebug = $inheritedProfileDebug.Trim()
    $profileDebugSource = 'inherited CARGO_PROFILE_RELEASE_DEBUG environment variable'
} elseif ($releaseProfile.source_debug_setting) {
    $effectiveProfileDebug = $releaseProfile.source_debug_setting
    $profileDebugSource = 'native/Cargo.toml [profile.release] debug'
} else {
    $effectiveProfileDebug = '0'
    $profileDebugSource = 'cargo release-profile default (no debug key)'
}
$releaseProfile['effective_debug'] = $effectiveProfileDebug
$releaseProfile['effective_debug_source'] = $profileDebugSource
$releaseProfile['cargo_profile_env_override'] = $(if ($inheritedProfileDebug -or $ReleaseProfileDebugOverride) { $effectiveProfileDebug } else { $null })
$releaseProfile['constraint'] = 'MSVC cl D8050 with ring 0.17 debug records; see native/Cargo.toml [profile.release] comment'
if ($effectiveProfileDebug -notin @('0', 'false', 'none')) {
    throw ("release profile debug info is enabled (debug=$effectiveProfileDebug via $profileDebugSource) but the MSVC C build of " +
        "ring 0.17 fails with cl D8050 when debug records are requested on this host. " +
        "Set [profile.release] debug = 0 in native/Cargo.toml (R1 change, recorded) or pass " +
        "-ReleaseProfileDebugOverride 0 explicitly so the override is recorded in the build identity.")
}
Write-Host ("release profile  : opt-level=$($releaseProfile.source_opt_level) overflow-checks=$($releaseProfile.source_overflow_checks) " +
    "panic=$($releaseProfile.source_panic) debug=$effectiveProfileDebug ($profileDebugSource)")

$cargo = (Get-Command cargo -ErrorAction Stop).Source
$rustc = (Get-Command rustc -ErrorAction Stop).Source

$rustcVersion = (& $rustc "+$Toolchain" --version 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -ne 0) { throw "rustc +$Toolchain --version failed: $rustcVersion" }
if ($rustcVersion -notmatch ('^rustc\s+' + [regex]::Escape($Toolchain) + '\s')) {
    throw "pinned toolchain not active: '$rustcVersion' (expected rustc $Toolchain ...)"
}
$cargoVersion = (& $cargo "+$Toolchain" --version 2>&1 | Out-String).Trim()
$rustcVerbose = (& $rustc "+$Toolchain" -vV 2>&1 | Out-String)
$hostTriple = ''
if ($rustcVerbose -match '(?m)^host:\s*(\S+)\s*$') { $hostTriple = $Matches[1] }
$cargoVersionNumber = ''
if ($cargoVersion -match '^cargo\s+(\S+)') { $cargoVersionNumber = $Matches[1] }
if ($hostTriple -ne 'x86_64-pc-windows-msvc') {
    throw "release host mismatch: expected x86_64-pc-windows-msvc, got '$hostTriple'"
}
$rustcVerboseText = $rustcVerbose -replace "`r`n", "`n"

Write-Host "candidate version : $candidateVersion"
Write-Host "pinned toolchain  : $Toolchain ($rustcVersion)"
Write-Host "host triple       : $hostTriple"
Write-Host "release target dir: $TargetDir"
Write-Host "workspace release : $workspaceReleaseDir"

# --------------------------------------------------------------------------------------
# 2. Source tree digests (before), build, digests (after)
# --------------------------------------------------------------------------------------
$nativeBefore = Get-TreeDigest -BaseDir $native -Extensions @('.rs', '.toml', '.lock') `
    -ExcludeRegex @('^target/', '/target/', '^\.git/')
$candidateBefore = Get-CandidateSourceDigest -CandidateRoot $Root
Write-Host ("native source digest (before)   : {0} ({1} files)" -f $nativeBefore.digest, $nativeBefore.files)
Write-Host ("candidate source digest (before): {0} ({1} files)" -f $candidateBefore.digest, $candidateBefore.files)
$lockSha = Get-Sha256Hex -Path $lockFile

$buildStarted = (Get-Date).ToUniversalTime()
$buildExit = 0
$examplesExit = 0
$buildStartedUtc = $buildStarted.ToString('o')
$features = @('myrmeon-core/interval','myrmeon-runtime/interval')
if ($CandleCpu) { $features += 'myrmeon-core/candle','myrmeon-runtime/candle' }
if ($PolymarketNative) { $features += 'myrmeon-runtime/polymarket-native' }
$featureArgs = @()
$featureLabel = ''
if ($features.Count) {
    $featureArgs = @('--features', ($features -join ','))
    $featureLabel = ' ' + ($featureArgs -join ' ')
}
# Mandatory compile-time path remap through the shared privacy guard. The guard refuses
# inherited rustflags, resolves custom CARGO_HOME/RUSTUP_HOME/CARGO_TARGET_DIR layouts,
# emits both path-separator variants and returns the exact fields recorded below.
$privacy = Set-PrivacyBuildEnvironment -Root $Root -TargetDir $TargetDir
Write-Host ("privacy remap: {0} prefix(es), {1} flag(s) via {2}" -f $privacy.PrefixCount, $privacy.FlagCount, $privacy.EnvVar)

if (-not $SkipBuild) {
    New-Item -ItemType Directory -Force $TargetDir | Out-Null
    Write-Host "building: cargo +$Toolchain build --release --locked --target-dir $TargetDir"
    $buildStdout = Join-Path $buildDir 'release-build.stdout.log'
    $buildStderr = Join-Path $buildDir 'release-build.stderr.log'
    $buildExit = Invoke-NativeCapture -FilePath $cargo -Arguments (@(
        "+$Toolchain", 'build', '--release', '--locked',
        '--target-dir', $TargetDir, '--manifest-path', (Join-Path $native 'Cargo.toml')
    ) + $featureArgs) -StdOutPath $buildStdout -StdErrPath $buildStderr
    $buildLogCombined = @()
    $buildLogCombined += '=== cargo build --release stdout ==='
    if (Test-Path $buildStdout) { $buildLogCombined += Get-Content $buildStdout }
    $buildLogCombined += '=== cargo build --release stderr ==='
    if (Test-Path $buildStderr) { $buildLogCombined += Get-Content $buildStderr }
    Write-TextFile -Path $buildLog -Value (($buildLogCombined -join "`n") + "`n")
    if ($buildExit -ne 0) {
        $record = [ordered]@{
            schema            = 'myrmeon-release-build/2'
            candidate_version = $candidateVersion
            freeze_tag        = $(if ($FreezeTag) { $FreezeTag } else { $null })
            status            = 'FAILED'
            error             = "cargo build failed with exit code $buildExit"
            build_log         = 'evidence/release/build/release-build.log'
            toolchain         = $Toolchain
            rustc_version     = $rustcVersion
            cargo_version     = $cargoVersion
            started_at        = $buildStartedUtc
            finished_at       = (Get-Date).ToUniversalTime().ToString('o')
        }
        Write-JsonFile -Path (Join-Path $buildDir 'build-record.json') -Value $record
        throw "release build FAILED (exit code $buildExit); see $buildLog"
    }
    if (-not $SkipExamples) {
        Write-Host "building discovery examples: cargo +$Toolchain build --release --locked --examples"
        $examplesStdout = Join-Path $buildDir 'release-build.examples.stdout.log'
        $examplesStderr = Join-Path $buildDir 'release-build.examples.stderr.log'
        $examplesExit = Invoke-NativeCapture -FilePath $cargo -Arguments (@(
            "+$Toolchain", 'build', '--release', '--locked', '--examples',
            '--target-dir', $TargetDir, '--manifest-path', (Join-Path $native 'Cargo.toml')
        ) + $featureArgs) -StdOutPath $examplesStdout -StdErrPath $examplesStderr
        $examplesLogCombined = @('=== cargo build --examples stdout ===')
        if (Test-Path $examplesStdout) { $examplesLogCombined += Get-Content $examplesStdout }
        $examplesLogCombined += '=== cargo build --examples stderr ==='
        if (Test-Path $examplesStderr) { $examplesLogCombined += Get-Content $examplesStderr }
        [System.IO.File]::AppendAllText($buildLog, (($examplesLogCombined -join "`n") + "`n"), $utf8NoBom)
        if ($examplesExit -ne 0) {
            throw "release examples build FAILED (exit code $examplesExit); see $buildLog"
        }
    }
} else {
    Write-Host "skip build: reusing artifacts under $TargetDir"
}
$buildFinished = (Get-Date).ToUniversalTime()

$nativeAfter = Get-TreeDigest -BaseDir $native -Extensions @('.rs', '.toml', '.lock') `
    -ExcludeRegex @('^target/', '/target/', '^\.git/')
$candidateAfter = Get-CandidateSourceDigest -CandidateRoot $Root
$nativeStable = ($nativeBefore.digest -eq $nativeAfter.digest)
$candidateStable = ($candidateBefore.digest -eq $candidateAfter.digest)
if ((-not $nativeStable -or -not $candidateStable) -and -not $AllowSourceDrift) {
    throw ("source tree changed during the release build " +
        "(native $($nativeBefore.digest) -> $($nativeAfter.digest); " +
        "candidate $($candidateBefore.digest) -> $($candidateAfter.digest)); " +
        "refusing to package mixed artifacts. Re-run when the integration tree is quiet, " +
        "or pass -AllowSourceDrift to record the drift explicitly.")
}

# --------------------------------------------------------------------------------------
# 3. cargo metadata + SBOM (no build, workspace read-only)
# --------------------------------------------------------------------------------------
$metadataFile = Join-Path $buildDir 'cargo-metadata.json'
$metadataErr = Join-Path $buildDir 'cargo-metadata.stderr.log'
$metadataExit = Invoke-NativeCapture -FilePath $cargo -Arguments (@(
    "+$Toolchain", 'metadata', '--format-version', '1', '--locked',
    '--manifest-path', (Join-Path $native 'Cargo.toml')
) + $featureArgs) -StdOutPath $metadataFile -StdErrPath $metadataErr
if ($metadataExit -ne 0) { throw "cargo metadata failed (exit code $metadataExit); see $metadataErr" }
$metadataText = [System.IO.File]::ReadAllText($metadataFile)
# Cargo feature names are case-sensitive. For example, educe defines Default and default.
if ((Get-Command ConvertFrom-Json).Parameters.ContainsKey('AsHashtable')) {
    $metadata = $metadataText | ConvertFrom-Json -AsHashtable
} else {
    # Windows PowerShell 5.1 has no -AsHashtable. Its framework JSON reader retains both keys.
    Add-Type -AssemblyName System.Web.Extensions
    $reader = New-Object System.Web.Script.Serialization.JavaScriptSerializer
    $reader.MaxJsonLength = [int]::MaxValue
    $metadata = $reader.DeserializeObject($metadataText)
}

$lockText = Get-Content $lockFile -Raw
$lockChecksums = @{}
$lockSources = @{}
$blocks = $lockText -split '(?m)^\[\[package\]\]\s*$'
foreach ($block in $blocks) {
    if ($block -notmatch '(?m)^name = "([^"]+)"') { continue }
    $name = $Matches[1]
    if ($block -notmatch '(?m)^version = "([^"]+)"') { continue }
    $version = $Matches[1]
    $key = "$name@$version"
    if ($block -match '(?m)^checksum = "([0-9a-fA-F]+)"') { $lockChecksums[$key] = $Matches[1].ToLowerInvariant() }
    if ($block -match '(?m)^source = "([^"]+)"') { $lockSources[$key] = $Matches[1] }
}
$workspaceIds = @($metadata.workspace_members)
$components = New-Object System.Collections.Generic.List[object]
$flatCrates = New-Object System.Collections.Generic.List[object]
$thirdParty = 0
$workspaceCount = 0
foreach ($pkg in $metadata.packages) {
    $isWorkspace = ($workspaceIds -contains $pkg.id)
    if ($isWorkspace) { $workspaceCount++ } else { $thirdParty++ }
    $key = '{0}@{1}' -f $pkg.name, $pkg.version
    $checksum = $null
    if ($lockChecksums.ContainsKey($key)) { $checksum = $lockChecksums[$key] }
    $source = $pkg.source
    $license = $pkg.license
    $dependencies = @()
    if ($pkg.dependencies) {
        $dependencies = @($pkg.dependencies | ForEach-Object { $_.name })
    }
    $component = [ordered]@{
        type       = 'library'
        'bom-ref'  = "pkg:cargo/$($pkg.name)@$($pkg.version)"
        name       = $pkg.name
        version    = $pkg.version.ToString()
        purl       = "pkg:cargo/$($pkg.name)@$($pkg.version)"
        scope      = 'required'
        properties = @(
            [ordered]@{ name = 'myrmeon:workspace-member'; value = $(if ($isWorkspace) { 'true' } else { 'false' }) },
            [ordered]@{ name = 'myrmeon:license'; value = $(if ($license) { $license } else { 'UNLICENSED' }) }
        )
    }
    if ($checksum) {
        $component['hashes'] = @([ordered]@{ alg = 'SHA-256'; content = $checksum })
    }
    if ($source) { $component['group'] = $source }
    $components.Add([pscustomobject]$component)
    $flatCrates.Add([pscustomobject][ordered]@{
        name         = $pkg.name
        version      = $pkg.version.ToString()
        license      = $(if ($license) { $license } else { 'UNLICENSED' })
        source       = $(if ($source) { $source } else { 'path (workspace member)' })
        checksum     = $checksum
        workspace    = $isWorkspace
        targets      = @($pkg.targets | ForEach-Object { [ordered]@{ name = $_.name; kinds = @($_.kind) } })
        dependencies = $dependencies
    })
}

$serialSeed = $nativeBefore.digest.Substring(0, 32)
$serial = 'urn:uuid:{0}-{1}-{2}-{3}-{4}' -f `
    $serialSeed.Substring(0, 8), $serialSeed.Substring(8, 4), $serialSeed.Substring(12, 4),
    $serialSeed.Substring(16, 4), $serialSeed.Substring(20, 12)
$sbomCdx = [ordered]@{
    bomFormat    = 'CycloneDX'
    specVersion  = '1.5'
    serialNumber = $serial
    version      = 1
    metadata     = [ordered]@{
        timestamp = $buildFinished.ToString('o')
        tools     = @([ordered]@{ vendor = 'Myrmeon'; name = 'tools/build_release.ps1'; version = '2.0.0' })
        component = [ordered]@{
            type    = 'application'
            name    = 'Myrmeon'
            version = $candidateVersion
            purl    = "pkg:cargo/myrmeon@$candidateVersion"
        }
    }
    components   = $components.ToArray()
}
$sbomCdxFile = Join-Path $buildDir 'sbom.cdx.json'
Write-JsonFile -Path $sbomCdxFile -Value $sbomCdx -Depth 20

$sbomComponents = [ordered]@{
    schema                 = 'myrmeon-release-sbom/2'
    generated_at           = $buildFinished.ToString('o')
    candidate_version      = $candidateVersion
    derivation             = 'cargo metadata --format-version 1 --locked; checksums from native/Cargo.lock; no hand-entered components'
    workspace_root         = $metadata.workspace_root
    workspace_members      = @($metadata.workspace_members)
    counts                 = [ordered]@{ total = $components.Count; workspace = $workspaceCount; third_party = $thirdParty }
    toolchain              = [ordered]@{ pinned = $Toolchain; rustc = $rustcVersion; cargo = $cargoVersion; host = $hostTriple }
    crates                 = $flatCrates.ToArray()
}
$sbomComponentsFile = Join-Path $buildDir 'sbom.components.json'
Write-JsonFile -Path $sbomComponentsFile -Value $sbomComponents -Depth 20

# --------------------------------------------------------------------------------------
# 4. Workspace release binary inventory + discovery examples + build record
# --------------------------------------------------------------------------------------
if (-not (Test-Path $releaseDir)) {
    throw "expected release directory missing: $releaseDir (run a build first)"
}
$binaries = New-Object System.Collections.Generic.List[object]
foreach ($pkg in $metadata.packages) {
    if (-not ($workspaceIds -contains $pkg.id)) { continue }
    foreach ($target in $pkg.targets) {
        if (-not (@($target.kind) -contains 'bin')) { continue }
        $exe = Join-Path $releaseDir ($target.name + '.exe')
        if (-not (Test-Path $exe)) { throw "expected release binary missing: $exe" }
        $item = Get-Item $exe
        $binaries.Add([pscustomobject][ordered]@{
            name             = $target.name
            crate            = $pkg.name
            path             = $exe
            path_relative    = 'native/target/release/' + $target.name + '.exe'
            bytes            = $item.Length
            sha256           = (Get-FileHash -Path $exe -Algorithm SHA256).Hash.ToLowerInvariant()
            last_write_utc   = $item.LastWriteTimeUtc.ToString('o')
            release_label    = 'CURRENT_RELEASE'
        })
    }
}
if ($binaries.Count -eq 0) { throw "no release binaries found in $releaseDir" }
$binaries = [object[]]($binaries.ToArray() | Sort-Object name)
$binaryNames = @($binaries | ForEach-Object { $_.name })
$missingExpected = @($expectedBinaryNames | Where-Object { $binaryNames -notcontains $_ })
$unexpected = @($binaryNames | Where-Object { $expectedBinaryNames -notcontains $_ })
if ($missingExpected.Count -gt 0) {
    throw ("release binary set incomplete: missing {0}" -f ($missingExpected -join ', '))
}
if ($unexpected.Count -gt 0) {
    throw ("unexpected release binaries: {0}" -f ($unexpected -join ', '))
}
# The workspace release directory this record describes must be the canonical one;
# packaging re-verifies the zip members against the files on disk.
$targetIsWorkspaceRelease = ($TargetDir.TrimEnd('\') -eq ([System.IO.Path]::GetFullPath((Join-Path $native 'target'))).TrimEnd('\'))
if (-not $targetIsWorkspaceRelease) {
    Write-Warning "build target '$TargetDir' is not the canonical native/target release directory"
}

$discoveryExamples = New-Object System.Collections.Generic.List[object]
$examplesDir = Join-Path $releaseDir 'examples'
if (Test-Path $examplesDir) {
    foreach ($example in Get-ChildItem -Path $examplesDir -Filter '*.exe' | Sort-Object Name) {
        $discoveryExamples.Add([pscustomobject][ordered]@{
            name           = $example.BaseName
            path           = $example.FullName
            path_relative  = 'native/target/release/examples/' + $example.Name
            bytes          = $example.Length
            sha256         = (Get-FileHash -Path $example.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            release_label  = $(if ($example.BaseName -in @('list_components','validate_strategy_manifest','interval')) { 'SHIPPED_MCP_HELPER' } else { 'BUILD_ONLY_EXAMPLE' })
        })
    }
}

$record = [ordered]@{
    schema             = 'myrmeon-release-build/2'
    status             = 'OK'
    freeze_tag         = $(if ($FreezeTag) { $FreezeTag } else { $null })
    candidate_version  = $candidateVersion
    candidate_root     = $Root
    build_host         = $hostTriple
    generated_at_utc   = (Get-Date).ToUniversalTime().ToString('o')
    toolchain          = [ordered]@{
        pinned_channel = $pinnedChannel
        rustc_version  = $rustcVersion
        cargo_version  = $cargoVersion
        rustc_host     = $hostTriple
        rust_version   = $rustVersion
        rustc_path     = $rustc
        cargo_path     = $cargo
        rustc_vv       = $rustcVerboseText
        rustc_vv_sha256 = Get-TextSha256 -Text $rustcVerboseText
    }
    source             = [ordered]@{
        native_source_tree_digest    = $nativeBefore.digest
        native_source_tree_files     = $nativeBefore.files
        native_source_tree_digest_after = $nativeAfter.digest
        native_source_tree_stable    = $nativeStable
        candidate_source_tree_digest = $candidateBefore.digest
        candidate_source_tree_digest_after = $candidateAfter.digest
        candidate_source_tree_files  = $candidateBefore.files
        candidate_source_tree_stable = $candidateStable
        cargo_lock_path              = 'native/Cargo.lock'
        cargo_lock_sha256            = $lockSha
        manifest_sha256              = (Get-Sha256Hex -Path $manifestFile)
        toolchain_file_sha256        = (Get-Sha256Hex -Path $toolchainFile)
        rust_toolchain_sha256        = (Get-Sha256Hex -Path $toolchainFile)
    }
    workspace          = [ordered]@{
        target_dir              = $TargetDir
        release_dir             = $releaseDir
        canonical_workspace_release_dir = $workspaceReleaseDir
        is_canonical_release_dir = $targetIsWorkspaceRelease
        binary_count            = $binaries.Count
        expected_binaries       = $expectedBinaryNames
        binaries_complete       = ($missingExpected.Count -eq 0 -and $unexpected.Count -eq 0)
    }
    build              = [ordered]@{
        cargo_features      = @($featureArgs | Select-Object -Skip 1)
        command             = "cargo +$Toolchain build --release --locked$featureLabel --target-dir $TargetDir"
        examples_command    = "cargo +$Toolchain build --release --locked --examples$featureLabel --target-dir $TargetDir"
        privacy             = [ordered]@{
            guard               = 'tools/privacy_guard.ps1'
            remap_env           = $privacy.EnvVar
            remap_prefix_count  = $privacy.PrefixCount
            remap_flag_count    = $privacy.FlagCount
            remap_flags_sha256  = $privacy.FlagsSha256
            remap_path_prefixes = @($privacy.PortableRemap)
        }
        profile             = ("release (opt-level {0}, overflow-checks {1}, panic {2}, debug {3}); " +
                               "debug 0 is an R1 change for the ring 0.17/MSVC cl D8050 constraint - see native/Cargo.toml comment" -f `
                               $releaseProfile.source_opt_level, $releaseProfile.source_overflow_checks, `
                               $releaseProfile.source_panic, $releaseProfile.effective_debug)
        release_profile     = $releaseProfile
        skipped             = [bool]$SkipBuild
        skipped_examples    = [bool]($SkipExamples -or $SkipBuild)
        started_at_utc      = $buildStartedUtc
        finished_at_utc     = $buildFinished.ToString('o')
        cargo_exit_code     = $buildExit
        examples_exit_code  = $examplesExit
        log                 = 'evidence/release/build/release-build.log'
        examples_log        = 'evidence/release/build/release-build.log'
        metadata_sha256     = (Get-Sha256Hex -Path $metadataFile)
    }
    release_profile    = $releaseProfile
    binaries           = $binaries
    discovery_examples = [object[]]$discoveryExamples.ToArray()
    sbom               = [ordered]@{
        cyclonedx            = 'evidence/release/build/sbom.cdx.json'
        cyclonedx_sha256     = (Get-Sha256Hex -Path $sbomCdxFile)
        components           = 'evidence/release/build/sbom.components.json'
        components_sha256    = (Get-Sha256Hex -Path $sbomComponentsFile)
        cargo_metadata       = 'evidence/release/build/cargo-metadata.json'
        cargo_metadata_sha256 = (Get-Sha256Hex -Path $metadataFile)
        crate_counts         = [ordered]@{ total = $components.Count; workspace = $workspaceCount; third_party = $thirdParty }
    }
    identity_labels    = [ordered]@{
        build_kind   = 'RELEASE'
        current      = $true
        note         = 'built directly into native/target/release; this is the ONLY binary set the release package may contain'
    }
    publishing         = [ordered]@{ published = $false; note = 'local candidate only; nothing is published publicly' }
}
$recordFile = Join-Path $buildDir 'build-record.json'
Write-JsonFile -Path $recordFile -Value $record -Depth 40

$summary = [ordered]@{
    status              = 'OK'
    schema              = 'myrmeon-release-build/2'
    freeze_tag          = $record.freeze_tag
    candidate_version   = $candidateVersion
    toolchain           = $rustcVersion
    host                = $hostTriple
    release_profile_debug = $releaseProfile.effective_debug
    release_profile_source = $releaseProfile.effective_debug_source
    native_source_digest    = $nativeBefore.digest
    native_source_stable    = $nativeStable
    candidate_source_digest = $candidateBefore.digest
    candidate_source_stable = $candidateStable
    cargo_lock_sha256   = $lockSha
    release_dir         = $releaseDir
    binaries            = $binaries.Count
    binary_hashes       = @($binaries | ForEach-Object { [ordered]@{ name = $_.name; sha256 = $_.sha256; bytes = $_.bytes } })
    discovery_examples  = @($discoveryExamples | ForEach-Object { [ordered]@{ name = $_.name; sha256 = $_.sha256 } })
    third_party_crates  = $thirdParty
    build_record        = 'evidence/release/build/build-record.json'
}
Write-Output ($summary | ConvertTo-Json -Depth 8)
