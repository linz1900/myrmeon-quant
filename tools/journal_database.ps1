# Opt-in startup for a running, loopback-only PostgreSQL 16 journal cluster.
# The installer never invokes this script. No account or trading settings are read.
[CmdletBinding()]
param(
    [ValidateSet('Enable','Disable','Status','Start')][string]$Action = 'Status',
    [string]$BinDirectory, [string]$DataDirectory,
    [ValidateRange(1,65535)][int]$Port = 5432,
    [string]$ExpectedBinding
)
$ErrorActionPreference = 'Stop'
# A shortcut can inherit the module search path of a different PowerShell edition.
# Load the current host's file hashing and JSON commands before doing any work.
Import-Module -Name "$PSHOME\Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1" -ErrorAction Stop

function Get-JournalPath([string]$Path, [switch]$Directory) {
    if ($Path -notmatch '^[A-Za-z]:[\\/]' -or $Path.Substring(2) -match '[:"]') {
        throw 'A local absolute path is required.'
    }
    $item = Get-Item -LiteralPath ([IO.Path]::GetFullPath($Path)) -Force
    if ($item.PSIsContainer -ne $Directory.IsPresent) { throw 'Unexpected file type.' }
    $full = $item.FullName
    while ($item) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Linked paths are not supported.' }
        if ($item.PSIsContainer) { $item = $item.Parent } else { $item = $item.Directory }
    }
    return $full
}

function Get-JournalFileHash([string]$Path) {
    return (Get-FileHash -LiteralPath (Get-JournalPath $Path) -Algorithm SHA256).Hash
}

function Get-JournalIdentity([string]$Bin, [string]$Data, [int]$TargetPort) {
    if ((Get-Content -LiteralPath (Get-JournalPath "$Data\PG_VERSION") -Raw).Trim() -cne '16') {
        throw 'Expected an existing PostgreSQL 16 database.'
    }
    $null = Get-JournalPath "$Data\global\pg_control"
    $info = & "$Bin\pg_controldata.exe" -D $Data
    $id = @($info | Where-Object { $_ -cmatch '^Database system identifier:\s+\d+$' })
    if ($LASTEXITCODE -ne 0 -or $id.Count -ne 1) { throw 'Cannot identify the database.' }
    # Check effective settings, including includes and ALTER SYSTEM, before any start.
    $values = @{}
    foreach ($field in 'data_directory','listen_addresses','port') {
        $value = & "$Bin\postgres.exe" -D $Data -C $field
        if ($LASTEXITCODE -ne 0 -or $value -isnot [string]) { throw 'Cannot verify database configuration.' }
        $values[$field] = $value.Trim()
    }
    if ($values.listen_addresses -cne '127.0.0.1' -or $values.port -cne [string]$TargetPort -or
        (Get-JournalPath $values.data_directory -Directory) -ine $Data) {
        throw 'Configured database address, port or directory changed.'
    }
    return ($id[0] -replace '^.*:\s+', '')
}

function Get-JournalState([string]$Bin, [string]$Data, [int]$TargetPort) {
    & "$Bin\pg_ctl.exe" status -D $Data | Out-Null
    if ($LASTEXITCODE -eq 3) { return 'Offline' }
    if ($LASTEXITCODE -ne 0) { throw 'Unknown database status.' }
    $record = Get-Content -LiteralPath (Get-JournalPath "$Data\postmaster.pid") -Encoding UTF8
    if ($record.Count -lt 8 -or $record[0] -notmatch '^[1-9][0-9]*$' -or
        (Get-JournalPath $record[1] -Directory) -ine $Data -or $record[3] -cne [string]$TargetPort -or
        $record[5] -cne '127.0.0.1' -or $record[7].Trim() -cne 'ready' -or
        (Get-Process -Id ([int]$record[0])).Path -ine "$Bin\postgres.exe") {
        throw 'The running database does not match the selected cluster.'
    }
    & "$Bin\pg_isready.exe" -h 127.0.0.1 -p $TargetPort -t 3 -q
    if ($LASTEXITCODE -ne 0) { throw 'The original database is not accepting connections.' }
    return 'Ready'
}

function Start-JournalCluster([string]$Bin, [string]$Data, [string]$Log) {
    # pg_ctl leaves postgres running. Never pipe a descendant's output or wait
    # on its entire process tree when checking the bootstrap process.
    $arguments = 'start -D "' + $Data + '" -l "' + $Log + '" -w -t 45'
    $proc = Start-Process -FilePath "$Bin\pg_ctl.exe" -ArgumentList $arguments -WindowStyle Hidden -PassThru
    try {
        $null = $proc.Handle
        $proc.WaitForExit()
        if ($proc.ExitCode -ne 0) { throw 'Database did not start. Inspect postgres.log.' }
    } finally { $proc.Dispose() }
}

function Invoke-JournalLogin {
    param([string]$Operation, [string]$Tool, [string]$StateDir, [string]$StartupDir,
          [string]$Bin, [string]$Data, [int]$TargetPort, [string]$Expected)
    if ($Expected -and $Operation -ne 'Start') { throw 'Invalid login operation.' }
    $startup = Get-JournalPath $StartupDir -Directory
    $link = Join-Path $startup 'Myrmeon Journal Database.lnk'
    $binding = Join-Path $StateDir 'database.json'
    $resident = Join-Path $StateDir 'journal_database.ps1'
    $ps = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'
    $argsPrefix = '-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "' + $resident + '" -Action Start -ExpectedBinding '
    $wsh = New-Object -ComObject WScript.Shell
    $enabled = Test-Path -LiteralPath $link
    if ($enabled) {
        $existing = $wsh.CreateShortcut((Get-JournalPath $link))
        if ($existing.TargetPath -ine $ps -or !$existing.Arguments.StartsWith($argsPrefix, [StringComparison]::Ordinal) -or
            $existing.Arguments.Substring($argsPrefix.Length) -cnotmatch '^[A-F0-9]{64}$') {
            throw 'An unrelated startup entry occupies this name.'
        }
        if ($Operation -eq 'Disable') {
            Remove-Item -LiteralPath $link
            return [ordered]@{ registered=$false; database='Unchanged' }
        }
        $digest = Get-JournalFileHash $binding
        if ($existing.Arguments -cne ($argsPrefix + $digest) -or ($Expected -and $Expected -cne $digest)) {
            throw 'The registered database binding changed.'
        }
        $record = Get-Content -LiteralPath $binding -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($record.schema -cne 'myrmeon-journal-login/1' -or
            $record.script -cne (Get-JournalFileHash $resident)) { throw 'Invalid login tool or binding.' }
        if ($Operation -eq 'Enable' -and ((Get-JournalPath $Bin -Directory) -ine $record.bin -or
            (Get-JournalPath $Data -Directory) -ine $record.data -or $TargetPort -ne $record.port -or
            (Get-JournalFileHash $Tool) -cne $record.script)) {
            throw 'Disable the previous binding before changing it.'
        }
        $Bin = $record.bin
        $Data = $record.data
        $TargetPort = [int]$record.port
    } elseif ($Operation -eq 'Start' -or $Expected) {
        throw 'Database startup is disabled.'
    } elseif ($Operation -ne 'Enable') {
        return [ordered]@{ registered=$false; database='Unchecked' }
    }
    $Bin = Get-JournalPath $Bin -Directory
    $Data = Get-JournalPath $Data -Directory
    $hashes = [ordered]@{}
    foreach ($name in 'postgres.exe','pg_ctl.exe','pg_controldata.exe','pg_isready.exe') {
        $hashes[$name] = Get-JournalFileHash "$Bin\$name"
        if ($enabled -and $record.tools.$name -cne $hashes[$name]) { throw 'Database tools changed.' }
    }
    $id = Get-JournalIdentity $Bin $Data $TargetPort
    if ($enabled -and $record.system_id -cne $id) { throw 'Database identity mismatch.' }
    $state = Get-JournalState $Bin $Data $TargetPort
    $started = $false
    if (!$enabled) {
        if ($state -ne 'Ready') { throw 'Register only the original running database.' }
        [void][IO.Directory]::CreateDirectory($StateDir)
        $null = Get-JournalPath $StateDir -Directory
        foreach ($file in $resident,$binding) {
            if (Test-Path -LiteralPath $file) { $null = Get-JournalPath $file }
        }
        $plan = [ordered]@{
            schema='myrmeon-journal-login/1'; script=Get-JournalFileHash $Tool; bin=$Bin
            data=$Data; port=$TargetPort; tools=$hashes; system_id=$id
        }
        if ($Tool -ine $resident) { [IO.File]::Copy($Tool, $resident, $true) }
        if ((Get-JournalFileHash $resident) -cne $plan.script) { throw 'Login tool copy mismatch.' }
        [IO.File]::WriteAllText($binding, ($plan | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
        $argsLine = $argsPrefix + (Get-JournalFileHash $binding)
        $entry = $wsh.CreateShortcut($link)
        $entry.TargetPath = $ps
        $entry.Arguments = $argsLine
        $entry.WorkingDirectory = $StateDir
        $entry.Description = 'Start only the configured local PostgreSQL journal database at sign-in.'
        $entry.WindowStyle = 7
        $entry.Save()
        $saved = $wsh.CreateShortcut($link)
        if ($saved.TargetPath -ine $ps -or $saved.Arguments -cne $argsLine) { throw 'Startup registration not confirmed.' }
    } elseif ($state -eq 'Offline' -and $Operation -eq 'Start') {
        # Refuse an unrelated server on the same port. No fallback and no initdb.
        & "$Bin\pg_isready.exe" -h 127.0.0.1 -p $TargetPort -t 2 -q
        if ($LASTEXITCODE -ne 2) { throw 'Database port is occupied or unverified.' }
        $log = Join-Path $StateDir 'postgres.log'
        if (Test-Path -LiteralPath $log) { $null = Get-JournalPath $log }
        Start-JournalCluster $Bin $Data $log
        $state = Get-JournalState $Bin $Data $TargetPort
        if ($state -ne 'Ready') { throw 'Database startup unconfirmed.' }
        $started = $true
    }
    return [ordered]@{ registered=$true; database=$state; port=$TargetPort; started=$started }
}

if ($MyInvocation.InvocationName -eq '.') { return }
# Do not use inherited connection settings. PG programs run in this script process.
Get-ChildItem Env: | Where-Object { $_.Name -match '^PG' } | ForEach-Object {
    Remove-Item -LiteralPath ('Env:' + $_.Name)
}
$env:LC_ALL='C'
$env:LANGUAGE='C'
$stateDir = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Myrmeon\JournalLogin'
$startupDir = [Environment]::GetFolderPath('Startup')
try {
    $result = Invoke-JournalLogin $Action $PSCommandPath $stateDir $startupDir $BinDirectory $DataDirectory $Port $ExpectedBinding
    $result | ConvertTo-Json -Compress
} finally {
    # A hidden sign-in invocation should leave an observable outcome. Include no
    # command output, database paths, connection settings or exception strings.
    if ($ExpectedBinding -and $Action -eq 'Start' -and (Test-Path -LiteralPath $stateDir)) {
        $receipt = Join-Path (Get-JournalPath $stateDir -Directory) 'last-login.json'
        if (Test-Path -LiteralPath $receipt) { $null = Get-JournalPath $receipt }
        $outcome = [ordered]@{
            checked_utc = [DateTime]::UtcNow.ToString('o')
            ready = ($result.database -eq 'Ready')
            started = ($result.started -eq $true)
        }
        [IO.File]::WriteAllText($receipt, ($outcome | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
    }
}

