# Myrmeon - build privacy guard (shared release pipeline mechanism).
#
# Dot-source from tools/build_release.ps1, tools/package_release.ps1 and
# desktop/build-release.ps1. This file is the single definition of:
#
#   1. the host-path -> placeholder replacement table used both for the mandatory
#      rustc --remap-path-prefix flags and for rewriting text/JSON artifacts;
#   2. Set-PrivacyBuildEnvironment, which *forces* the remap flags into
#      CARGO_ENCODED_RUSTFLAGS for the native workspace, its examples and the
#      Tauri desktop build (RUSTFLAGS is not used because it splits on spaces and
#      Windows profile paths can contain spaces);
#   3. ConvertTextToPortable / ConvertJsonFileToPortable, which rewrite host
#      prefixes in provenance/SBOM/JSON artifacts without invalidating JSON;
#   4. Test-PrivacyTree / Assert-NoPrivateBuildLeaks, the blocking scan that runs
#      on the staged package before SHA256SUMS and the ZIP are created.
#
# Placeholders are stable and machine independent:
#   <repo>        source checkout root
#   <UserProfile>       Windows user profile (also covers a default %USERPROFILE%\.cargo
#                 and %USERPROFILE%\.rustup)
#   <cargo-home>  explicit CARGO_HOME outside the profile
#   <rustup-home> explicit RUSTUP_HOME outside the profile
#   <cargo-bin>   directory of cargo.exe/rustc.exe
#   <target>      CARGO_TARGET_DIR outside the checkout
#   <temp>        build-host temp directory
#
# The allowlist is tools/privacy-allowlist.txt: one `pattern-id|relative/glob`
# entry per line, `#` comments. It is empty by default and only exists for
# deliberately shipped synthetic fixtures.

function Get-PrivacySha256Text {
    param([string]$Text)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        return [System.BitConverter]::ToString($sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($Text))).Replace('-', '').ToLowerInvariant()
    } finally { $sha.Dispose() }
}

function Get-PrivacySha256File {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Test-PrivacyJsonText {
    # JSON validity check that also works on Windows PowerShell 5.1 for `cargo metadata`
    # output. Its ConvertFrom-Json throws "duplicated keys 'Default' and 'default'" on
    # Cargo feature maps, so fall back to the framework serializer used by
    # tools/build_release.ps1 (`System.Web.Script.Serialization`).
    param([string]$Text, [string]$Description = 'JSON document')
    $firstError = $null
    try {
        if ((Get-Command ConvertFrom-Json).Parameters.ContainsKey('AsHashtable')) {
            $null = ConvertFrom-Json -InputObject $Text -AsHashtable -ErrorAction Stop
        } else {
            $null = ConvertFrom-Json -InputObject $Text -ErrorAction Stop
        }
        return
    } catch {
        $firstError = $_.Exception.Message
    }
    try {
        Add-Type -AssemblyName System.Web.Extensions
        $reader = New-Object System.Web.Script.Serialization.JavaScriptSerializer
        $reader.MaxJsonLength = [int]::MaxValue
        $null = $reader.DeserializeObject($Text)
        return
    } catch {
        throw ("privacy sanitization produced invalid JSON ($Description): $firstError / " + $_.Exception.Message)
    }
}

function Get-PortableRepoPath {
    # Repo-relative POSIX path for a file/dir under the checkout; placeholder otherwise.
    param([string]$Path, [string]$Root, [string]$ExternalPlaceholder = '<external>')
    if (-not $Path) { return $null }
    $full = [System.IO.Path]::GetFullPath($Path).TrimEnd([char[]](92, 47))
    $rootFull = [System.IO.Path]::GetFullPath($Root).TrimEnd([char[]](92, 47))
    if ($full.Equals($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) { return '.' }
    if ($full.StartsWith($rootFull + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        return ($full.Substring($rootFull.Length + 1).Replace('\', '/'))
    }
    return $ExternalPlaceholder
}

function Get-PortableTargetPath {
    param([string]$Path, [string]$Root, [string]$Placeholder = '<target-dir>')
    if (-not $Path) { return $null }
    return (Get-PortableRepoPath -Path $Path -Root $Root -ExternalPlaceholder $Placeholder)
}

function Get-PrivacyPathReplacements {
    # Returns host-prefix -> placeholder pairs, MOST SPECIFIC FIRST. That order is
    # what ConvertTextToPortable needs (it replaces in order). Set-PrivacyBuildEnvironment
    # reverses it when emitting rustc flags because rustc applies the LAST matching
    # --remap-path-prefix (rustc book, "Remap source paths").
    [CmdletBinding()]
    param(
        [string]$Root = '',
        [string]$TargetDir = '',
        $Record = $null
    )
    $pairs = New-Object System.Collections.Generic.List[object]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    $add = {
        param([string]$From, [string]$To)
        if ([string]::IsNullOrWhiteSpace($From)) { return }
        $trimmed = $From.Trim().TrimEnd([char[]](92, 47))
        if ($trimmed.Length -lt 3) { return }
        if (-not $seen.Add($trimmed)) { return }
        $pairs.Add([pscustomobject]@{ From = $trimmed; To = $To })
    }
    $rootFull = ''
    if ($Root) { $rootFull = [System.IO.Path]::GetFullPath($Root).TrimEnd([char[]](92, 47)) }
    $isUnderRoot = {
        param([string]$Path)
        if (-not $rootFull) { return $false }
        $full = [System.IO.Path]::GetFullPath($Path).TrimEnd([char[]](92, 47))
        if ($full.Equals($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) { return $true }
        return $full.StartsWith($rootFull + '\', [System.StringComparison]::OrdinalIgnoreCase)
    }

    # Explicit target directory outside the checkout (a target dir inside the
    # checkout is already covered by the <repo> prefix).
    if ($TargetDir -and [System.IO.Path]::IsPathRooted($TargetDir) -and -not (& $isUnderRoot $TargetDir)) {
        & $add $TargetDir '<target>'
    }
    $profileRoot = ''
    try { $profileRoot = [Environment]::GetFolderPath([Environment+SpecialFolder]::UserProfile) } catch { }
    if (-not $profileRoot) { $profileRoot = $env:USERPROFILE }
    if ($env:CARGO_HOME)  { & $add $env:CARGO_HOME '<cargo-home>' }
    if ($env:RUSTUP_HOME) { & $add $env:RUSTUP_HOME '<rustup-home>' }
    if ($env:CARGO_TARGET_DIR) { & $add $env:CARGO_TARGET_DIR '<target>' }
    if ($rootFull) { & $add $rootFull '<repo>' }
    if ($profileRoot) { & $add $profileRoot '<UserProfile>' }
    if ($env:HOME -and (-not $profileRoot -or $env:HOME -ne $profileRoot)) { & $add $env:HOME '<UserHome>' }
    try {
        $tempRoot = [System.IO.Path]::GetTempPath()
        if ($tempRoot) { & $add $tempRoot '<temp>' }
    } catch { }
    if ($env:TEMP) { & $add $env:TEMP '<temp>' }

    # Prefixes recorded inside a previous build record (cross-directory packaging:
    # the record may have been produced from another checkout, e.g. the delivery tree).
    if ($Record) {
        $candidateRoot = ''
        if ($Record.PSObject.Properties['candidate_root'] -and $Record.candidate_root) {
            $candidateRoot = [string]$Record.candidate_root
            if ([System.IO.Path]::IsPathRooted($candidateRoot) -and $candidateRoot -notmatch '^<') { & $add $candidateRoot '<repo>' }
        }
        if ($Record.PSObject.Properties['workspace'] -and $Record.workspace) {
            foreach ($field in @('target_dir', 'release_dir', 'canonical_workspace_release_dir')) {
                if (-not $Record.workspace.PSObject.Properties[$field]) { continue }
                $value = [string]$Record.workspace.$field
                if (-not $value -or -not [System.IO.Path]::IsPathRooted($value) -or $value -match '^<') { continue }
                if ($candidateRoot -and $value.StartsWith($candidateRoot, [System.StringComparison]::OrdinalIgnoreCase)) { continue }
                & $add $value '<target>'
            }
        }
        if ($Record.PSObject.Properties['toolchain'] -and $Record.toolchain) {
            foreach ($field in @('rustc_path', 'cargo_path')) {
                if (-not $Record.toolchain.PSObject.Properties[$field]) { continue }
                $value = [string]$Record.toolchain.$field
                if (-not $value -or -not [System.IO.Path]::IsPathRooted($value)) { continue }
                if ($value -match '^(?<profile>[A-Za-z]:[\\/]Users[\\/][^\\/]+)(?:[\\/]|$)') { & $add $Matches['profile'] '<UserProfile>' }
                if ($value -match '^(?<cargobin>.+?[\\/]bin)[\\/](?:cargo|rustc)\.exe$') { & $add $Matches['cargobin'] '<cargo-bin>' }
                if ($value -match '^(?<cargohome>.+?[\\/]\.cargo)(?:[\\/]|$)') { & $add $Matches['cargohome'] '<cargo-home>' }
                if ($value -match '^(?<rustuphome>.+?[\\/]\.rustup)(?:[\\/]|$)') { & $add $Matches['rustuphome'] '<rustup-home>' }
            }
        }
    }
    return [object[]]@($pairs.ToArray() | Sort-Object -Property @{ Expression = { $_.From.Length }; Descending = $true })
}

function Get-PrivacyPlaceholderLabel {
    param([string]$To)
    switch ($To) {
        '<repo>'        { return '<repo>' }
        '<UserProfile>' { return '<user-profile>' }
        '<UserHome>'    { return '<user-home>' }
        '<cargo-home>'  { return '<cargo-home>' }
        '<rustup-home>' { return '<rustup-home>' }
        '<cargo-bin>'   { return '<cargo-bin>' }
        '<target>'      { return '<target-dir>' }
        '<temp>'        { return '<temp>' }
        default         { return '<host-path>' }
    }
}

function Set-PrivacyBuildEnvironment {
    # Mandatory compile-time remap for every release Rust build. Fails closed:
    # pre-set rustflags are rejected because they would make the release flags
    # non-deterministic or silently shadow the remap.
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$Root,
        [string]$TargetDir = '',
        $Record = $null
    )
    foreach ($name in @('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_RUSTFLAGS')) {
        $value = [Environment]::GetEnvironmentVariable($name, 'Process')
        if ($value) {
            throw ("privacy guard: $name is already set in this process. The release build sets its own " +
                   "deterministic --remap-path-prefix flags; clear $name and re-run.")
        }
    }
    foreach ($item in @(Get-ChildItem Env:)) {
        if ($item.Name -match '^CARGO_TARGET_.*_RUSTFLAGS$' -and $item.Value) {
            throw ("privacy guard: $($item.Name) is set. Release builds must not inherit per-target " +
                   "rustflags; clear it and re-run.")
        }
    }
    $replacements = Get-PrivacyPathReplacements -Root $Root -TargetDir $TargetDir -Record $Record
    # rustc applies the LAST matching remap; emit general prefixes first and
    # specific prefixes last so CARGO_HOME wins over the user profile, etc.
    $ordered = @($replacements | Sort-Object -Property @{ Expression = { $_.From.Length }; Descending = $false })
    $flagList = New-Object System.Collections.Generic.List[string]
    foreach ($pair in $ordered) {
        $variants = @($pair.From, ($pair.From -replace '\\', '/')) | Select-Object -Unique
        foreach ($variant in $variants) {
            $flagList.Add(('--remap-path-prefix={0}={1}' -f $variant, $pair.To))
        }
    }
    if ($flagList.Count -eq 0) { throw 'privacy guard: no host path prefixes were resolved; refusing a release build without remap' }
    $separator = [string][char]0x1f
    $env:CARGO_ENCODED_RUSTFLAGS = ($flagList.ToArray() -join $separator)
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    $portableRemap = New-Object System.Collections.Generic.List[string]
    $seenRemap = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::Ordinal)
    foreach ($pair in $replacements) {
        $entry = ('{0}=>{1}' -f (Get-PrivacyPlaceholderLabel -To $pair.To), $pair.To)
        if ($seenRemap.Add($entry)) { $portableRemap.Add($entry) }
    }
    return [pscustomobject]@{
        EnvVar        = 'CARGO_ENCODED_RUSTFLAGS'
        PrefixCount   = $replacements.Count
        FlagCount     = $flagList.Count
        EncodedFlags  = $env:CARGO_ENCODED_RUSTFLAGS
        Replacements  = [object[]]$replacements
        PortableRemap = [object[]]$portableRemap.ToArray()
        FlagsSha256   = Get-PrivacySha256Text -Text ($flagList.ToArray() -join "`n")
    }
}

function ConvertTextToPortable {
    # Pure textual rewrite of host prefixes. Handles the raw path, the JSON-escaped
    # form (a drive-letter user profile with doubled backslashes) and the forward-slash form used by cargo package IDs
    # (path+file:///D:/...). Replacements must be ordered most-specific-first.
    param(
        [string]$Text,
        [object[]]$Replacements = @()
    )
    if ([string]::IsNullOrEmpty($Text) -or $null -eq $Replacements -or $Replacements.Count -eq 0) { return $Text }
    $result = $Text
    foreach ($pair in $Replacements) {
        $from = [string]$pair.From
        $to = [string]$pair.To
        if (-not $from) { continue }
        $variants = New-Object System.Collections.Generic.List[string]
        $variants.Add($from)
        $variants.Add(($from.Replace('\', '/')))
        if ($from.Contains('\')) { $variants.Add($from.Replace('\', '\\')) }
        $forwardJson = $from.Replace('\', '/').Replace('/', '\/')
        if ($forwardJson -ne $from) { $variants.Add($forwardJson) }
        $replacement = $to.Replace('$', '$$')
        foreach ($variant in $variants) {
            if (-not $variant) { continue }
            $pattern = [regex]::Escape($variant)
            $result = [regex]::Replace($result, $pattern, $replacement, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
        }
    }
    return $result
}

function ConvertJsonFileToPortable {
    # Rewrites a JSON file to a destination path (or in place when DestinationPath is
    # empty), validates that the result is still JSON and returns both texts.
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$SourcePath,
        [string]$DestinationPath = '',
        [object[]]$Replacements = @()
    )
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $text = [System.IO.File]::ReadAllText($SourcePath)
    $portable = ConvertTextToPortable -Text $text -Replacements $Replacements
    Test-PrivacyJsonText -Text $portable -Description $SourcePath
    $target = if ($DestinationPath) { $DestinationPath } else { $SourcePath }
    [System.IO.File]::WriteAllText($target, $portable, $utf8NoBom)
    return [pscustomobject]@{
        Path    = $target
        Text    = $portable
        Changed = ($portable -ne $text)
        Sha256  = (Get-PrivacySha256File -Path $target)
    }
}

function Get-PrivacyTextEncodings {
    # Returns decoded strings to scan for one file, without trusting the extension
    # alone: a UTF-16 text file must not hide an ASCII path.
    param([byte[]]$Bytes)
    $decoded = New-Object System.Collections.Generic.List[object]
    if ($Bytes.Length -ge 2 -and $Bytes[0] -eq 0xFF -and $Bytes[1] -eq 0xFE) {
        $decoded.Add([pscustomobject]@{ name = 'utf16le'; text = [System.Text.Encoding]::Unicode.GetString($Bytes) })
    } elseif ($Bytes.Length -ge 2 -and $Bytes[0] -eq 0xFE -and $Bytes[1] -eq 0xFF) {
        $decoded.Add([pscustomobject]@{ name = 'utf16be'; text = [System.Text.Encoding]::BigEndianUnicode.GetString($Bytes) })
    } elseif ($Bytes.Length -ge 3 -and $Bytes[0] -eq 0xEF -and $Bytes[1] -eq 0xBB -and $Bytes[2] -eq 0xBF) {
        $decoded.Add([pscustomobject]@{ name = 'utf8bom'; text = [System.Text.Encoding]::UTF8.GetString($Bytes, 3, $Bytes.Length - 3) })
    } else {
        $decoded.Add([pscustomobject]@{ name = 'utf8'; text = [System.Text.Encoding]::UTF8.GetString($Bytes) })
    }
    return [object[]]$decoded.ToArray()
}

function Get-PrivacyBinaryEncodings {
    param([byte[]]$Bytes)
    $latin1 = [System.Text.Encoding]::GetEncoding(28591)
    return [object[]]@(
        [pscustomobject]@{ name = 'latin1';  text = $latin1.GetString($Bytes) },
        [pscustomobject]@{ name = 'utf16le'; text = [System.Text.Encoding]::Unicode.GetString($Bytes) }
    )
}

function Get-PrivacyScanPatterns {
    # Blocking patterns (requirement minimum) plus one informational pattern. Static
    # patterns are generic; exact host prefixes resolved at run time are appended as
    # per-host patterns and are never written to the scan report.
    param([object[]]$Replacements = @())
    $list = New-Object System.Collections.Generic.List[object]
    $add = {
        param([string]$Id, [string]$Regex, [string]$Scope, [string]$Severity, [string]$Hint, [string]$Description)
        $list.Add([pscustomobject]@{
            Id = $Id; Regex = $Regex; Scope = $Scope; Severity = $Severity; Hint = $Hint; Description = $Description; Dynamic = $false
        })
    }
    & $add 'win-user-home' '(?i)[A-Z]:[\\/]{1,2}Users[\\/]{1,2}' 'all' 'block' 'Users' 'absolute Windows user-profile path'
    & $add 'win-documents-settings' '(?i)[A-Z]:[\\/]{1,2}Documents and Settings[\\/]{1,2}' 'all' 'block' 'Documents and Settings' 'legacy Windows user-profile path'
    & $add 'win-dev-root' '(?i)[A-Z]:[\\/]{1,2}myrmeon-[A-Za-z0-9._-]+' 'all' 'block' 'myrmeon-' 'build-machine Myrmeon checkout path (delivery/refresh/release/staging)'
    & $add 'posix-home' '(?i)(?:^|[^A-Za-z0-9._-])/home/[A-Za-z0-9._-]+/' 'all' 'block' '/home/' 'absolute POSIX home directory path'
    & $add 'private-key' '-----BEGIN (?:[A-Z0-9]+ )?(?:PRIVATE KEY|OPENSSH PRIVATE KEY)-----' 'all' 'block' '-----BEGIN' 'private key material'
    & $add 'github-token' '(?i)(?:ghp_|github_pat_|gho_|ghs_|ghu_|xox[baprs]-|sk-proj-)[A-Za-z0-9_-]{20,}' 'all' 'block' '' 'api/token/private credential'
    # Credential-bearing URLs and JSON secret assignments are text-document patterns.
    # Applied to binaries they produce cross-field false positives (a binary can place an
    # unrelated '@' byte after a URL), while a real key material hit is still caught by the
    # private-key/github-token patterns on every file.
    & $add 'url-credentials' '(?i)(?:postgres(?:ql)?|https?|wss?)://[^/\s:@]+:[^/\s@]+@' 'text' 'block' '://' 'credential-bearing URL'
    & $add 'secret-json-assignment' '(?i)"(?:api_key|api_secret|secret_key|hmac_secret|private_key|wallet_seed|passphrase|password)"\s*:\s*"[A-Za-z0-9/+=_.-]{12,}"' 'text' 'block' ':' 'hard-coded secret value'
    # Informational: any remaining drive-letter absolute path inside a shipped binary.
    # This should be zero after a remapped rebuild; it is a warning so that a future
    # legitimate embedded system path cannot silently block a release.
    & $add 'binary-absolute-drive-path' '(?i)[A-Z]:\\\\(?:Users|Documents and Settings|AppData|ProgramData|Program Files(?: \(x86\))?|Windows\\\\Temp|myrmeon-[A-Za-z0-9._-]+)\\\\[^\x00\r\n"]{3,}' 'binary' 'warn' ':\' 'absolute drive path embedded in a binary'
    # Exact host prefixes resolved at run time (custom profile/CARGO_HOME layouts).
    # Prefixes already covered by a generic blocking pattern are skipped (they would only
    # duplicate findings and slow down binary scanning).
    $prefixIndex = 0
    foreach ($pair in $Replacements) {
        $prefixIndex++
        $from = [string]$pair.From
        if ($from -match '(?i)^[A-Z]:[\\/]{1,2}Users[\\/]' -or $from -match '(?i)^[A-Z]:[\\/]{1,2}myrmeon-') { continue }
        $label = Get-PrivacyPlaceholderLabel -To $pair.To
        $list.Add([pscustomobject]@{
            Id = ('host-prefix-{0}-{1}' -f $label.Trim('<', '>'), $prefixIndex)
            Regex = [regex]::Escape($from)
            Scope = 'all'; Severity = 'block';
            Hint = $from
            Description = ('exact host prefix remapped to ' + $pair.To)
            Dynamic = $true
        })
    }
    return [object[]]$list.ToArray()
}

function Get-PrivacyScanAllowlist {
    # Explicit, small allowlist: `<pattern-id>|<relative path glob>` per line; only
    # for synthetic fixtures that are deliberately shipped. Empty by default.
    param([string]$Path)
    $entries = New-Object System.Collections.Generic.List[object]
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return [object[]]$entries.ToArray() }
    $lineNumber = 0
    foreach ($line in [System.IO.File]::ReadAllLines($Path)) {
        $lineNumber++
        $trimmed = $line.Trim()
        if (-not $trimmed -or $trimmed.StartsWith('#')) { continue }
        $parts = $trimmed -split '\s*\|\s*', 2
        if ($parts.Count -ne 2 -or -not $parts[0] -or -not $parts[1]) {
            throw ("privacy allowlist '$Path' line ${lineNumber} is invalid: '$trimmed' " +
                   "(expected '<pattern-id>|<relative path glob>')")
        }
        $entries.Add([pscustomobject]@{ PatternId = $parts[0]; Glob = $parts[1] })
    }
    return [object[]]$entries.ToArray()
}

function Test-PrivacyAllowlisted {
    param([object[]]$Allowlist = @(), [string]$RelativePath, [string]$PatternId)
    if ($null -eq $Allowlist -or $Allowlist.Count -eq 0) { return $false }
    $normalized = $RelativePath.Replace('\', '/')
    foreach ($entry in $Allowlist) {
        if ($entry.PatternId -ne $PatternId) { continue }
        $glob = $entry.Glob.Replace('\', '/')
        $segments = @($glob.Split('*') | ForEach-Object { [regex]::Escape($_) })
        $regex = '^' + ($segments -join '[^/]*') + '$'
        if ($normalized -match $regex) { return $true }
    }
    return $false
}

function Get-PrivacyFileKind {
    param([string]$Path)
    $textExtension = @(
        '.md', '.markdown', '.json', '.jsonl', '.txt', '.ps1', '.psm1', '.py', '.js', '.mjs', '.cjs', '.ts', '.tsx',
        '.jsx', '.css', '.html', '.htm', '.toml', '.lock', '.yml', '.yaml', '.cfg', '.ini', '.sql', '.xml',
        '.csv', '.cmd', '.bat', '.sh', '.svg', '.license', '.notice'
    )
    $extension = [System.IO.Path]::GetExtension($Path).ToLowerInvariant()
    if ($textExtension -contains $extension) { return 'text' }
    $name = [System.IO.Path]::GetFileName($Path)
    if ($name -in @('LICENSE', 'NOTICE', 'COPYING', 'SHA256SUMS', 'readme', 'README')) { return 'text' }
    return 'binary'
}

function Get-PrivacyRedactedSample {
    # Report samples must not become a second leak. Convert recognised host prefixes to
    # placeholders FIRST (so a partial generic match cannot leave the user name behind),
    # then redact the original matched text if it is still present.
    param([string]$Text, [int]$Index, [int]$Length, [object[]]$Replacements = @())
    if ($Index -lt 0 -or $Index -ge $Text.Length -or $Length -le 0) { return '' }
    $matchText = $Text.Substring($Index, $Length)
    $start = [Math]::Max(0, $Index - 48)
    $end = [Math]::Min($Text.Length, $Index + $Length + 48)
    if ($end -le $start) { return '' }
    $context = $Text.Substring($start, $end - $start)
    $context = ConvertTextToPortable -Text $context -Replacements $Replacements
    if ($context.Contains($matchText)) { $context = $context.Replace($matchText, '<<redacted>>') }
    # Defensive second pass: never emit a Windows user-home or Myrmeon dev root in a report.
    $context = [regex]::Replace($context, '(?i)[A-Z]:[\\/]{1,2}Users[\\/]{1,2}[^\\/\s"'']+', '<UserProfile>')
    $context = [regex]::Replace($context, '(?i)[A-Z]:[\\/]{1,2}myrmeon-[^\\/\s"'']+', '<repo>')
    $context = ($context -replace '[\x00-\x1f]', ' ')
    if ($context.Length -gt 240) { $context = $context.Substring(0, 240) + '...' }
    return $context
}

function Test-PrivacyTree {
    # Scans a staged tree (package, frontend dist, or a single file) and returns a
    # machine-readable report. Never throws on findings; Assert-NoPrivateBuildLeaks does.
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [object[]]$Replacements = @(),
        [string]$AllowlistPath = '',
        [string]$Root = ''
    )
    $resolved = (Resolve-Path -LiteralPath $Path -ErrorAction Stop).Path
    $patterns = Get-PrivacyScanPatterns -Replacements $Replacements
    $allowlist = Get-PrivacyScanAllowlist -Path $AllowlistPath
    $findings = New-Object System.Collections.Generic.List[object]
    $stagedEntries = New-Object System.Collections.Generic.List[string]
    $files = @()
    if (Test-Path -LiteralPath $resolved -PathType Container) {
        # -Force: hidden files/directories must be scanned too; a hidden file in the staged
        # release set must not escape the privacy check.
        $files = @(Get-ChildItem -LiteralPath $resolved -Recurse -File -Force -ErrorAction Stop | Sort-Object FullName)
    } else {
        $files = @(Get-Item -LiteralPath $resolved -Force -ErrorAction Stop)
    }
    $textFiles = 0
    $binaryFiles = 0
    foreach ($file in $files) {
        $relative = if ($file.FullName.Length -gt $resolved.Length) {
            $file.FullName.Substring($resolved.Length).TrimStart([char[]](92, 47)).Replace('\', '/')
        } else { $file.Name }
        $stagedEntries.Add(('{0}|{1}' -f $relative, (Get-PrivacySha256File -Path $file.FullName)))
        $kind = Get-PrivacyFileKind -Path $file.FullName
        if ($kind -eq 'text') { $textFiles++ } else { $binaryFiles++ }
        $bytes = [System.IO.File]::ReadAllBytes($file.FullName)
        if ($kind -eq 'text') { $encodings = Get-PrivacyTextEncodings -Bytes $bytes }
        else { $encodings = Get-PrivacyBinaryEncodings -Bytes $bytes }
        foreach ($pattern in $patterns) {
            if ($pattern.Scope -eq 'binary' -and $kind -ne 'binary') { continue }
            if ($pattern.Scope -eq 'text' -and $kind -ne 'text') { continue }
            foreach ($encoding in $encodings) {
                if (-not $encoding.text -or $encoding.text.IndexOf($pattern.Hint, [System.StringComparison]::OrdinalIgnoreCase) -lt 0) { continue }
                try {
                    $matches = [regex]::Matches($encoding.text, $pattern.Regex)
                } catch {
                    throw ("privacy guard: invalid scan regex for pattern '$($pattern.Id)': " + $_.Exception.Message)
                }
                if ($matches.Count -eq 0) { continue }
                $sample = Get-PrivacyRedactedSample -Text $encoding.text -Index $matches[0].Index -Length $matches[0].Length -Replacements $Replacements
                $allowed = Test-PrivacyAllowlisted -Allowlist $allowlist -RelativePath $relative -PatternId $pattern.Id
                $findings.Add([pscustomobject][ordered]@{
                    file        = $relative
                    pattern     = $pattern.Id
                    severity    = $pattern.Severity
                    file_kind   = $kind
                    encoding    = $encoding.name
                    match_count = $matches.Count
                    allowed     = $allowed
                    sample      = $sample
                })
            }
        }
    }
    $report = [pscustomobject][ordered]@{
        schema              = 'myrmeon-privacy-scan/1'
        generated_at_utc    = (Get-Date).ToUniversalTime().ToString('o')
        scanned_path        = $(if (Test-Path -LiteralPath $resolved -PathType Container) { '<stage>' } else { '<file>' })
        root                = $(if ($Root) { '<repo>' } else { $null })
        files_scanned       = $files.Count
        text_files          = $textFiles
        binary_files        = $binaryFiles
        remap_prefix_count  = @($Replacements).Count
        patterns_checked    = @($patterns | ForEach-Object { $_.Id })
        staged_files_count  = $stagedEntries.Count
        staged_set_digest   = (Get-PrivacySha256Text -Text (($stagedEntries.ToArray() | Sort-Object) -join "`n"))
        findings            = [object[]]$findings.ToArray()
        blocking_count      = @($findings | Where-Object { $_.severity -eq 'block' -and -not $_.allowed }).Count
        warning_count       = @($findings | Where-Object { $_.severity -eq 'warn' -and -not $_.allowed }).Count
        allowlisted_count   = @($findings | Where-Object { $_.allowed }).Count
    }
    $report | Add-Member -NotePropertyName verdict -NotePropertyValue $(if ($report.blocking_count -eq 0) { 'PASS' } else { 'FAIL' })
    return $report
}

function Assert-PrivacyReleaseLayout {
    # Layout gate for the actual staged release set: no hidden member, no forbidden
    # directory/extension, and the file set is enumerated with -Force exactly as a ZIP
    # consumer would receive it. Fail closed; never rewrites content.
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [string[]]$ForbiddenPathPatterns = @(),
        [string[]]$ForbiddenExtensions = @(),
        [string]$ReportPath = ''
    )
    $resolved = (Resolve-Path -LiteralPath $Path -ErrorAction Stop).Path
    $files = @(Get-ChildItem -LiteralPath $resolved -Recurse -File -Force -ErrorAction Stop | Sort-Object FullName)
    $hidden = 0
    $violations = New-Object System.Collections.Generic.List[string]
    $entries = New-Object System.Collections.Generic.List[string]
    foreach ($file in $files) {
        $relative = $file.FullName.Substring($resolved.Length).TrimStart([char[]](92, 47)).Replace('\', '/')
        $entries.Add(('{0}|{1}' -f $relative, (Get-PrivacySha256File -Path $file.FullName)))
        $attributes = [System.IO.File]::GetAttributes($file.FullName)
        if (($attributes -band [System.IO.FileAttributes]::Hidden) -ne 0) {
            $hidden++
            $violations.Add("hidden member: $relative")
        }
        foreach ($pattern in $ForbiddenPathPatterns) {
            if ($relative -match $pattern) { $violations.Add("forbidden path: $relative ($pattern)") }
        }
        if ($ForbiddenExtensions -contains [System.IO.Path]::GetExtension($file.FullName).ToLowerInvariant()) {
            $violations.Add("forbidden extension: $relative")
        }
    }
    $report = [pscustomobject][ordered]@{
        schema            = 'myrmeon-release-layout/1'
        files             = $files.Count
        hidden_files      = $hidden
        violations       = [object[]]$violations.ToArray()
        staged_set_digest = (Get-PrivacySha256Text -Text (($entries.ToArray() | Sort-Object) -join "`n"))
        verdict          = $(if ($violations.Count -eq 0) { 'PASS' } else { 'FAIL' })
    }
    if ($ReportPath) {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        $parent = Split-Path -Parent $ReportPath
        if ($parent) { New-Item -ItemType Directory -Force $parent | Out-Null }
        [System.IO.File]::WriteAllText($ReportPath, (($report | ConvertTo-Json -Depth 6) + "`n"), $utf8NoBom)
    }
    if ($violations.Count -gt 0) {
        $first = @($violations | Select-Object -First 12) -join '; '
        throw ("RELEASE LAYOUT GATE FAILED: $($violations.Count) finding(s). The official package may only contain the " +
               "explicitly staged public files. First findings: $first")
    }
    return $report
}

function Assert-NoPrivateBuildLeaks {
    # Blocking gate. Writes the redacted report even when it fails, then throws so the
    # caller cannot continue to SHA256SUMS/ZIP creation.
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [object[]]$Replacements = @(),
        [string]$AllowlistPath = '',
        [string]$ReportPath = '',
        [string]$Root = ''
    )
    $report = Test-PrivacyTree -Path $Path -Replacements $Replacements -AllowlistPath $AllowlistPath -Root $Root
    if ($ReportPath) {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        $parent = Split-Path -Parent $ReportPath
        if ($parent) { New-Item -ItemType Directory -Force $parent | Out-Null }
        [System.IO.File]::WriteAllText($ReportPath, (($report | ConvertTo-Json -Depth 8) + "`n"), $utf8NoBom)
    }
    if ($report.blocking_count -gt 0) {
        $blocking = @($report.findings | Where-Object { $_.severity -eq 'block' -and -not $_.allowed })
        $first = @($blocking | Select-Object -First 12 | ForEach-Object { '{0} [{1}] x{2}' -f $_.file, $_.pattern, $_.match_count }) -join '; '
        throw ("PRIVACY GATE FAILED: staged content would leak build-machine data or secrets " +
               "($($report.blocking_count) blocking finding(s)). Official packaging is blocked until the release is " +
               "rebuilt through the remapped pipeline (tools/build_release.ps1 and desktop/build-release.ps1). " +
               "First findings: $first. Redacted report: $ReportPath")
    }
    return $report
}

function Convert-RecordFileToPortable {
    # Convenience wrapper for the build record -> docs/BUILD-PROVENANCE.json copy.
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$SourcePath,
        [Parameter(Mandatory = $true)][string]$DestinationPath,
        [object[]]$Replacements = @()
    )
    $result = ConvertJsonFileToPortable -SourcePath $SourcePath -DestinationPath $DestinationPath -Replacements $Replacements
    $value = $result.Text | ConvertFrom-Json
    return [pscustomobject]@{ Path = $result.Path; Text = $result.Text; Value = $value; Changed = $result.Changed; Sha256 = $result.Sha256 }
}
