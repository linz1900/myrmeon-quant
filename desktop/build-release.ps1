# Myrmeon - release build of the Tauri desktop workbench.
#
# Mandatory privacy mechanism: this wrapper applies the same compile-time path remap as
# tools/build_release.ps1 (tools/privacy_guard.ps1 -> Set-PrivacyBuildEnvironment) to the
# Tauri/cargo build, scans the Vite frontend bundle and the compiled EXE before they can
# enter a release package, and records a portable desktop build record under
# evidence/release/build/desktop-build-record.json.
#
# Usage (from the repository root):
#   powershell -NoProfile -ExecutionPolicy Bypass -File desktop\build-release.ps1
#   powershell -NoProfile -ExecutionPolicy Bypass -File desktop\build-release.ps1 -SkipInstall
[CmdletBinding()]
param(
    [string]$Root = '',
    [string]$EvidenceDir = '',
    [switch]$SkipInstall
)

$ErrorActionPreference = 'Stop'
$desktopDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Root) { $Root = Split-Path -Parent $desktopDir }
$Root = (Resolve-Path $Root).Path
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
if (-not $EvidenceDir) { $EvidenceDir = Join-Path $Root 'evidence\release' }
$evidenceBuildDir = Join-Path ([IO.Path]::GetFullPath($EvidenceDir)) 'build'
New-Item -ItemType Directory -Force $evidenceBuildDir | Out-Null
$privacyAllowlist = Join-Path $Root 'tools\privacy-allowlist.txt'

. (Join-Path $Root 'tools\privacy_guard.ps1')

function Write-JsonFile {
    param([string]$Path, [object]$Value, [int]$Depth = 30)
    $json = $Value | ConvertTo-Json -Depth $Depth
    [System.IO.File]::WriteAllText($Path, $json + "`n", $utf8NoBom)
}

function Resolve-PrivacyExecutable {
    # Start-Process cannot launch a PowerShell shim; prefer the .cmd/.exe form.
    param([string]$Name)
    $candidates = @(($Name + '.cmd'), ($Name + '.exe'), $Name)
    foreach ($candidate in $candidates) {
        $command = Get-Command $candidate -ErrorAction SilentlyContinue
        if ($command) { return $command.Source }
    }
    throw "required executable '$Name' was not found on PATH (Node + pnpm must be installed; versions are pinned by desktop/package.json)"
}

function Invoke-TauriStep {
    param(
        [string]$Label,
        [string[]]$Arguments
    )
    $stdout = Join-Path $evidenceBuildDir ("$Label.stdout.log")
    $stderr = Join-Path $evidenceBuildDir ("$Label.stderr.log")
    $quoted = @()
    foreach ($argument in $Arguments) {
        if ($argument -match '[\s"]') { $quoted += ('"{0}"' -f $argument.Replace('"', '\"')) }
        else { $quoted += $argument }
    }
    $process = Start-Process -FilePath $pnpm -ArgumentList ($quoted -join ' ') -WorkingDirectory $desktopDir `
        -PassThru -NoNewWindow -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    # Cache the handle before waiting; Windows PowerShell 5.1 otherwise loses ExitCode.
    $null = $process.Handle
    $process.WaitForExit()
    if ($process.ExitCode -ne 0) {
        $tail = ''
        if (Test-Path -LiteralPath $stderr) { $tail = (Get-Content -LiteralPath $stderr -Raw -ErrorAction SilentlyContinue) }
        if (-not $tail) { $tail = (Get-Content -LiteralPath $stdout -Raw -ErrorAction SilentlyContinue) }
        if ($tail -and $tail.Length -gt 2000) { $tail = $tail.Substring($tail.Length - 2000) }
        throw ("desktop step '$Label' failed with exit code $($process.ExitCode). Logs: " +
            "evidence/release/build/$Label.stdout.log / .stderr.log`n$tail")
    }
    return [pscustomobject]@{ ExitCode = $process.ExitCode; StdoutLog = "$Label.stdout.log"; StderrLog = "$Label.stderr.log" }
}

# 1. Mandatory remap: compiles every Rust crate (workspace, Tauri and dependencies) with
#    host paths rewritten to <repo>/<UserProfile>/<cargo-home> placeholders.
$privacy = Set-PrivacyBuildEnvironment -Root $Root -TargetDir $env:CARGO_TARGET_DIR
Write-Host ("privacy remap: {0} prefix(es), {1} flag(s) via {2}" -f $privacy.PrefixCount, $privacy.FlagCount, $privacy.EnvVar)

$pnpm = Resolve-PrivacyExecutable -Name 'pnpm'
$node = Resolve-PrivacyExecutable -Name 'node'
$pnpmVersion = (& $pnpm --version 2>&1 | Out-String).Trim()
$nodeVersion = (& $node --version 2>&1 | Out-String).Trim()

# 2. Frontend bundle first: it is embedded into the EXE, so it must be clean and have no
#    sourcemaps before Tauri compiles it in.
if (-not $SkipInstall) {
    Write-Host 'desktop: pnpm install --frozen-lockfile'
    $null = Invoke-TauriStep -Label 'desktop-install' -Arguments @('install', '--frozen-lockfile')
}
Write-Host 'desktop: pnpm build'
$null = Invoke-TauriStep -Label 'desktop-frontend' -Arguments @('build')
$distDir = Join-Path $desktopDir 'dist'
if (-not (Test-Path -LiteralPath $distDir -PathType Container)) { throw "frontend dist missing after pnpm build: $distDir" }
$sourceMaps = @(Get-ChildItem -LiteralPath $distDir -Recurse -File -Filter '*.map' -ErrorAction SilentlyContinue)
if ($sourceMaps.Count -gt 0) {
    throw ("privacy guard: the Vite bundle contains source maps ({0}); they can embed absolute source paths. " +
        "Keep build.sourcemap=false in desktop/vite.config.ts." -f ($sourceMaps[0].FullName))
}

# 3. Build the Tauri EXE with the remap environment inherited by the cargo build.
#    The wrapper binds the EXE produced by THIS run: a pre-existing app.exe that is not
#    replaced by the build (same hash or older timestamp) is refused, and stale files from
#    a previous product-name layout are never used.
$targetRoot = if ($env:CARGO_TARGET_DIR) { [System.IO.Path]::GetFullPath($env:CARGO_TARGET_DIR) } else { Join-Path $desktopDir 'src-tauri\target' }
$releaseDir = Join-Path $targetRoot 'release'
$exe = Join-Path $releaseDir 'app.exe'
$buildStartUtc = (Get-Date).ToUniversalTime()
$preExistingExeHash = if (Test-Path -LiteralPath $exe -PathType Leaf) { Get-PrivacySha256File -Path $exe } else { $null }
$staleAlternate = Join-Path $releaseDir 'Myrmeon.exe'
if (Test-Path -LiteralPath $staleAlternate -PathType Leaf) {
    throw ("desktop build: stale '$staleAlternate' is present. The Tauri release executable for this project is " +
        "'app.exe'; remove the stale file and rebuild through this wrapper.")
}

Write-Host 'desktop: pnpm tauri build --no-bundle'
$tauriStep = Invoke-TauriStep -Label 'desktop-tauri-build' -Arguments @('tauri', 'build', '--no-bundle')

if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw ("desktop release executable not found at '$exe'. Tauri v2 with no mainBinaryName emits " +
        "'app.exe'; check the build log under evidence/release/build/.")
}
$exeItem = Get-Item -LiteralPath $exe
$exeHash = Get-PrivacySha256File -Path $exe
if ($preExistingExeHash -and ($preExistingExeHash -eq $exeHash)) {
    throw ("desktop build: '$exe' has the same SHA-256 as the pre-build file ($exeHash). The release executable " +
        "was not rebuilt in this run; refusing to package a stale binary.")
}
if ($exeItem.LastWriteTimeUtc -lt $buildStartUtc.AddMinutes(-5)) {
    throw ("desktop build: '$exe' was last written {0:o}, before this build started ({1:o}); refusing a stale binary." -f $exeItem.LastWriteTimeUtc, $buildStartUtc)
}
Write-Host ("desktop release executable (this run): {0} sha256={1}" -f $exe, $exeHash)

# 4. Fail-closed scans: frontend bundle and compiled EXE contain no host paths/secrets.
$distReport = Test-PrivacyTree -Path $distDir -Replacements $privacy.Replacements -AllowlistPath $privacyAllowlist -Root $Root
if ($distReport.blocking_count -gt 0) {
    throw ("privacy guard: desktop frontend bundle contains forbidden content ({0} finding(s)); see report. " +
        "Fix the frontend inputs before building the release." -f $distReport.blocking_count)
}
$exeReport = Test-PrivacyTree -Path $exe -Replacements $privacy.Replacements -AllowlistPath $privacyAllowlist -Root $Root
if ($exeReport.blocking_count -gt 0) {
    $first = @($exeReport.findings | Where-Object { $_.severity -eq 'block' -and -not $_.allowed } | Select-Object -First 6 |
        ForEach-Object { '{0} [{1}] x{2}' -f $_.file, $_.pattern, $_.match_count }) -join '; '
    throw ("privacy guard: desktop release EXE still embeds build-machine paths/secrets ({0} finding(s)): {1}. " +
        "The Tauri build did not inherit the remap environment; re-run this wrapper from a clean shell." -f `
        $exeReport.blocking_count, $first)
}

# 5. Portable desktop build record (no host path, no rustc/cargo path, no node path).
$frontendEntries = New-Object System.Collections.Generic.List[string]
foreach ($file in (Get-ChildItem -LiteralPath $distDir -Recurse -File | Sort-Object FullName)) {
    $relative = $file.FullName.Substring($distDir.Length + 1).Replace('\', '/')
    $frontendEntries.Add(('{0}|{1}' -f $relative, (Get-PrivacySha256File -Path $file.FullName)))
}
$frontendDigest = Get-PrivacySha256Text -Text (($frontendEntries.ToArray() | Sort-Object) -join "`n")
$exeHash = Get-PrivacySha256File -Path $exe
$exeRelative = $null
$rootFull = $Root.TrimEnd('\')
if ($exe.StartsWith($rootFull + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
    $exeRelative = $exe.Substring($rootFull.Length + 1).Replace('\', '/')
} else {
    $exeRelative = '<target-dir>/release/' + (Split-Path -Leaf $exe)
}
$rustcVv = (& rustc -vV 2>&1 | Out-String) -replace "`r`n", "`n"
$cargoVersion = (& cargo --version 2>&1 | Out-String).Trim()
$record = [ordered]@{
    schema                = 'myrmeon-release-desktop-build/1'
    status                = 'OK'
    product               = 'Myrmeon'
    executable            = [ordered]@{
        path_relative = $exeRelative
        sha256        = $exeHash
        bytes         = (Get-Item -LiteralPath $exe).Length
    }
    frontend              = [ordered]@{
        dir               = 'desktop/dist'
        files             = $frontendEntries.Count
        set_digest        = $frontendDigest
        sourcemaps        = 0
    }
    toolchain             = [ordered]@{
        rustc           = $rustcVv
        rustc_vv_sha256 = Get-PrivacySha256Text -Text $rustcVv
        cargo           = $cargoVersion
    }
    node                  = [ordered]@{ version = $nodeVersion; pnpm = $pnpmVersion }
    privacy               = [ordered]@{
        guard               = 'tools/privacy_guard.ps1'
        remap_env           = $privacy.EnvVar
        remap_prefix_count  = $privacy.PrefixCount
        remap_flag_count    = $privacy.FlagCount
        remap_flags_sha256  = $privacy.FlagsSha256
        remap_path_prefixes = @($privacy.PortableRemap)
        frontend_scan       = [ordered]@{ verdict = $distReport.verdict; blocking = $distReport.blocking_count; warnings = $distReport.warning_count }
        executable_scan     = [ordered]@{ verdict = $exeReport.verdict; blocking = $exeReport.blocking_count; warnings = $exeReport.warning_count }
    }
    build                 = [ordered]@{
        command       = 'pnpm build && pnpm tauri build --no-bundle (desktop/build-release.ps1)'
        frontend_log  = ('evidence/release/build/' + $tauriStep.StdoutLog)
        logs          = @('evidence/release/build/desktop-frontend.stdout.log',
                          'evidence/release/build/desktop-tauri-build.stdout.log')
        generated_at_utc = (Get-Date).ToUniversalTime().ToString('o')
    }
    publishing            = [ordered]@{ published = $false; note = 'local build output; publication is handled outside this wrapper' }
}
$recordPath = Join-Path $evidenceBuildDir 'desktop-build-record.json'
Write-JsonFile -Path $recordPath -Value $record
$recordHash = Get-PrivacySha256File -Path $recordPath
$summary = [ordered]@{
    status             = 'OK'
    executable         = $exeRelative
    executable_sha256  = $exeHash
    executable_bytes   = $record.executable.bytes
    frontend_set_digest = $frontendDigest
    desktop_build_record = 'evidence/release/build/desktop-build-record.json'
    desktop_build_record_sha256 = $recordHash
    privacy_scan       = 'PASS (frontend and executable)'
    package_with       = 'powershell -NoProfile -ExecutionPolicy Bypass -File tools\package_release.ps1 -DesktopExe ' + $exeRelative
}
Write-Output ($summary | ConvertTo-Json -Depth 8)
