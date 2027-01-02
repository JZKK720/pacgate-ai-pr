# Fast offline regression tests for the OpenViking recall probe in
# scripts/test-legal-journey.ps1.
#
# WHY THIS EXISTS (2027-01-02)
#
# The recall probe drew matter names from 12 tree prefixes x 10 place nouns
# (120 fixed pairs) and partners from 10 fixed names. On a long-lived OpenViking
# store, two failure modes followed:
#   1. VLM entity dedup merged the new write into an existing entity file (e.g.
#      willow_valley_matter.md, written days earlier with Priya Shah). The file
#      kept the OLD partner, so asserting the NEW partner never matched.
#   2. Even without a merge, find() returns only the top 10 items and dozens of
#      old matter files share the same partner + "sole authorized signatory" +
#      "escrow release" wording (all scoring 84-87%), crowding out the new write.
# Controlled live proof: fusing 4 hex chars into a rare non-tree stem
# (Kestrelbrook3D02 Falconridge Matter) with a non-grid partner (Soren Lindqvist)
# created its own entity file and ranked #1 at 90% in find(), recalled in ~26s.
#
# Run:
#   powershell -NoProfile -File scripts/test-legal-journey-recall-probe.ps1
#   pwsh -NoProfile -File scripts/test-legal-journey-recall-probe.ps1

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$scriptPath = Join-Path $repo 'scripts/test-legal-journey.ps1'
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

$src = Get-Content $scriptPath -Raw -Encoding UTF8
$probeFn = [regex]::Match($src, '(?ms)^function New-OvRecallProbe\b.*?^\}')
$matchFn = [regex]::Match($src, '(?ms)^function Test-OvRecallMatch\b.*?^\}')

Check 'legal journey exposes New-OvRecallProbe helper' $probeFn.Success
Check 'legal journey exposes Test-OvRecallMatch helper' $matchFn.Success

if (-not $probeFn.Success -or -not $matchFn.Success) {
    Write-Host "FAILED: helper functions missing from test-legal-journey.ps1" -ForegroundColor Red
    exit 1
}

. ([scriptblock]::Create($probeFn.Value))
. ([scriptblock]::Create($matchFn.Value))

$legacyPrefixes = @(
    'Alder', 'Birch', 'Cedar', 'Elm', 'Fir', 'Juniper', 'Maple', 'Oak',
    'Pine', 'Rowan', 'Spruce', 'Willow'
)
$legacyPartners = @(
    'Mira Chen', 'Lena Wu', 'Amira Noor', 'Daniel Rao', 'Elena Park',
    'Ilya Petrov', 'Nora Haddad', 'Priya Shah', 'Rafael Costa', 'Tao Lin'
)

# 1. Uniqueness and non-collision with the legacy grid.
$names = @()
$partners = @()
$allProbeShapeOk = $true
for ($i = 0; $i -lt 200; $i++) {
    $p = New-OvRecallProbe
    $names += $p.matterName
    $partners += $p.partnerName
    $firstWord = ($p.matterName -split ' ')[0]
    if ($firstWord -notmatch '^[A-Z][a-z]+[0-9A-F]{4}$') { $allProbeShapeOk = $false }
    if ($p.matterName -match '\s') {
        # Only one space between fused stem and place, plus " Matter": "<Stem><hex> <Place> Matter"
        if (($p.matterName -split '\s+').Count -ne 3 -or ($p.matterName -split '\s+')[2] -ne 'Matter') {
            $allProbeShapeOk = $false
        }
    } else { $allProbeShapeOk = $false }
    # Durable engagement-letter fact wording, identical structure to the proven live control.
    if ($p.probeText -notmatch [regex]::Escape("The $($p.matterName) engagement letter names $($p.partnerName) as the sole authorized signatory")) { $allProbeShapeOk = $false }
    if ($p.probeText -notmatch [regex]::Escape("$($p.matterName) escrow release requires that signature")) { $allProbeShapeOk = $false }
    if ($p.probeText -match 'acceptance probe|OVRECALL-') { $allProbeShapeOk = $false }
    if ($p.recallQuery -notmatch [regex]::Escape($p.matterName) -or $p.recallQuery -notmatch [regex]::Escape($p.partnerName) -or $p.recallQuery -notmatch 'escrow release') {
        $allProbeShapeOk = $false
    }
}
$uniqueNames = @($names | Sort-Object -Unique).Count
Check '200 generated probes produce 200 unique matter names' ($uniqueNames -eq 200) "got $uniqueNames unique"
Check 'every matter stem fuses 4 hex chars into a non-tree word and has exact 3-word shape' $allProbeShapeOk

$usesLegacyPrefix = @($names | Where-Object {
    $w = ($_ -split ' ')[0]
    $stemOnly = $w -replace '[0-9A-F]{4}$', ''
    $legacyPrefixes -contains $stemOnly
}).Count
Check 'no probe uses the 12 legacy tree prefixes' ($usesLegacyPrefix -eq 0) "legacy prefix count: $usesLegacyPrefix"

$legacyPartnerHits = @($partners | Where-Object { $legacyPartners -contains $_ }).Count
Check 'no probe uses the 10 legacy saturated partner names' ($legacyPartnerHits -eq 0) "legacy partner count: $legacyPartnerHits"

# 2. Match predicate accepts genuine recall of this run's write.
$goodRecall = @"
Found 10 item(s):
- [memory 90%] viking://user/pacgate-service/memories/entities/legal_document/kestrelbrook3d02_falconridge_matter.md
    # Kestrelbrook3D02 Falconridge Matter
    ## Authority
    - Soren Lindqvist is the sole authorized signatory for the engagement letter (as of 2027-01-01)
    - Soren Lindqvist is the sole authorized signatory for the escrow release (as of 2027-01-01)
- [memory 84%] viking://user/pacgate-service/memories/entities/legal_document/elm_riverstone_matter.md
    # Elm Riverstone Matter
    - Priya Shah is the sole authorized signatory for the escrow release
"@
Check 'Test-OvRecallMatch accepts genuine top-ranked recall of matter + partner + authority' `
    (Test-OvRecallMatch -Found $goodRecall -MatterName 'Kestrelbrook3D02 Falconridge Matter' -PartnerName 'Soren Lindqvist')

# 3. Negative A: VLM merged the write into an OLD entity that kept the OLD partner.
$mergedOldEntity = @"
Found 10 item(s):
- [memory 91%] viking://user/pacgate-service/memories/entities/legal_document/willow_valley_matter.md
    # Willow Valley Matter
    ## Description
    - Reference OVRECALL-EEE10F2DAFB1 is associated with this matter (as of 2026-12-29)
    ## Authority
    - Priya Shah is the sole authorized signatory for the engagement letter (as of 2026-12-29)
    - Priya Shah is the sole authorized signatory for the escrow release (as of 2026-12-29)
"@
Check 'Test-OvRecallMatch rejects merge into old entity that retained an old partner' `
    (-not (Test-OvRecallMatch -Found $mergedOldEntity -MatterName 'Willow Valley Matter' -PartnerName 'Daniel Rao'))

# 4. Negative B: top-10 crowding by 10 lookalike matters with same partner + phrases.
$crowded = New-Object System.Text.StringBuilder
[void]$crowded.AppendLine('Found 10 item(s):')
foreach ($other in @('Willow Valley', 'Willow Riverstone', 'Willow Westhaven', 'Juniper Valley', 'Willow Harbor', 'Oak Valley', 'Oak Harbor', 'Elm Riverstone', 'Fir Horizon', 'Birch Canyon')) {
    [void]$crowded.AppendLine("- [memory 86%] memories/entities/legal_document/$($other.ToLower().Replace(' ', '_'))_matter.md")
    [void]$crowded.AppendLine("    # $other Matter")
    [void]$crowded.AppendLine("    - Priya Shah is the sole authorized signatory for the escrow release (as of 2026-12-29)")
}
Check 'Test-OvRecallMatch rejects top-10 crowded with lookalikes lacking the exact matter' `
    (-not (Test-OvRecallMatch -Found $crowded.ToString() -MatterName 'Kestrelbrook9A3F Marlowe Matter' -PartnerName 'Priya Shah'))

# 5. Negative C: matter and partner present, but semantic condition was dropped.
$noAuthority = "# Kestrelbrook3D02 Falconridge Matter`n- Engagement letter mentions Soren Lindqvist."
Check 'Test-OvRecallMatch rejects recall missing signatory/escrow semantic condition' `
    (-not (Test-OvRecallMatch -Found $noAuthority -MatterName 'Kestrelbrook3D02 Falconridge Matter' -PartnerName 'Soren Lindqvist'))

# 6. Negative D: only reference token matches (probe label dropped as noise) is NOT required,
#    and bare token cannot satisfy match by itself.
Check 'Test-OvRecallMatch rejects bare reference token without matter and partner' `
    (-not (Test-OvRecallMatch -Found 'Reference OVREF-12345678 is associated' -MatterName 'Kestrelbrook3D02 Falconridge Matter' -PartnerName 'Soren Lindqvist'))

# 7. Static wiring checks on step 10: uses helpers and honours -OpenVikingTimeoutSec.
$step10 = [regex]::Match($src, "(?ms)^Step '10\. OpenViking recall'.*?^Step '11\. Cleanup'")
Check 'step 10 section found' $step10.Success
if ($step10.Success) {
    $s10 = $step10.Value
    Check 'step 10 calls New-OvRecallProbe' ($s10 -match 'New-OvRecallProbe')
    Check 'step 10 calls Test-OvRecallMatch' ($s10 -match 'Test-OvRecallMatch')
    Check 'step 10 honours -OpenVikingTimeoutSec instead of hardcoded AddSeconds(420)' `
        ($s10 -match 'AddSeconds\(\$OpenVikingTimeoutSec\)' -and $s10 -notmatch 'AddSeconds\(420\)')
    Check 'step 10 failure text references Nemotron / current VLM rather than stale Qwen4 label' `
        ($s10 -notmatch 'cold Qwen4 measured')
}

Write-Host ''
if ($failures -gt 0) {
    Write-Host "FAILED: $failures check(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host 'PASSED: all OpenViking recall probe checks passed' -ForegroundColor Green
exit 0
