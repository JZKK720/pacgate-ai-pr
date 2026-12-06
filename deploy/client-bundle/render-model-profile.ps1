# Render one machine-local DeerFlow model profile from the tracked compact config.

[CmdletBinding()]
param(
    [ValidateSet('Aipc32')]
    [string]$Profile = 'Aipc32',

    [string]$SourceConfig = (Join-Path $PSScriptRoot 'deer-flow-config.yaml'),

    [Parameter(Mandatory = $true)]
    [string]$OutputPath
)

$ErrorActionPreference = 'Stop'

function Get-EntryBounds(
    [string[]]$Lines,
    [string]$Name,
    [switch]$Commented
) {
    $pattern = if ($Commented) {
        '^\s*#\s*-\s+name:\s*' + [regex]::Escape($Name) + '\s*$'
    } else {
        '^\s*-\s+name:\s*' + [regex]::Escape($Name) + '\s*$'
    }

    $start = -1
    for ($i = 0; $i -lt $Lines.Count; $i++) {
        if ($Lines[$i] -match $pattern) {
            $start = $i
            break
        }
    }
    if ($start -lt 0) { return $null }

    $end = $start
    if ($Commented) {
        while ($end + 1 -lt $Lines.Count) {
            $next = $Lines[$end + 1]
            if ($next -match '^\s*#\s*-\s+name:|^\s*-\s+name:|^[A-Za-z_][A-Za-z0-9_-]*:\s*$') {
                break
            }
            if ($next -notmatch '^\s*#|^\s*$') { break }
            $end++
        }
    } else {
        while ($end + 1 -lt $Lines.Count) {
            $next = $Lines[$end + 1]
            if ($next -match '^\s*-\s+name:|^[A-Za-z_][A-Za-z0-9_-]*:\s*$') { break }
            $end++
        }
    }

    return [pscustomobject]@{ Start = $start; End = $end }
}

function Convert-CommentedEntry([string[]]$Lines) {
    $result = foreach ($line in $Lines) {
        if ($line -match '^(?<indent>\s*)# (?<body>.*)$') {
            $indent = [string]$Matches.indent
            $body = [string]$Matches.body
            if ($body -match '^-\s+name:' -or
                $body -match '^\s{2,}[A-Za-z_][A-Za-z0-9_-]*:') {
                "$indent$body"
            }
        }
        elseif ($line -match '^\s*$') {
            ''
        }
    }
    return @($result)
}

function Remove-Range([string[]]$Lines, [int]$Start, [int]$End) {
    if ($Start -lt 0 -or $End -lt $Start) { return @($Lines) }
    $result = [System.Collections.Generic.List[string]]::new()
    for ($i = 0; $i -lt $Lines.Count; $i++) {
        if ($i -lt $Start -or $i -gt $End) { $result.Add($Lines[$i]) }
    }
    return @($result)
}

function Set-BlockValue(
    [string[]]$Lines,
    [string]$Block,
    [string]$Key,
    [string]$Value
) {
    $start = -1
    for ($i = 0; $i -lt $Lines.Count; $i++) {
        if ($Lines[$i] -match ('^' + [regex]::Escape($Block) + ':\s*$')) {
            $start = $i
            break
        }
    }
    if ($start -lt 0) { throw "Missing top-level '${Block}:' block." }

    $end = $Lines.Count
    for ($i = $start + 1; $i -lt $Lines.Count; $i++) {
        if ($Lines[$i] -match '^[A-Za-z_][A-Za-z0-9_-]*:\s*$') {
            $end = $i
            break
        }
    }

    $hits = 0
    for ($i = $start + 1; $i -lt $end; $i++) {
        if ($Lines[$i] -match ('^(\s+' + [regex]::Escape($Key) + ':\s*)\S+\s*$')) {
            $Lines[$i] = $Matches[1] + $Value
            $hits++
        }
    }
    if ($hits -ne 1) {
        throw "Expected one '$Key' value in '${Block}:' but found $hits."
    }
    return @($Lines)
}

function Get-ActiveEntryNames([string[]]$Lines) {
    $inModels = $false
    $names = [System.Collections.Generic.List[string]]::new()
    foreach ($line in $Lines) {
        if ($line -match '^models:\s*$') { $inModels = $true; continue }
        if ($inModels -and $line -match '^[A-Za-z_][A-Za-z0-9_-]*:\s*$') { break }
        if ($inModels -and $line -match '^\s*-\s+name:\s*(\S+)\s*$') {
            $names.Add($Matches[1])
        }
    }
    return @($names)
}

if (-not (Test-Path -LiteralPath $SourceConfig -PathType Leaf)) {
    throw "Source config not found: $SourceConfig"
}

$sourceResolved = (Resolve-Path -LiteralPath $SourceConfig).Path
if (Test-Path -LiteralPath $OutputPath) {
    $outputResolved = (Resolve-Path -LiteralPath $OutputPath).Path
    if ($outputResolved -eq $sourceResolved) {
        throw 'OutputPath must differ from SourceConfig.'
    }
}

$lines = @([System.IO.File]::ReadAllLines($sourceResolved))
$entryNames = @('qwen4-35b-a3b-local', 'inkling-2-mini-local')
$entries = @()

foreach ($name in $entryNames) {
    $active = Get-EntryBounds $lines $name
    if ($active) {
        $entries += ,@($lines[$active.Start..$active.End])
        $lines = Remove-Range $lines $active.Start $active.End
        continue
    }

    $commented = Get-EntryBounds $lines $name -Commented
    if (-not $commented) {
        throw "Profile source entry '$name' is neither active nor commented in $SourceConfig."
    }
    $entries += ,@(Convert-CommentedEntry $lines[$commented.Start..$commented.End])
    $lines = Remove-Range $lines $commented.Start $commented.End
}

$modelsIndex = -1
for ($i = 0; $i -lt $Lines.Count; $i++) {
    if ($Lines[$i] -match '^models:\s*$') {
        $modelsIndex = $i
        break
    }
}
if ($modelsIndex -lt 0) { throw 'Missing top-level models: block.' }

$insert = [System.Collections.Generic.List[string]]::new()
$insert.Add('')
$insert.Add('  # AIPC 32/16 profile: Qwen4 local master, Inkling Mini local sub.')
$insert.Add('  # Automatic lanes stay on Qwen4; selecting Inkling Mini is an explicit model switch.')
$insert.Add('')
foreach ($entry in $entries) {
    foreach ($line in $entry) { $insert.Add($line) }
    $insert.Add('')
}

$before = @($lines[0..$modelsIndex])
$after = if ($modelsIndex + 1 -lt $lines.Count) {
    @($lines[($modelsIndex + 1)..($lines.Count - 1)])
} else {
    @()
}
$lines = @($before) + @($insert) + @($after)

$lines = Set-BlockValue $lines 'model_routing' 'local_model' 'qwen4-35b-a3b-local'
$lines = Set-BlockValue $lines 'model_routing' 'cloud_model' 'qwen4-35b-a3b-local'
$lines = Set-BlockValue $lines 'memory' 'model' 'qwen4:35b-a3b'
$lines = Set-BlockValue $lines 'title' 'model_name' 'qwen4-35b-a3b-local'
$lines = Set-BlockValue $lines 'summarization' 'model_name' 'qwen4-35b-a3b-local'

$activeNames = @(Get-ActiveEntryNames $lines)
if (($activeNames | Select-Object -First 2) -join '|' -ne 'qwen4-35b-a3b-local|inkling-2-mini-local') {
    throw "Rendered profile order is wrong: $($activeNames -join ', ')"
}
if ($activeNames -notcontains 'nemotron-bolt-7b-local') {
    throw 'Rendered profile removed the Nemotron compact/quick fallback.'
}
if (@($activeNames | Where-Object { $_ -eq 'qwen4-35b-a3b-local' }).Count -ne 1 -or
    @($activeNames | Where-Object { $_ -eq 'inkling-2-mini-local' }).Count -ne 1) {
    throw 'Rendered profile contains duplicate Qwen4 or Inkling Mini entries.'
}

$outputDirectory = Split-Path -Parent $OutputPath
if ($outputDirectory -and -not (Test-Path -LiteralPath $outputDirectory)) {
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
}
[System.IO.File]::WriteAllLines(
    $OutputPath,
    $lines,
    [System.Text.UTF8Encoding]::new($false)
)

Write-Host "Rendered $Profile model profile to $OutputPath" -ForegroundColor Green
