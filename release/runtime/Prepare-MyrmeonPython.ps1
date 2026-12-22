[CmdletBinding()]
param(
    [string]$Python,
    [string]$VenvPath = (Join-Path $env:LOCALAPPDATA 'Myrmeon/python312'),
    [string]$WheelDirectory,
    [switch]$InstallMissing
)

$ErrorActionPreference = 'Stop'
$program = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$lock = Join-Path $program 'mcp/requirements.lock.txt'
$probe = Join-Path $PSScriptRoot 'probe_python_dependencies.py'
$venv = [IO.Path]::GetFullPath($VenvPath)
$venvPython = Join-Path $venv 'Scripts/python.exe'
$marker = Join-Path $venv '.myrmeon-venv'
$runtimeCheck = 'import platform,struct,sys; raise SystemExit(0 if sys.implementation.name == ''cpython'' and sys.version_info[:2] == (3,12) and struct.calcsize(''P'') == 8 and platform.machine().lower() in (''amd64'',''x86_64'') else 1)'

function Test-MyrmeonRuntime([string]$Executable) {
    if (-not (Test-Path -LiteralPath $Executable -PathType Leaf) -or $Executable -match '[/\\]Microsoft[/\\]WindowsApps[/\\]') { return $false }
    & $Executable -I -B -c $runtimeCheck 2>$null | Out-Null
    return $LASTEXITCODE -eq 0
}

function Test-MyrmeonVenv([string]$Executable) {
    if (-not (Test-MyrmeonRuntime $Executable)) { return $false }
    & $Executable -I -B $probe $lock 2>$null | Out-Null
    return $LASTEXITCODE -eq 0
}

if ($Python) {
    $selected = (Resolve-Path -LiteralPath $Python).Path
    if (-not (Test-MyrmeonRuntime $selected)) { throw 'The selected interpreter must be x64 CPython 3.12.' }
    if (Test-MyrmeonVenv $selected) { Write-Output $selected; return }
    if (Test-MyrmeonVenv $venvPython) { Write-Output (Resolve-Path -LiteralPath $venvPython).Path; return }
} else {
    $active = if ($env:VIRTUAL_ENV) { Join-Path $env:VIRTUAL_ENV 'Scripts/python.exe' }
    $existing = if ($PSBoundParameters.ContainsKey('VenvPath')) { @($venvPython) } else { @($active, $venvPython) }
    foreach ($candidate in $existing) {
        if ($candidate -and (Test-MyrmeonVenv $candidate)) {
            Write-Output (Resolve-Path -LiteralPath $candidate).Path
            return
        }
    }
}

if (-not $InstallMissing) {
    throw 'No compatible venv with the locked dependencies was found. Choose an existing venv with -Python, or authorize -InstallMissing for a dedicated -VenvPath.'
}

if (Test-Path -LiteralPath $venvPython -PathType Leaf) {
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf) -or
        (Get-Content -LiteralPath $marker -Raw).Trim() -cne 'myrmeon-python-venv/1' -or
        -not (Test-MyrmeonRuntime $venvPython)) {
        throw 'Choose a fresh -VenvPath. The existing environment is outside Myrmeon dependency installation.'
    }
} else {
    if (Test-Path -LiteralPath $venv) { throw 'Choose a new directory for the dedicated Myrmeon venv.' }
    if (-not $selected) {
        $launcher = Get-Command py.exe -ErrorAction SilentlyContinue
        if ($launcher) {
            $registered = & $launcher.Source -3.12 -B -c 'import sys; print(sys.executable)' 2>$null
            if ($LASTEXITCODE -eq 0 -and (Test-MyrmeonRuntime $registered)) { $selected = $registered }
        }
        if (-not $selected) {
            $command = Get-Command python.exe -ErrorAction SilentlyContinue
            if ($command -and (Test-MyrmeonRuntime $command.Source)) { $selected = $command.Source }
        }
    }
    if (-not $selected) { throw 'Install x64 CPython 3.12 or supply its existing executable with -Python.' }
    & $selected -B -m venv $venv | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Creating the dedicated Myrmeon Python environment failed.' }
    [IO.File]::WriteAllText($marker, "myrmeon-python-venv/1`n")
}

$pipArgs = @('-m', 'pip', 'install', '--only-binary=:all:')
if ($WheelDirectory) {
    $wheels = (Resolve-Path -LiteralPath $WheelDirectory).Path
    $pipArgs += @('--no-index', '--find-links', $wheels)
}
& $venvPython @pipArgs '-r' $lock | Out-Host
if ($LASTEXITCODE -ne 0 -or -not (Test-MyrmeonVenv $venvPython)) {
    throw 'The dedicated venv does not satisfy the Myrmeon Python dependency lock.'
}
Write-Output (Resolve-Path -LiteralPath $venvPython).Path
