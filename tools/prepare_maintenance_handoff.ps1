# Prepare a local, user-owned upgrade bundle. Registration is a separate opt-in.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Directory,
    [Parameter(Mandatory)][string]$Prefix,
    [Parameter(Mandatory)][string]$Lane,
    [Parameter(Mandatory)][string]$PackagePath,
    [Parameter(Mandatory)][string]$ArchiveHash,
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][string]$Shortcut
)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\maintenance_handoff.ps1"
if ($Tag -notmatch '^[a-z0-9][a-z0-9.-]{0,48}$' -or (Test-Path -LiteralPath $Directory)) { throw 'Invalid or occupied handoff.' }
$profileFile = Join-Path $env:LOCALAPPDATA 'Myrmeon\desktop-entry-v1.json'
$profileEntry = Read-HandoffJson $profileFile
$root = [IO.Path]::GetFullPath((Join-Path $profileEntry.ConfigRoot 'personal'))
$Lane = (Resolve-Path -LiteralPath $Lane).Path
$Prefix = (Resolve-Path -LiteralPath $Prefix).Path
if (!$Lane.StartsWith("$root\live\", [StringComparison]::OrdinalIgnoreCase) -or
    !(Test-Path -LiteralPath $profileEntry.Python -PathType Leaf) -or !(Test-Path -LiteralPath $profileEntry.DataRoot -PathType Container)) {
    throw 'Profile does not match the original lane.'
}
$selector = Join-Path $Prefix 'current.json'
$currentHash = Get-HandoffHash $selector
$selected = Read-HandoffJson $selector
if ($selected.dir -cnotmatch '^versions/[a-zA-Z0-9][a-zA-Z0-9_.-]+$' -or $selected.tag -eq $Tag) { throw 'Unexpected original selector.' }
$oldSlot = Join-Path $Prefix $selected.dir
$oldDesktop = Join-Path $oldSlot 'desktop\Myrmeon.exe'
$originalLink = (New-Object -ComObject WScript.Shell).CreateShortcut($Shortcut)
if ($originalLink.TargetPath -ine $oldDesktop -or $originalLink.Arguments) { throw 'Original shortcut mismatch.' }
$env:MYRMEON_OPERATOR_ROOT = $root
$raw = & "$oldSlot\bin\myrmeon-control.exe" --config "$Lane\control.json" --action status
if ($LASTEXITCODE -ne 0) { throw 'Live read unavailable.' }
$evidence = Get-HandoffEvidence $Lane ($raw | ConvertFrom-Json)
$owner = $evidence | ConvertFrom-Json
foreach ($pair in @(@($owner.pid,'trading-service'), @($owner.supervisor,'supervisor'), @($owner.journal,'journal'))) {
    if ((Get-Process -Id $pair[0]).Path -ine "$oldSlot\bin\myrmeon-$($pair[1]).exe") { throw 'Wrong process image.' }
}
$null = New-Item -ItemType Directory -Path $Directory
Copy-Item -LiteralPath $PackagePath -Destination "$Directory\release.zip"
if ((Get-HandoffHash "$Directory\release.zip") -ne $ArchiveHash) { throw 'Archive changed.' }
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zipFile = [IO.Compression.ZipFile]::OpenRead("$Directory\release.zip")
try {
    [IO.Compression.ZipFileExtensions]::ExtractToFile($zipFile.GetEntry('scripts/install_release.ps1'), "$Directory\install_release.ps1")
    $stream = $zipFile.GetEntry('desktop/Myrmeon.exe').Open()
    try { $desktopHash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash } finally { $stream.Dispose() }
} finally { $zipFile.Dispose() }
Copy-Item -LiteralPath "$PSScriptRoot\maintenance_handoff.ps1" -Destination "$Directory\apply.ps1"
Copy-Item -LiteralPath $Shortcut -Destination "$Directory\original.lnk"
Copy-Item -LiteralPath $selector -Destination "$Directory\original-current.json"
Copy-Item -LiteralPath "$Lane\service-stop.json" -Destination "$Directory\original-stop.json"
$plan = [ordered]@{
    prefix=$Prefix; tag=$Tag; lane=$Lane; evidence=$evidence; profile=$profileFile; oldDesktop=$oldDesktop
    shortcut=$Shortcut; linkHash=Get-HandoffHash "$Directory\original.lnk"; profileHash=Get-HandoffHash $profileFile
    currentHash=$currentHash; archiveHash=$ArchiveHash.ToUpperInvariant(); desktopHash=$desktopHash
    toolHash=Get-HandoffHash "$Directory\apply.ps1"; installerHash=Get-HandoffHash "$Directory\install_release.ps1"
}
Assert-HandoffSnapshot $plan
if ((Get-HandoffHash "$Directory\original-current.json") -cne $currentHash -or
    (Get-HandoffHash "$Directory\original-stop.json") -cne $owner.stop) { throw 'Snapshot changed.' }
Write-HandoffJson "$Directory\handoff.json" $plan
Get-HandoffHash "$Directory\handoff.json"

