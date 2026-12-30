# Disposable, loopback-only PostgreSQL exercise with an isolated shortcut directory.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$PgBin, [string]$ToolPath)
$ErrorActionPreference='Stop'
$PgBin=(Resolve-Path -LiteralPath $PgBin).Path
if (!$ToolPath) { $ToolPath="$PSScriptRoot\journal_database.ps1" }
$ToolPath=(Resolve-Path -LiteralPath $ToolPath).Path
. $ToolPath
Get-ChildItem Env: | Where-Object { $_.Name -match '^PG' } | ForEach-Object {
    Remove-Item -LiteralPath ('Env:' + $_.Name)
}
$env:LC_ALL='C'
$env:LANGUAGE='C'
$work=Join-Path ([IO.Path]::GetTempPath()) ('journal-login-test-'+[guid]::NewGuid().ToString('N'))
$stateRoot="$work\local state"
$fakeStartup="$work\mock startup"
$cluster="$work\test cluster"
$null=New-Item -ItemType Directory -Path $fakeStartup
$listener=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,0)
$listener.Start()
try { $testPort=$listener.LocalEndpoint.Port } finally { $listener.Stop() }
function Invoke-TestLogin([string]$Mode,[int]$Requested=$testPort) {
    Invoke-JournalLogin $Mode $ToolPath $stateRoot $fakeStartup $PgBin $cluster $Requested ''
}
function Assert-Refusal([scriptblock]$Body,[string]$Reason) {
    try { & $Body | Out-Null }
    catch {
        if ($_.Exception.Message -notlike "*$Reason*") { throw }
        "PASS refuse $Reason"
        return
    }
    throw "Expected refusal for $Reason"
}
function Stop-TestCluster {
    if ((Test-Path -LiteralPath "$cluster\postmaster.pid") -and
        (Get-JournalPath $cluster -Directory) -ieq "$work\test cluster") {
        & "$PgBin\pg_ctl.exe" stop -D $cluster -m fast -w | Out-Null
        if ($LASTEXITCODE) { throw 'Fixture shutdown failed.' }
    }
}
"Workspace $work"
try {
    & "$PgBin\initdb.exe" -D $cluster -A trust -U postgres --encoding=UTF8 --locale=C --no-sync | Out-Null
    if ($LASTEXITCODE) { throw 'Fixture init failed.' }
    Add-Content -LiteralPath "$cluster\postgresql.conf" -Encoding Ascii -Value ("listen_addresses='127.0.0.1'"+[Environment]::NewLine+"port=$testPort")
    Assert-Refusal { Invoke-TestLogin Enable } 'original running database'
    Start-JournalCluster $PgBin $cluster "$work\initial.log"
    Assert-Refusal { Invoke-TestLogin Enable ($testPort+1) } 'address, port or directory'
    $registration=Invoke-TestLogin Enable
    if (!$registration.registered -or $registration.database -ne 'Ready') { throw 'Registration failed.' }
    $same=Invoke-TestLogin Enable
    if (!$same.registered -or $same.started) { throw 'Registration is not idempotent.' }
    $original=(Get-Content "$cluster\postmaster.pid" -First 1)
    if ((Invoke-TestLogin Start).started -or (Get-Content "$cluster\postmaster.pid" -First 1) -ne $original) {
        throw 'Running server was replaced.'
    }
    'PASS running original retained'
    # Exercise a fresh shell with module auto-loading disabled. Use only the fixture.
    $probe = {
        param($toolFile,$statePath,$startupPath)
        Import-Module "$PSHOME\Modules\Microsoft.PowerShell.Management\Microsoft.PowerShell.Management.psd1"
        $PSModuleAutoLoadingPreference='None'
        . $toolFile
        $check=Invoke-JournalLogin Status $toolFile $statePath $startupPath '' '' 5432 ''
        if (!$check.registered -or $check.database -ne 'Ready') { throw 'Shortcut host failed.' }
    }
    $fresh=[PowerShell]::Create()
    try {
        $null=$fresh.AddScript($probe.ToString()).AddArgument("$stateRoot\journal_database.ps1").AddArgument($stateRoot).AddArgument($fakeStartup).Invoke()
        if ($fresh.HadErrors) { throw $fresh.Streams.Error[0] }
    } finally { $fresh.Dispose() }
    'PASS independent host without automatic module discovery'
    Stop-TestCluster
    if ((Invoke-TestLogin Status).database -ne 'Offline') { throw 'Expected stopped cluster.' }
    $saved=[IO.File]::ReadAllBytes("$stateRoot\database.json")
    Add-Content -LiteralPath "$stateRoot\database.json" -Value ' '
    Assert-Refusal { Invoke-TestLogin Start } 'binding changed'
    [IO.File]::WriteAllBytes("$stateRoot\database.json",$saved)
    $settings=[IO.File]::ReadAllBytes("$cluster\postgresql.conf")
    Add-Content -LiteralPath "$cluster\postgresql.conf" -Encoding Ascii -Value "listen_addresses='*'"
    Assert-Refusal { Invoke-TestLogin Start } 'address, port or directory'
    [IO.File]::WriteAllBytes("$cluster\postgresql.conf",$settings)
    if (Test-Path "$cluster\postmaster.pid") { throw 'Rejected registration started a server.' }
    $registeredLink=(New-Object -ComObject WScript.Shell).CreateShortcut("$fakeStartup\Myrmeon Journal Database.lnk")
    $boundDigest=($registeredLink.Arguments -split ' ')[-1]
    $copy="$stateRoot\journal_database.ps1"
    if ($boundDigest -cne (Get-JournalFileHash "$stateRoot\database.json") -or
        (Get-JournalFileHash $copy) -cne (Get-JournalFileHash $ToolPath)) { throw 'Shortcut mismatch.' }
    Assert-Refusal { Invoke-JournalLogin Start $copy $stateRoot $fakeStartup '' '' 5432 ('0'*64) } 'binding changed'
    $startup=Invoke-JournalLogin Start $copy $stateRoot $fakeStartup '' '' 5432 $boundDigest
    if (!$startup.started -or $startup.database -ne 'Ready') { throw 'Cold start failed.' }
    'PASS cold start of original database'
    $prior=(Get-Content "$cluster\postmaster.pid" -First 1)
    if ((Invoke-TestLogin Disable).registered -or (Get-ChildItem $fakeStartup -Filter '*.lnk')) { throw 'Disable failed.' }
    Assert-Refusal { Invoke-TestLogin Start } 'startup is disabled'
    if ((Get-Content "$cluster\postmaster.pid" -First 1) -ne $prior) { throw 'Disabling interrupted the server.' }
    'PASS removed own registration without stopping database'
} finally {
    Stop-TestCluster
}

