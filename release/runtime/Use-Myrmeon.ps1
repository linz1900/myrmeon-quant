[CmdletBinding()]
param(
    [string]$DataRoot = (Join-Path $env:LOCALAPPDATA 'Myrmeon/data'),
    [string]$ConfigRoot = (Join-Path $env:LOCALAPPDATA 'Myrmeon/config'),
    [string]$Principal = 'local-research',
    [string]$Lane,
    [string]$Python,
    [string]$StorageConfig,
    [switch]$Initialize,
    [switch]$EnableLocalResearch,
    [switch]$InstallParentSkill
)
$myrmeonProgramPath = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$myrmeonDataPath = [IO.Path]::GetFullPath($DataRoot)
$myrmeonConfigPath = [IO.Path]::GetFullPath($ConfigRoot)
$myrmeonRuntimePath = Join-Path $myrmeonConfigPath 'runtime'
if ($EnableLocalResearch -and $Lane) {
    throw 'Enable local research on the workspace without selecting a trading lane.'
}
foreach ($myrmeonConfiguredRoot in @($myrmeonDataPath, $myrmeonConfigPath)) {
    if ($myrmeonConfiguredRoot.TrimEnd('\') -ieq $myrmeonProgramPath.TrimEnd('\') -or
        $myrmeonConfiguredRoot.StartsWith($myrmeonProgramPath.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw "Choose configuration and data locations outside the program directory."
    }
}
$myrmeonControlPath = Join-Path $myrmeonConfigPath 'control.json'
$myrmeonApprovalPath = Join-Path $myrmeonConfigPath 'approvals.json'
$myrmeonStoragePath = if ($StorageConfig) { (Resolve-Path -LiteralPath $StorageConfig -ErrorAction Stop).Path }
    else { Join-Path $myrmeonConfigPath 'storage.json' }
$myrmeonSchemas = [ordered]@{
    'grants.json'           = 'myrmeon-mcp-grants/1'
    'approvals.json'        = 'myrmeon-mcp-approvals/1'
    'research-catalog.json' = 'myrmeon-research-catalog/1'
    'backtest-presets.json' = 'myrmeon-mcp-backtest-presets/1'
}
foreach ($myrmeonDocument in $myrmeonSchemas.GetEnumerator()) {
    # A connection does not require the operator catalog or backtest presets.
    if (-not $Initialize -and $myrmeonDocument.Key -in @('research-catalog.json','backtest-presets.json','approvals.json')) { continue }
    $myrmeonFile = Join-Path $myrmeonConfigPath $myrmeonDocument.Key
    if (Test-Path -LiteralPath $myrmeonFile -PathType Leaf) {
        $myrmeonSettings = Get-Content -Raw -Encoding UTF8 -LiteralPath $myrmeonFile | ConvertFrom-Json -ErrorAction Stop
        if ($myrmeonSettings.schema -cne $myrmeonDocument.Value) {
            throw "Select a fresh ConfigRoot for this Myrmeon edition. Incompatible configuration: $($myrmeonDocument.Key)."
        }
    }
}
if ($Lane) {
    $myrmeonLanePath = (Resolve-Path -LiteralPath $Lane).Path
    $myrmeonControlPath = Join-Path $myrmeonLanePath 'control.json'
    $myrmeonLaneControl = Get-Content -Raw -Encoding UTF8 -LiteralPath $myrmeonControlPath | ConvertFrom-Json -ErrorAction Stop
    if ($myrmeonLaneControl.principal -eq 'private-operator') {
        throw 'Personal workbench controls cannot be assigned to an Agent. Select a separately delegated lane.'
    }
    if (-not $PSBoundParameters.ContainsKey('Principal')) {
        $Principal = $myrmeonLaneControl.principal
    }
    if ($Principal -cne $myrmeonLaneControl.principal) {
        throw 'Selected principal differs from the prepared lane principal.'
    }
    if ($myrmeonLaneControl.mode -eq 'PAPER') {
        $myrmeonLaneApproval = Join-Path $myrmeonLanePath 'approvals.json'
        if (Test-Path -LiteralPath $myrmeonLaneApproval -PathType Leaf) {
            $myrmeonApprovalPath = $myrmeonLaneApproval
        }
    }
}
if ($Initialize) {
    foreach ($myrmeonDirectory in @($myrmeonDataPath,$myrmeonConfigPath,
            (Join-Path $myrmeonRuntimePath 'logs'),
            (Join-Path $myrmeonDataPath 'raw'),(Join-Path $myrmeonDataPath 'history'),
            (Join-Path $myrmeonDataPath 'research-memory/markets'),
            (Join-Path $myrmeonDataPath 'research-memory/strategies'))) {
        [void][IO.Directory]::CreateDirectory($myrmeonDirectory)
    }
    $rsiSetup = Join-Path $myrmeonProgramPath 'mcp/myrmeon_rsi.py'
    if ($Python) { & $Python $rsiSetup $myrmeonDataPath }
    elseif (Get-Command py -ErrorAction SilentlyContinue) { & py -3.12 $rsiSetup $myrmeonDataPath }
    else { & python $rsiSetup $myrmeonDataPath }
    if ($LASTEXITCODE -ne 0) { throw 'Myrmeon research workspace initialization failed.' }
    $myrmeonGeneralNotes = Join-Path $myrmeonDataPath 'research-memory/GENERAL.md'
    if (-not [IO.File]::Exists($myrmeonGeneralNotes)) {
        try {
            $myrmeonNotesStream = [IO.File]::Open($myrmeonGeneralNotes, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
            try {
                $myrmeonNotesBytes = [Text.Encoding]::UTF8.GetBytes("# General research memory`n")
                $myrmeonNotesStream.Write($myrmeonNotesBytes, 0, $myrmeonNotesBytes.Length)
            } finally {
                $myrmeonNotesStream.Dispose()
            }
        } catch [IO.IOException] {
            if (-not [IO.File]::Exists($myrmeonGeneralNotes)) { throw }
        }
    }
    foreach ($myrmeonTemplate in @('research-catalog.json','backtest-presets.json','grants.json','approvals.json','storage.json')) {
        $myrmeonConfigFile = Join-Path $myrmeonConfigPath $myrmeonTemplate
        if (Test-Path -LiteralPath $myrmeonConfigFile) { continue }
        $myrmeonTemplatePath = switch ($myrmeonTemplate) {
            'grants.json' { Join-Path $myrmeonProgramPath 'config/grants.example.json' }
            'approvals.json' { Join-Path $myrmeonProgramPath 'config/approvals.example.json' }
            'storage.json' { Join-Path $myrmeonProgramPath 'config/storage.example.json' }
            default { Join-Path $myrmeonProgramPath ('mcp/' + $myrmeonTemplate) }
        }
        if ($myrmeonTemplate -eq 'grants.json') {
            $myrmeonGrant = Get-Content -Raw -Encoding UTF8 -LiteralPath $myrmeonTemplatePath | ConvertFrom-Json
            $myrmeonGrant.principal = $Principal
            $myrmeonGrantBytes = [Text.Encoding]::UTF8.GetBytes(($myrmeonGrant | ConvertTo-Json -Depth 4))
            $myrmeonGrantStream = [IO.File]::Open($myrmeonConfigFile, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
            try {
                $myrmeonGrantStream.Write($myrmeonGrantBytes, 0, $myrmeonGrantBytes.Length)
            } finally {
                $myrmeonGrantStream.Dispose()
            }
        } else {
            [IO.File]::Copy($myrmeonTemplatePath, $myrmeonConfigFile, $false)
        }
    }
}
if ($Initialize -and -not $StorageConfig) {
    # Register the real data directories in storage.json so inventory works without
    # the operator hand-writing roots. Existing operator values are preserved.
    $myrmeonStorageDoc = Get-Content -Raw -Encoding UTF8 -LiteralPath $myrmeonStoragePath | ConvertFrom-Json -ErrorAction Stop
    $myrmeonStorageChanged = $false
    if (-not $myrmeonStorageDoc.roots) { $myrmeonStorageDoc | Add-Member -Force roots ([pscustomobject]@{}) }
    $myrmeonRootDefaults = [ordered]@{
        raw        = Join-Path $myrmeonDataPath 'raw'
        normalized = Join-Path $myrmeonDataPath 'history'
    }
    foreach ($myrmeonKind in $myrmeonRootDefaults.Keys) {
        if (-not $myrmeonStorageDoc.roots.PSObject.Properties[$myrmeonKind] -or -not $myrmeonStorageDoc.roots.$myrmeonKind) {
            $myrmeonRootPath = [IO.Path]::GetFullPath($myrmeonRootDefaults[$myrmeonKind])
            [void][IO.Directory]::CreateDirectory($myrmeonRootPath)
            $myrmeonStorageDoc.roots | Add-Member -Force $myrmeonKind $myrmeonRootPath
            $myrmeonStorageChanged = $true
        }
    }
    if ($myrmeonStorageChanged) {
        [IO.File]::WriteAllText($myrmeonStoragePath, ($myrmeonStorageDoc | ConvertTo-Json -Depth 20),
            (New-Object System.Text.UTF8Encoding($false)))
    }
}

if ($EnableLocalResearch) {
    $myrmeonGrantPath = Join-Path $myrmeonConfigPath 'grants.json'
    if (-not [IO.File]::Exists($myrmeonGrantPath)) {
        throw 'Initialize the workspace before enabling local research.'
    }
    $myrmeonGrantOriginal = [IO.File]::ReadAllText($myrmeonGrantPath)
    $myrmeonGrantDoc = ConvertFrom-Json $myrmeonGrantOriginal -ErrorAction Stop
    if ($myrmeonGrantDoc.principal -cne $Principal -or $myrmeonGrantDoc.grants -isnot [array]) {
        throw 'The existing grant document does not match the selected local research principal.'
    }
    $myrmeonGrantNow = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() * 1000000L
    $myrmeonResearchGrant = $myrmeonGrantDoc.grants | Where-Object {
        $_.expires_at_ns -gt $myrmeonGrantNow -and 'research' -cin $_.scopes
    } | Select-Object -First 1
    if (-not $myrmeonResearchGrant) {
        $myrmeonResearchGrantId = 'local-research-setup'
        if ($myrmeonResearchGrantId -cin $myrmeonGrantDoc.grants.grant_id) {
            throw 'The existing local research setup grant needs operator review before it can be replaced.'
        }
        $myrmeonGrantDoc.grants += [ordered]@{
            grant_id = $myrmeonResearchGrantId
            scopes = @('research', 'data')
            expires_at_ns = [long]::MaxValue
        }
        $myrmeonGrantPending = $myrmeonGrantPath + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
        try {
            [IO.File]::WriteAllText($myrmeonGrantPending, ($myrmeonGrantDoc | ConvertTo-Json -Depth 30),
                [Text.UTF8Encoding]::new($false))
            if ([IO.File]::ReadAllText($myrmeonGrantPath) -cne $myrmeonGrantOriginal) {
                throw 'The workspace grants changed during setup. Retry enabling local research.'
            }
            [IO.File]::Replace($myrmeonGrantPending, $myrmeonGrantPath, [NullString]::Value)
        } finally {
            if ([IO.File]::Exists($myrmeonGrantPending)) { [IO.File]::Delete($myrmeonGrantPending) }
        }
    }
}

$env:MYRMEON_MCP_PRINCIPAL = $Principal
$env:MYRMEON_MCP_GRANT_FILE = Join-Path $myrmeonConfigPath 'grants.json'
$env:MYRMEON_MCP_CONTROL_CONFIG = $myrmeonControlPath
$env:MYRMEON_MCP_RESEARCH_CATALOG = Join-Path $myrmeonConfigPath 'research-catalog.json'
$env:MYRMEON_MCP_BACKTEST_PRESETS = Join-Path $myrmeonConfigPath 'backtest-presets.json'
$env:MYRMEON_MCP_APPROVAL_FILE = if (Test-Path -LiteralPath $myrmeonApprovalPath) { $myrmeonApprovalPath } else { $null }
$env:MYRMEON_MCP_STATE_DIR = Join-Path $myrmeonRuntimePath 'mcp'
$env:MYRMEON_DATA_ROOT = $myrmeonDataPath
$env:MYRMEON_CAPTURE_LANE = if ($Lane) { $myrmeonLanePath } else { $null }
$env:MYRMEON_MCP_STRATEGY_STATE_DIR = Join-Path $myrmeonRuntimePath 'strategies'
$env:MYRMEON_MCP_AUDIT_LOG = Join-Path $myrmeonRuntimePath 'logs/mcp-audit.jsonl'
$env:MYRMEON_STORAGE_CONFIG = $myrmeonStoragePath
$env:MYRMEON_DESKTOP_CONFIG_ROOT = $myrmeonConfigPath
$env:MYRMEON_UI_BIN_DIR = Join-Path $myrmeonProgramPath 'bin'
$env:MYRMEON_UI_ORDER_CACHE_DIR = Join-Path $myrmeonRuntimePath 'ui/order-cache'
$env:PYTHONDONTWRITEBYTECODE = '1'

if ($InstallParentSkill) {
    $skillHome = if ($env:CODEX_HOME) { $env:CODEX_HOME } else { Join-Path $HOME '.codex' }
    $skillDir = Join-Path $skillHome 'skills/myrmeon-parent'
    [void][IO.Directory]::CreateDirectory($skillDir)
    $sourceSkill = Join-Path $myrmeonProgramPath 'mcp/skills/myrmeon-parent-entry/SKILL.md'
    $destinationSkill = Join-Path $skillDir 'SKILL.md'
    if ([IO.File]::Exists($destinationSkill)) {
        if ((Get-FileHash -LiteralPath $destinationSkill).Hash -ne (Get-FileHash -LiteralPath $sourceSkill).Hash) {
            $previousHash = (Get-FileHash -LiteralPath $destinationSkill).Hash
            if ($previousHash -eq 'EC0FAA07FBA3C454DA70EB36B79F40E27E961926B180EA7BB0B414EBBA1A7FB0') {
                $pending = "$destinationSkill.$([guid]::NewGuid()).tmp"
                [IO.File]::Copy($sourceSkill, $pending, $false)
                if ((Get-FileHash -LiteralPath $destinationSkill).Hash -ne $previousHash) { throw 'Host entry changed during update.' }
                [IO.File]::Replace($pending,$destinationSkill,"$destinationSkill.$([guid]::NewGuid()).bak")
            } else {
                Write-Warning "Preserved a custom Parent entry at $destinationSkill. Review it for legacy startup instructions."
            }
        }
    } else {
        [IO.File]::Copy($sourceSkill, $destinationSkill, $false)
    }
}
