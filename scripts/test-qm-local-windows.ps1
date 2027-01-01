# Regression: qm-local.ps1 must patch an LF npm file when the script itself is
# checked out with CRLF on Windows, including under Windows PowerShell 5.1.

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$script:failed = 0

function Check([string]$Name, [bool]$Condition, [string]$Detail = '') {
    if ($Condition) {
        Write-Host "  [PASS] $Name" -ForegroundColor Green
        return
    }
    $script:failed++
    Write-Host "  [FAIL] $Name" -ForegroundColor Red
    if ($Detail) { Write-Host "         $Detail" -ForegroundColor DarkGray }
}

$fixture = Join-Path ([IO.Path]::GetTempPath()) ("qm-local-{0}" -f [guid]::NewGuid().ToString('N'))
try {
    $scriptDir = Join-Path $fixture 'scripts'
    $qmDir = Join-Path $fixture 'deploy\qm-pacgate'
    $binDir = Join-Path $qmDir 'node_modules\@yc-software\qm\dist\bin'
    $srcDir = Join-Path $qmDir 'node_modules\@yc-software\qm\dist\src'
    $toolDir = Join-Path $fixture 'tools'
    foreach ($dir in @($scriptDir, $binDir, $srcDir, $toolDir)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }

    $sourceScript = Get-Content -LiteralPath (Join-Path $repo 'scripts\qm-local.ps1') -Raw
    $sourceScript = $sourceScript.Replace("`r`n", "`n").Replace("`r", "`n").Replace("`n", "`r`n")
    [IO.File]::WriteAllText(
        (Join-Path $scriptDir 'qm-local.ps1'),
        $sourceScript,
        [Text.UTF8Encoding]::new($false)
    )

    $upstream = @'
import { execFileSync } from "node:child_process";

export function which(bin) {
    try {
        execFileSync("/bin/sh", ["-c", `command -v ${bin}`], { stdio: "ignore" });
        return true;
    }
    catch {
        return false;
    }
}
'@
    $upstream = $upstream.Replace("`r`n", "`n").Replace("`r", "`n")
    [IO.File]::WriteAllText(
        (Join-Path $srcDir 'util.js'),
        $upstream,
        [Text.UTF8Encoding]::new($false)
    )
    [IO.File]::WriteAllText(
        (Join-Path $binDir 'qm.js'),
        'process.exit(0);',
        [Text.UTF8Encoding]::new($false)
    )

    [IO.File]::WriteAllText(
        (Join-Path $toolDir 'docker.cmd'),
        "@echo off`r`nexit /b 0`r`n",
        [Text.Encoding]::ASCII
    )
    [IO.File]::WriteAllText(
        (Join-Path $toolDir 'node.cmd'),
        "@echo off`r`nexit /b 0`r`n",
        [Text.Encoding]::ASCII
    )

    $oldPath = $env:PATH
    $env:PATH = "$toolDir;$oldPath"
    try {
        & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File (Join-Path $scriptDir 'qm-local.ps1') status
        $patchExit = $LASTEXITCODE
    }
    finally {
        $env:PATH = $oldPath
    }

    $patched = Get-Content -LiteralPath (Join-Path $srcDir 'util.js') -Raw
    Check 'Windows CRLF script patches LF npm util.js' ($patchExit -eq 0 -and
        $patched.Contains('execFileSync("where", [bin], { stdio: "ignore" });'))
    Check 'patch emits LF-only util.js' (-not $patched.Contains("`r"))

    $before = [IO.File]::ReadAllBytes((Join-Path $srcDir 'util.js'))
    $env:PATH = "$toolDir;$oldPath"
    try {
        & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File (Join-Path $scriptDir 'qm-local.ps1') version
        $repeatExit = $LASTEXITCODE
    }
    finally {
        $env:PATH = $oldPath
    }
    $after = [IO.File]::ReadAllBytes((Join-Path $srcDir 'util.js'))
    Check 'already-patched util.js is unchanged' ($repeatExit -eq 0 -and
        [Convert]::ToBase64String($before) -eq [Convert]::ToBase64String($after))
}
finally {
    Remove-Item -LiteralPath $fixture -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
if ($script:failed -eq 0) {
    Write-Host 'RESULT: 3 passed, 0 failed' -ForegroundColor Green
    exit 0
}
Write-Host "RESULT: 3-$($script:failed) passed, $($script:failed) failed" -ForegroundColor Red
exit 1
