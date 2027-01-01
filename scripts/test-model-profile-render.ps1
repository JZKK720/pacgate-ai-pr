# Proves the AIPC 32/16 model-profile renderer produces the selected DeerFlow
# roster without changing the compact tracked config.

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$renderer = Join-Path $repo 'deploy\client-bundle\render-model-profile.ps1'
$source = Join-Path $repo 'deploy\client-bundle\deer-flow-config.yaml'
$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ("model-profile-{0}.yaml" -f [guid]::NewGuid().ToString('N'))
$failures = 0

function Check([string]$Name, [bool]$Condition, [string]$Detail = '') {
    if ($Condition) {
        Write-Host "  [PASS] $Name" -ForegroundColor Green
    } else {
        $script:failures++
        Write-Host "  [FAIL] $Name" -ForegroundColor Red
        if ($Detail) { Write-Host "         $Detail" -ForegroundColor DarkGray }
    }
}

function Get-TopLevelBlock([string]$Text, [string]$Key) {
    $m = [regex]::Match(
        $Text,
        "(?ms)^$([regex]::Escape($Key)):\s*(?<body>.*?)(?=^[A-Za-z_][A-Za-z0-9_-]*:\s*$|\z)"
    )
    if (-not $m.Success) { return '' }
    return $m.Value
}

function Get-ActiveModels([string]$ModelsBlock) {
    $rows = @()
    $name = $null
    foreach ($line in ($ModelsBlock -split "`r?`n")) {
        if ($line -match '^\s*-\s+name:\s*(\S+)\s*$') {
            $name = $Matches[1]
            continue
        }
        if ($name -and $line -match '^\s+model:\s*(\S+)\s*$') {
            $rows += [pscustomobject]@{ Name = $name; Tag = $Matches[1] }
            $name = $null
        }
    }
    return @($rows)
}

try {
    Check 'renderer exists' (Test-Path $renderer) $renderer
    Check 'source config exists' (Test-Path $source) $source
    if ($failures -ne 0) { throw 'profile test prerequisites are missing' }

    $sourceBefore = [System.IO.File]::ReadAllBytes($source)
    & $renderer -Profile Aipc32 -SourceConfig $source -OutputPath $scratch
    if (-not $?) { throw 'renderer failed' }

    $sourceAfter = [System.IO.File]::ReadAllBytes($source)
    Check 'renderer leaves the compact source byte-for-byte unchanged' `
        ([Convert]::ToBase64String($sourceBefore) -eq [Convert]::ToBase64String($sourceAfter))

    $text = Get-Content $scratch -Raw -Encoding UTF8
    $modelsBlock = Get-TopLevelBlock $text 'models'
    $rows = @(Get-ActiveModels $modelsBlock)
    Check 'Qwen4 and Inkling Mini are the first active picker entries' `
        ((($rows | Select-Object -First 2 -ExpandProperty Name) -join '|') -eq 'qwen4-35b-a3b-local|inkling-2-mini-local') `
        "active prefix: $(($rows | Select-Object -First 3).Name -join ', ')"

    $nemotronNames = @($rows | Where-Object { $_.Tag -eq 'nemotron-3.5-bolt:e4b-q8_0' }).Name
    Check 'Nemotron remains an active compact/quick fallback' `
        ($nemotronNames -contains 'nemotron-bolt-7b-local') `
        "Nemotron entries: $($nemotronNames -join ', ')"

    Check 'Qwen4 is active exactly once' `
        (@($rows | Where-Object { $_.Name -eq 'qwen4-35b-a3b-local' }).Count -eq 1)
    Check 'Inkling Mini is active exactly once' `
        (@($rows | Where-Object { $_.Name -eq 'inkling-2-mini-local' }).Count -eq 1)
    $qwenBlock = [regex]::Match(
        $modelsBlock,
        '(?ms)^\s{2}- name: qwen4-35b-a3b-local.*?(?=^\s{2}- name:|\z)'
    ).Value
    $inklingBlock = [regex]::Match(
        $modelsBlock,
        '(?ms)^\s{2}- name: inkling-2-mini-local.*?(?=^\s{2}- name:|\z)'
    ).Value
    foreach ($modelCase in @(
        @{ Name = 'Qwen4'; Block = $qwenBlock },
        @{ Name = 'Inkling Mini'; Block = $inklingBlock }
    )) {
        Check "$($modelCase.Name) keeps vision capability" `
            ($modelCase.Block -match '(?m)^\s+supports_vision:\s*true\s*$')
        Check "$($modelCase.Name) keeps tools/thinking capability" `
            ($modelCase.Block -match '(?m)^\s+supports_thinking:\s*true\s*$')
        Check "$($modelCase.Name) keeps reasoning suppression" `
            ($modelCase.Block -match '(?m)^\s+supports_reasoning_effort:\s*true\s*$' -and
             $modelCase.Block -match '(?m)^\s+reasoning_effort:\s*none\s*$')
        Check "$($modelCase.Name) keeps stream timeout" `
            ($modelCase.Block -match '(?m)^\s+stream_chunk_timeout:\s*600\s*$')
        Check "$($modelCase.Name) keeps 8192-token chat budget" `
            ($modelCase.Block -match '(?m)^\s+max_tokens:\s*8192\s*$')
        Check "$($modelCase.Name) preserves YAML child indentation" `
            ($modelCase.Block -match '(?m)^ {4}display_name:' -and
             $modelCase.Block -match '(?m)^ {4}model:' -and
             $modelCase.Block -match '(?m)^ {4}when_thinking_disabled:' -and
             $modelCase.Block -match '(?m)^ {6}reasoning_effort:\s*none\s*$' -and
             $modelCase.Block -notmatch '(?m)^(display_name|model|when_thinking_disabled|reasoning_effort):')
    }
    Check 'rendered profile keeps commented prose as comments' `
        ($modelsBlock -notmatch '(?m)^\s+ollama pull ')

    $cloud = @($rows | Where-Object { $_.Tag -match '(:|-)cloud$' } | ForEach-Object { $_.Tag })
    $kimiBlock = [regex]::Match(
        $modelsBlock,
        '(?ms)^\s{2}- name: kimi-k3\.2-flash-cloud.*?(?=^\s{2}- name:|\z)'
    ).Value
    Check 'Kimi K3.2 Flash keeps thinking suppression when disabled' `
        ($kimiBlock -match '(?m)^\s+reasoning_effort:\s*none\s*$')
    Check 'Kimi K3.2 Flash keeps vision and 8192-token budget' `
        ($kimiBlock -match '(?m)^\s+supports_vision:\s*true\s*$' -and
         $kimiBlock -match '(?m)^\s+max_tokens:\s*8192\s*$')

    Check 'cloud roster retains Inkling, MiniMax, DeepSeek 1214, GLM 5.4, Kimi K3.2 Flash order' `
        (($cloud -join '|') -eq 'inkling-2-small:cloud|minimax-m3.1-flash:cloud|deepseek-v4.1-flash:1214-cloud|glm-5.4:cloud|kimi-k3.2-flash:cloud') `
        "cloud order: $($cloud -join ', ')"

    $routing = Get-TopLevelBlock $text 'model_routing'
    Check 'automatic local routing uses Qwen4 entry' ($routing -match '(?m)^\s+local_model:\s*qwen4-35b-a3b-local\s*$')
    Check 'escalation alias stays local and uses Qwen4 entry' ($routing -match '(?m)^\s+cloud_model:\s*qwen4-35b-a3b-local\s*$')

    $memory = Get-TopLevelBlock $text 'memory'
    Check 'memory extraction uses Qwen4 tag' ($memory -match '(?m)^\s+model:\s*qwen4:35b-a3b\s*$')

    $title = Get-TopLevelBlock $text 'title'
    Check 'title generation uses Qwen4 entry' ($title -match '(?m)^\s+model_name:\s*qwen4-35b-a3b-local\s*$')

    $summary = Get-TopLevelBlock $text 'summarization'
    Check 'summarization uses Qwen4 entry' ($summary -match '(?m)^\s+model_name:\s*qwen4-35b-a3b-local\s*$')
}
catch {
    $script:failures++
    Write-Host "  [FAIL] $($_.Exception.Message)" -ForegroundColor Red
}
finally {
    if (Test-Path $scratch) { Remove-Item $scratch -Force }
}

Write-Host ("RESULT: {0} failure(s)" -f $failures)
if ($failures -ne 0) { exit 1 }
