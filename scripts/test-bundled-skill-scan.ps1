# Gate: run the live SkillScan over every bundled default legal skill seed and
# fail on any finding that is not on the reviewed waiver list.
#
# WHY THIS EXISTS (plan 043; decision record
# docs/superpowers/plans/2026-10-31-third-party-skill-adoption.md: "If bundle seeds
# are ever sourced from outside this repository, add an install-time scan step to
# package-bundle.ps1 first. Do not rely on the runtime scanner that does not run.")
#
# The seeds in deploy/client-bundle/deer-flow-skills/ are bind-mounted read-only
# into deer-flow's skills/public and bypass the upload-time scanner entirely. Two
# of the three client-requested skills ARE blocked by that scanner (the vendor
# office_pair.py `**kwargs` fails python-shell-exec closed; IMA's nested SKILL.md
# fails package-nested-skill-md). They ship as seeds by decision, with an explicit
# waiver list: deploy/client-bundle/deer-flow-skills/skillscan-waivers.json.
#
# The scanner is the one inside the deer-flow image (scan_skill_dir in
# deerflow.skills.skillscan.orchestrator), so this gate needs the container.
#
# Exit codes: 0 = every finding waived and every waiver live; 1 = a real defect
# (unwaived finding, or a stale waiver); 2 = cannot check (deer-flow not running).

[CmdletBinding()]
param(
    [string]$Container = 'deer-flow'
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$bundleRoot = Join-Path $repoRoot 'deploy/client-bundle'
if (-not (Test-Path -LiteralPath (Join-Path $bundleRoot 'deer-flow-config.yaml'))) {
    if (Test-Path -LiteralPath (Join-Path $repoRoot 'deer-flow-config.yaml')) { $bundleRoot = $repoRoot }
}
$waiverPath = Join-Path $bundleRoot 'deer-flow-skills/skillscan-waivers.json'

$script:failed = 0
function Write-Pass([string]$m) { Write-Host "  [PASS] $m" -ForegroundColor Green }
function Write-Fail([string]$m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }

Write-Host '=== bundled default legal skills: live SkillScan + waivers ==='

if (-not (Test-Path -LiteralPath $waiverPath)) {
    Write-Host "CANNOT CHECK: waiver manifest missing at $waiverPath" -ForegroundColor Yellow
    exit 2
}
$waivers = @((Get-Content -LiteralPath $waiverPath -Raw -Encoding UTF8 | ConvertFrom-Json).waivers)

$running = @(& docker ps --filter "name=^$Container$" --format '{{.Names}}' 2>$null)
if ($running.Count -eq 0) {
    Write-Host "CANNOT CHECK: container '$Container' is not running - the live scanner is inside the image." -ForegroundColor Yellow
    exit 2
}

# The seeds are scanned FROM the running container's read-only mount, which is
# exactly the bytes the agent loads.
$probe = @'
import json, sys
sys.path.insert(0, "/app/backend/packages/harness")
from pathlib import Path
from deerflow.skills.skillscan.orchestrator import scan_skill_dir
root = Path("/app/backend/.deer-flow/skills/public")
out = {}
for d in sorted(p for p in root.iterdir() if p.is_dir()):
    if not (d / "SKILL.md").is_file():
        continue
    try:
        r = scan_skill_dir(d)
    except Exception as e:
        out[d.name] = {"error": str(e), "findings": []}
        continue
    out[d.name] = {"blocked": bool(r["blocked"]), "findings": [
        {"rule_id": f["rule_id"], "severity": f["severity"], "file": f["file"], "line": f.get("line")}
        for f in r["findings"]
    ]}
print(json.dumps(out))
'@
$probePath = Join-Path ([System.IO.Path]::GetTempPath()) ("skillscan-probe-{0}.py" -f [guid]::NewGuid().ToString('N').Substring(0, 8))
[System.IO.File]::WriteAllText($probePath, $probe, (New-Object System.Text.UTF8Encoding($false)))
$raw = $null
try {
    & docker cp $probePath "${Container}:/tmp/skillscan_probe.py" 2>$null | Out-Null
    $raw = & docker exec $Container /app/backend/.venv/bin/python /tmp/skillscan_probe.py 2>$null
    & docker exec $Container rm -f /tmp/skillscan_probe.py 2>$null | Out-Null
}
finally {
    Remove-Item -LiteralPath $probePath -Force -ErrorAction SilentlyContinue
}
if (-not $raw) {
    Write-Host "CANNOT CHECK: the in-container scanner probe produced no output." -ForegroundColor Yellow
    exit 2
}
$scanned = ("$raw" | Out-String) | ConvertFrom-Json
$skills = @($scanned.PSObject.Properties.Name)

foreach ($skill in $skills) {
    $entry = $scanned.$skill
    if ($entry.error) {
        Write-Fail "scanner errored on ${skill}: $($entry.error)"
        continue
    }
}

$hitKeys = New-Object System.Collections.Generic.HashSet[string]
foreach ($skill in $skills) {
    $entry = $scanned.$skill
    if ($entry.error) { continue }
    foreach ($f in @($entry.findings)) {
        $key = "$skill|$($f.rule_id)|$($f.file)"
        [void]$hitKeys.Add($key)
        $waived = @($waivers | Where-Object { $_.skill -eq $skill -and $_.rule_id -eq $f.rule_id -and $_.file -eq $f.file })
        if ($waived.Count -ge 1) {
            Write-Pass "waived: ${skill}  $($f.rule_id) [$($f.severity)] $($f.file)  - $($waived[0].reason.Substring(0, [Math]::Min(60, $waived[0].reason.Length)))..."
        }
        else {
            Write-Fail "UNWAIVED finding: ${skill}  $($f.rule_id) [$($f.severity)] $($f.file)  - review it and add a waiver entry or fix the seed"
        }
    }
}

foreach ($w in $waivers) {
    if (-not $hitKeys.Contains("$($w.skill)|$($w.rule_id)|$($w.file)")) {
        Write-Fail "STALE waiver (no matching live finding): $($w.skill)  $($w.rule_id)  $($w.file) - remove it so the list stays honest"
    }
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host "RESULT: skill scan gate FAILED ($($script:failed) unwaived or stale)." -ForegroundColor Red
    exit 1
}
Write-Host "RESULT: every bundled seed finding is on the reviewed waiver list; every waiver is live. ($($skills.Count) skills scanned, $($waivers.Count) waivers)" -ForegroundColor Green
exit 0
