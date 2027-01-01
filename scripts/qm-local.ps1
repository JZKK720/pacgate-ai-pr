[CmdletBinding()]
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$QmArgs
)

$ErrorActionPreference = "Stop"

if (-not $QmArgs -or $QmArgs.Count -eq 0) {
    $QmArgs = @("status")
}

$repoRoot = Split-Path -Parent $PSScriptRoot
$deploymentDir = Join-Path $repoRoot "deploy\qm-pacgate"
$cliPath = Join-Path $deploymentDir "node_modules\@yc-software\qm\dist\bin\qm.js"
$utilPath = Join-Path $deploymentDir "node_modules\@yc-software\qm\dist\src\util.js"

if (-not (Test-Path $deploymentDir)) {
    throw "QM deployment directory not found: $deploymentDir"
}

if (-not (Test-Path $cliPath)) {
    throw "QM CLI not found at $cliPath. Install deploy/qm-pacgate dependencies first."
}

$dockerCommand = Get-Command docker -ErrorAction SilentlyContinue
if (-not $dockerCommand) {
    throw "docker.exe not found on PATH. Install Docker Desktop first."
}

$dockerDir = Split-Path -Parent $dockerCommand.Source
if (($env:PATH -split ';') -notcontains $dockerDir) {
    $env:PATH = "$dockerDir;$env:PATH"
}

$utilText = Get-Content -Path $utilPath -Raw
$patchedMarker = 'execFileSync("where", [bin], { stdio: "ignore" });'
$isWindowsHost = if (Test-Path variable:IsWindows) { $IsWindows } else { $env:OS -eq 'Windows_NT' }

function ConvertTo-Lf {
    param([Parameter(Mandatory = $true)][string]$Text)

    return $Text.Replace("`r`n", "`n").Replace("`r", "`n")
}

if ($isWindowsHost -and -not $utilText.Contains($patchedMarker)) {
    $oldSnippet = @'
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

    $newSnippet = @'
export function which(bin) {
    if (process.platform === "win32") {
        try {
            execFileSync("where", [bin], { stdio: "ignore" });
            return true;
        }
        catch {
            return false;
        }
    }
    try {
        execFileSync("/bin/sh", ["-c", `command -v ${bin}`], { stdio: "ignore" });
        return true;
    }
    catch {
        return false;
    }
}
'@

    $utilTextLf = ConvertTo-Lf $utilText
    $oldSnippetLf = ConvertTo-Lf $oldSnippet
    $newSnippetLf = ConvertTo-Lf $newSnippet

    if (-not $utilTextLf.Contains($oldSnippetLf)) {
        throw "QM util.js does not match the expected upstream which() implementation."
    }

    $patchedText = $utilTextLf.Replace($oldSnippetLf, $newSnippetLf)
    [System.IO.File]::WriteAllText(
        $utilPath,
        $patchedText,
        [System.Text.UTF8Encoding]::new($false)
    )
}

Push-Location $deploymentDir
try {
    & node $cliPath @QmArgs
}
finally {
    Pop-Location
}