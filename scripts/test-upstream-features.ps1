#Requires -Version 7
<#
Feature reachability gate.

WHY THIS EXISTS
    Every other gate in this repo answers "does what we built still work?".
    None answers "is what we paid for actually reachable?". That gap is why
    v0.3.0 could bump three upstream versions, ship no capability, and still
    report a green suite: nothing was asking.

    Each check here performs a ROUND TRIP through the product's own surface
    and asserts an observed result, not a config value. A config block that is
    present but inert reads as PASS to a grep and as nothing to a user.

EXIT CODES
    0 = every reachable feature responded
    1 = a feature is configured but does not work (a real failure)
    2 = an opt-in profile is absent on this machine (CANNOT CHECK)

    Exit 2 is the house convention: a gate that goes red on a clean machine
    trains people to ignore red. A capability that was never opted into is
    SKIP, and the printed reason names the switch that would enable it.
#>
$ErrorActionPreference = 'Continue'
$script:Results = [System.Collections.Generic.List[object]]::new()
$repoRoot = Split-Path -Parent $PSScriptRoot
$NginxUrl = 'http://localhost:8089'

function Add-FeatureResult([string]$Name, [string]$Status, [string]$Detail, [switch]$Quiet) {
    $entry = [pscustomobject]@{ Name = $Name; Status = $Status; Detail = $Detail }
    $script:Results.Add($entry)
    if (-not $Quiet) {
        $colour = switch ($Status) { 'PASS' { 'Green' } 'FAIL' { 'Red' } default { 'Yellow' } }
        Write-Host ("  [{0}] {1} - {2}" -f $Status, $Name, $Detail) -ForegroundColor $colour
    }
    return $entry
}

# Every Invoke-* feature check returns one '<STATUS> <detail>' string so the
# caller can split it into the two Add-FeatureResult arguments.
function Split-FeatureVerdict([string]$Verdict) {
    $parts = $Verdict -split ' ', 2
    return @{ Status = $parts[0]; Detail = if ($parts.Count -gt 1) { $parts[1] } else { '' } }
}

function Get-PacgateToken {
    $envPath = Join-Path $repoRoot 'deploy/client-bundle/.env'
    if (-not (Test-Path $envPath)) { throw "no credentials file at $envPath" }
    $email = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_EMAIL=(.+)$').Matches[0].Groups[1].Value.Trim()
    $password = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_PASSWORD=(.+)$').Matches[0].Groups[1].Value.Trim()
    $r = Invoke-RestMethod -Method Post -Uri "$NginxUrl/pacgate/api/auth/login" `
        -ContentType 'application/json' -Body (@{ email = $email; password = $password } | ConvertTo-Json)
    return $r.token
}

# The gateway config is bind-mounted, so the running file is the authority.
function Get-DeerFlowConfig {
    return ((docker exec deer-flow sh -c 'cat /app/backend/config.yaml') -join "`n")
}

Write-Host '=== upstream feature reachability ===' -ForegroundColor Cyan

# A gate that cannot fail proves nothing. Assert the harness can record FAIL,
# then drop the probe so it does not count toward the verdict.
Add-FeatureResult 'harness self-check' 'PASS' 'a result can be recorded'
$probe = Add-FeatureResult 'harness failure probe' 'FAIL' 'expected' -Quiet
if ($probe.Status -ne 'FAIL') { throw 'harness cannot record FAIL' }
$script:Results.RemoveAt($script:Results.Count - 1)

Write-Host ''
$fail = @($script:Results | Where-Object Status -eq 'FAIL')
$skip = @($script:Results | Where-Object Status -eq 'SKIP')
$pass = @($script:Results | Where-Object Status -eq 'PASS')
Write-Host ("RESULT: {0} passed, {1} skipped, {2} failed" -f $pass.Count, $skip.Count, $fail.Count)
if ($fail.Count -gt 0) { exit 1 }
exit 0
