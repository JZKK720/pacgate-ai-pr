#Requires -Version 7
<#
Render deer-flow-config.test-profile.yaml from the production config.

WHY THIS EXISTS
    The test profile enables the scheduler so test-upstream-features.ps1 can
    prove the round trip. Hand-editing it would let the two drifts apart, and
    the failure is silent: a gate would keep passing against a config nobody
    deploys, or keep failing against one that was fixed months earlier.

    So the profile is GENERATED. This script is the only writer, and
    test-upstream-features.ps1 re-renders before it runs.

WHAT IT CHANGES
    scheduler.enabled: true and scheduler.tool_enabled: true. Nothing else.
    Everything else is byte-identical to the production file.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$src = Join-Path $repoRoot 'deploy/client-bundle/deer-flow-config.yaml'
$dst = Join-Path $repoRoot 'deploy/client-bundle/deer-flow-config.test-profile.yaml'

if (-not (Test-Path $src)) { throw "production config not found: $src" }

$body = Get-Content $src -Raw

$rendered = $body -replace "(?m)^scheduler:\r?\n  enabled: false\r?\n  tool_enabled: false",
                           "scheduler:`n  enabled: true`n  tool_enabled: true"

if ($rendered -eq $body) {
    throw 'the scheduler block was not in the expected shape: refusing to emit a profile that differs from production in some other way'
}

$header = @"
# GENERATED FILE - do not edit, do not deploy to a client machine.
#
# Renderer: scripts/render-test-profile.ps1
# Source:   deploy/client-bundle/deer-flow-config.yaml
#
# Identical to the production config except that the scheduler is enabled, so
# scripts/test-upstream-features.ps1 can prove the round trip. The scheduler is
# OFF in the client bundle on purpose (launching runs with nobody watching is a
# firm policy decision), and a capability that is never exercised is not a
# delivered capability.
#
# The gate mounts this and selects it with DEER_FLOW_CONFIG_PATH; the production
# mount at /app/backend/config.yaml is untouched.

"@

Set-Content -Path $dst -Value ($header + $rendered) -Encoding utf8
Write-Host "rendered $dst"
