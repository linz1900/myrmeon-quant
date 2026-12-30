# Windows PowerShell 5.1. An offline installation handoff, never a drain receipt.
[CmdletBinding()]
param([string]$PlanHash, [switch]$CheckOnly)

$ErrorActionPreference = 'Stop'
function Read-HandoffJson($Path) { Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json }
function Get-HandoffHash($Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash }
function Write-HandoffJson($Path, $Value) {
    [IO.File]::WriteAllText($Path, (ConvertTo-Json -InputObject $Value -Depth 30), [Text.UTF8Encoding]::new($false))
}
function Get-HandoffEvidence($Lane, $Status) {
    $s = $Status
    $j = $s.journal
    $r = $s.responsibilities
    $stop = Read-HandoffJson "$Lane\service-stop.json"
    $replay = Read-HandoffJson "$Lane\service-status.recovery.json"
    $supervisor = Read-HandoffJson "$Lane\supervisor-report.json"
    if ($s.stopped -ne $true -or $s.gateway_stopped -ne $true -or $s.send_control -cne 'PARENT_STOP' -or
        $s.stop_durability -ne $true -or $s.journal_stop_durable -ne $true -or
        $s.stop_reason -cnotlike 'maintenance-upgrade-?*' -or $s.shutdown.phase -cne 'IDLE' -or
        $supervisor.state -cne 'BLOCKED' -or $supervisor.shutdown_active -ne $false -or
        $supervisor.shutdown_reason -cne 'CURRENT_DURABLE_STOP_REQUIRED' -or
        !$s.boot_namespace -or $supervisor.boot_namespace -cne $s.boot_namespace -or
        !$s.writer_instance_id -or $supervisor.components.service.writer_instance_id -cne $s.writer_instance_id -or
        $supervisor.components.service.pid -ne $s.pid -or $s.pid -le 0 -or
        $stop.schema -cne 'myrmeon-stop-revoke/1' -or $stop.type -cne 'STOP' -or
        $stop.writer_state -cne 'LANE_GATE_CLOSED' -or $stop.reason -cne $s.stop_reason -or
        !$s.effective_stop_command_id -or $stop.command_id -cne $s.effective_stop_command_id -or
        !$s.scope -or $stop.scope -cne $s.scope -or $stop.mode -cne $s.mode -or
        !$s.risk_domain -or $stop.risk_domain -cne $s.risk_domain -or
        ($stop.account_id -and $stop.account_id -cne $s.account_id) -or
        $s.auth_generation -le 0 -or $stop.auth_generation -ne $s.auth_generation -or
        $stop.economic_stop_sequence -ne $s.economic_stop_sequence -or
        $s.economic_stop_sequence -le 0 -or $s.economic_stop_sequence -gt $s.seq) {
        throw 'Maintenance identity changed or stop not confirmed.'
    }
    if ($s.gateway_in_flight -ne 0 -or $s.historical_order_read_pending -ne $false -or
        $s.unresolved_settlement -ne $false -or $s.pending_events -ne 0 -or
        $s.core_pending_events -ne 0 -or $s.journal_deferred_batches -ne 0 -or
        $r.sending_stopped -ne $true -or $r.stop_durable -ne $true -or $r.settlement_pending -ne $false -or
        $r.pending_installations -ne 0 -or $r.pending_fills -ne 0 -or $r.terminal_missing -ne 0 -or
        $s.financial_reconciliation.unclaimed_count -ne 0 -or
        $s.financial_reconciliation.terminal_missing_detail_count -ne 0 -or
        $r.order_count -ne $s.open_orders -or $r.order_count -ne @($r.orders).Count -or
        $r.unknown_count -ne $r.order_count -or $r.order_count -lt 1 -or !@($r.reserved).Count) {
        throw 'Outstanding work or incomplete order evidence.'
    }
    foreach ($order in $r.orders) {
        if (!$order.order_id -or $order.state -cne 'UNKNOWN' -or $null -eq $order.reserved_cash -or
            $null -eq $order.reserved_qty -or $null -eq $order.reserved_fee) { throw 'Missing hold details.' }
    }
    if ($s.writer_epoch -le 0 -or $j.epoch -ne $s.writer_epoch -or $j.integrity_fault -or
        $j.pending_bytes -ne 0 -or $j.retained_events -ne 0 -or $j.produced_prefix -ne $s.seq -or
        $j.received_prefix -ne $s.seq -or $j.durable_prefix -ne $s.seq -or $r.journal_durable -ne $s.seq -or
        $r.economic_sequence -ne $s.seq -or $j.durable_digest -notmatch '^[a-f0-9]{64}$' -or
        $replay.current_epoch -ne $s.writer_epoch -or $replay.writer_instance_id -cne $s.writer_instance_id -or
        $replay.durable_digest -cne $j.durable_digest -or $replay.verified_durable_prefix -ne $s.seq -or
        $replay.durable_prefix -ne $s.seq -or $replay.unresolved_fills -ne 0) { throw 'Durable prefix mismatch.' }
    [ordered]@{
        stop = Get-HandoffHash "$Lane\service-stop.json"
        recovery = Get-HandoffHash "$Lane\service-status.recovery.json"
        writer = $s.writer_instance_id
        epoch = $s.writer_epoch
        boot = $s.boot_namespace
        pid = $s.pid
        supervisor = $supervisor.pid
        journal = $supervisor.components.journal.pid
        sequence = $s.seq
        digest = $j.durable_digest
        orders = $r.orders
        reserved = $r.reserved
        positions = $r.position_count
    } | ConvertTo-Json -Depth 20 -Compress
}

function Assert-HandoffSnapshot($Plan) {
    $actual = Get-HandoffEvidence $Plan.lane (Read-HandoffJson "$($Plan.lane)\service-status.json")
    if ($actual -cne $Plan.evidence) { throw 'Order, hold or writer evidence changed. Review required.' }
    if ((Get-HandoffHash $Plan.profile) -cne $Plan.profileHash) { throw 'Profile changed.' }
}

function Assert-HandoffOffline($Plan) {
    $owners = Get-Process -Name 'myrmeon','myrmeon-supervisor','myrmeon-trading-service','myrmeon-journal',
        'myrmeon-strategy-worker','myrmeon-reader','myrmeon-sim-venue','myrmeon-paper-exit' -ErrorAction SilentlyContinue
    foreach ($owner in $owners) {
        if (!$owner.Path -or $owner.Path.StartsWith(($Plan.prefix + '\'), [StringComparison]::OrdinalIgnoreCase)) {
            throw 'Original installation still in use. No process was terminated.'
        }
    }
    $pin = [IO.File]::Open("$($Plan.prefix)\current.json", 'Open', 'Read', 'None')
    $pin.Dispose()
}

function Invoke-ColdHandoff($Plan, $Directory, [switch]$Check, [switch]$InstallOnly) {
    $currentFile = Join-Path $Plan.prefix 'current.json'
    $installer = Join-Path $Directory 'install_release.ps1'
    $archive = Join-Path $Directory 'release.zip'
    if ((Get-HandoffHash $archive) -cne $Plan.archiveHash -or
        (Get-HandoffHash $installer) -cne $Plan.installerHash -or
        (Get-HandoffHash $currentFile) -cne $Plan.currentHash -or
        (Test-Path -LiteralPath "$($Plan.prefix)\selection.pending.json") -or
        (Get-HandoffHash $Plan.shortcut) -cne $Plan.linkHash) { throw 'Installation inputs changed.' }
    Assert-HandoffSnapshot $Plan
    Assert-HandoffOffline $Plan
    if ($Check) { return }
    Get-ChildItem Env: | Where-Object { $_.Name -match '^(MYRMEON_|PG)' } | ForEach-Object {
        Remove-Item -LiteralPath ('Env:' + $_.Name)
    }
    $env:PYTHONUTF8 = '1'
    $env:PYTHONDONTWRITEBYTECODE = '1'
    $env:Path = (Split-Path -Parent (Read-HandoffJson $Plan.profile).Python) + ';' + $env:Path
    $out = Join-Path $Directory 'install.json'
    $err = Join-Path $Directory 'install.err'
    $shell = Join-Path $PSHOME 'powershell.exe'
    & $shell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $installer -PackagePath $archive -Prefix $Plan.prefix -Tag $Plan.tag > $out 2> $err
    if ($LASTEXITCODE -ne 0) { throw 'Installer rejected the switch. Inspect install.err.' }
    $result = Get-Content -LiteralPath $out -Raw | ConvertFrom-Json
    $current = Read-HandoffJson $currentFile
    if (!$result.ok -or $result.smoke.verdict -cne 'PASS' -or $result.source.sha256 -ne $Plan.archiveHash -or
        $current.tag -cne $Plan.tag -or $current.version -cne '2.5.0' -or
        $current.slot_id -cne $result.current.slot_id -or $current.dir -cne $result.node -or
        $current.dir -cne ("versions/2.5.0-" + $Plan.tag + "-g" + $current.slot_id)) { throw 'Unexpected installed slot.' }
    $desktop = Join-Path (Join-Path $Plan.prefix $current.dir) 'desktop'
    $exe = Join-Path $desktop 'Myrmeon.exe'
    if ((Get-HandoffHash $exe) -ne $Plan.desktopHash) { throw 'Installed desktop hash mismatch.' }
    Assert-HandoffSnapshot $Plan
    Assert-HandoffOffline $Plan
    if ((Get-HandoffHash $Plan.shortcut) -cne $Plan.linkHash) { throw 'Shortcut changed during installation.' }
    $wsh = New-Object -ComObject WScript.Shell
    $link = $wsh.CreateShortcut($Plan.shortcut)
    if ($link.TargetPath -ine $Plan.oldDesktop -or $link.Arguments) { throw 'Unexpected shortcut target.' }
    $link.TargetPath = $exe
    $link.WorkingDirectory = $desktop
    $link.IconLocation = "$exe,0"
    $link.Save()
    if ($wsh.CreateShortcut($Plan.shortcut).TargetPath -ine $exe) { throw 'Shortcut update unconfirmed.' }
    Write-HandoffJson "$Directory\installed.json" ([ordered]@{ desktop=$exe; smoke='PASS'; holds='UNCHANGED'; exit='NO_DRAIN_RECEIPT' })
    if ($InstallOnly) { return }
    $process = Start-Process -FilePath $exe -WorkingDirectory $desktop -WindowStyle Normal -PassThru
    for ($i=0; $i -lt 90; $i++) {
        Start-Sleep -Seconds 1
        $process.Refresh()
        if ($process.HasExited) { break }
        if ($process.Path -ieq $exe -and $process.MainWindowTitle -eq 'Myrmeon Quant' -and $process.Responding) {
            Write-HandoffJson "$Directory\window.json" ([ordered]@{ pid=$process.Id; desktop=$exe; title=$process.MainWindowTitle })
            return
        }
    }
    throw 'Installation succeeded but the window was not confirmed.'
}

if ($MyInvocation.InvocationName -eq '.') { return }
try {
    $path = Join-Path $PSScriptRoot 'handoff.json'
    if (!$PlanHash -or (Get-HandoffHash $path) -cne $PlanHash) { throw 'Handoff plan changed.' }
    $plan = Read-HandoffJson $path
    if ((Get-HandoffHash $PSCommandPath) -cne $plan.toolHash) { throw 'Upgrade helper changed.' }
    Invoke-ColdHandoff $plan $PSScriptRoot -Check:$CheckOnly
} catch {
    if (!$CheckOnly) {
        $message = $_.Exception.Message
        [IO.File]::WriteAllText("$PSScriptRoot\error.txt", $message)
        (New-Object -ComObject WScript.Shell).Popup("$message`r`n$PSScriptRoot", 0, 'Myrmeon 2.5.0', 48) | Out-Null
    }
    throw
}

