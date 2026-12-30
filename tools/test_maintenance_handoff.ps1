# Requires a disposable installation under TEMP. Does not register or launch a desktop.
param([Parameter(Mandatory)][string]$Directory,[Parameter(Mandatory)][string]$Archive)
$ErrorActionPreference='Stop'
. "$PSScriptRoot\maintenance_handoff.ps1"
$dir = (Resolve-Path -LiteralPath $Directory).Path
if (!$dir.StartsWith(($env:TEMP.TrimEnd('\') + '\'), [StringComparison]::OrdinalIgnoreCase)) { throw 'Use a scratch installation.' }
$prefix = "$dir\installation"
$prior = Read-HandoffJson "$prefix\current.json"
if ($prior.tag -cne 'before') { throw 'Expected a disposable before slot.' }
$oldDesktop = Join-Path (Join-Path $prefix $prior.dir) 'desktop\Myrmeon.exe'
$fixture = "$dir\fixture"
$null=New-Item -ItemType Directory -Path $fixture
Copy-Item -LiteralPath $Archive -Destination "$fixture\release.zip"
Copy-Item -LiteralPath "$PSScriptRoot\install_release.ps1" -Destination "$fixture\install_release.ps1"
$fakeLink="$fixture\test.lnk"
$shortcut=(New-Object -ComObject WScript.Shell).CreateShortcut($fakeLink)
$shortcut.TargetPath=$oldDesktop
$shortcut.Save()
Write-HandoffJson "$fixture\profile.json" @{ Python='C:\Fixture\python.exe' }
Write-HandoffJson "$fixture\service-stop.json" @{
    schema='myrmeon-stop-revoke/1'; type='STOP'; writer_state='LANE_GATE_CLOSED'; reason='maintenance-upgrade-test'
    command_id='stopped'; scope='test'; mode='PAPER'; risk_domain='d'; auth_generation=2; economic_stop_sequence=7
}
Write-HandoffJson "$fixture\service-status.recovery.json" @{
    current_epoch=2; writer_instance_id='writer'; durable_digest=('a'*64); verified_durable_prefix=7; durable_prefix=7; unresolved_fills=0
}
Write-HandoffJson "$fixture\supervisor-report.json" @{
    pid=123; state='BLOCKED'; shutdown_active=$false; shutdown_reason='CURRENT_DURABLE_STOP_REQUIRED'; boot_namespace='new'
    components=@{service=@{pid=456;writer_instance_id='writer'};journal=@{pid=789}}
}
$status=@{
    stopped=$true;gateway_stopped=$true;send_control='PARENT_STOP';stop_durability=$true;journal_stop_durable=$true
    stop_reason='maintenance-upgrade-test';shutdown=@{phase='IDLE'};boot_namespace='new';writer_instance_id='writer'
    pid=456;effective_stop_command_id='stopped';scope='test';mode='PAPER';risk_domain='d';auth_generation=2;seq=7
    economic_stop_sequence=7;gateway_in_flight=0;historical_order_read_pending=$false;unresolved_settlement=$false
    pending_events=0;core_pending_events=0;journal_deferred_batches=0;open_orders=1;writer_epoch=2
    financial_reconciliation=@{unclaimed_count=0;terminal_missing_detail_count=0}
    responsibilities=@{
        sending_stopped=$true;stop_durable=$true;settlement_pending=$false;pending_installations=0;pending_fills=0
        terminal_missing=0;order_count=1;unknown_count=1;position_count=1;journal_durable=7;economic_sequence=7
        orders=@(@{order_id='a';state='UNKNOWN';reserved_cash='3';reserved_qty='0';reserved_fee='0'})
        reserved=@(@{asset='cash';amount='3'})
    }
    journal=@{epoch=2;pending_bytes=0;retained_events=0;produced_prefix=7;received_prefix=7;durable_prefix=7;durable_digest=('a'*64)}
}
$file="$fixture\service-status.json"
Write-HandoffJson $file $status
$plan = @{
    prefix=$prefix;tag='after';lane=$fixture;evidence=Get-HandoffEvidence $fixture (Read-HandoffJson $file)
    profile="$fixture\profile.json";profileHash=Get-HandoffHash "$fixture\profile.json";oldDesktop=$oldDesktop
    shortcut=$fakeLink;linkHash=Get-HandoffHash $fakeLink;currentHash=Get-HandoffHash "$prefix\current.json"
    archiveHash=Get-HandoffHash "$fixture\release.zip";desktopHash=Get-HandoffHash $oldDesktop
    installerHash=Get-HandoffHash "$fixture\install_release.ps1"
}
function Test-Refusal($Reason) {
    try { Invoke-ColdHandoff $plan $fixture -Check } catch {
        if ($_.Exception.Message -notlike "*$Reason*") { throw }
        Write-Output "PASS refusal $Reason"
        return
    }
    throw 'Unexpected approval.'
}
$status.responsibilities.reserved[0].amount='0'
Write-HandoffJson $file $status
Test-Refusal 'Order, hold'
$status.responsibilities.reserved[0].amount='3'
$status.gateway_in_flight=1
Write-HandoffJson $file $status
Test-Refusal 'Outstanding work'
$status.gateway_in_flight=0
Write-HandoffJson $file $status
$lock=[IO.File]::Open("$prefix\current.json",'Open','Read','Read')
try { Test-Refusal 'Open' } finally { $lock.Dispose() }
Invoke-ColdHandoff $plan $fixture -InstallOnly
if (!(Test-Path $oldDesktop) -or !(Test-Path "$fixture\installed.json")) { throw 'Missing slot.' }
'PASS verified install, retained old slot and hold, shortcut updated'

