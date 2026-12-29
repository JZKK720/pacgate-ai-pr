# Gate: the bundled default legal skills are byte-identical to their pinned
# release manifests and structurally safe to seed.
#
# WHY THIS EXISTS (plan 043, 2026-12-27).
#
# A client installed the 百宸 v1.1.0 dual-skill bundle through the text-only
# skill writer and ended up with a 4-byte `test` logo, two package-external
# files and 12 missing assets. The diagnosis report could not decide which layer
# produced the drift. The default seeds are now vendored under
# deploy/client-bundle/deer-flow-skills/ (mounted read-only into the deer-flow
# skills root) and MUST stay byte-identical to the release archives:
#   baichen-legal-docx.skill      sha256 1d01787ac653816af4658be283ef07c4918866d95fbdc5c61c387ab3d10b2ef9
#   pacgate-legal-quotation.skill sha256 17934cae2999a8a8007151cc2d737f24a8d78411acce89f42bb67c85eb60e706
# The per-file hashes below are the same pins used by the bundle's own
# verify_installed.py (both skills 21/21 byte-identical).
#
# ima-skill is an upstream package (ima-skills-1.1.10.zip, sha256
# 7E0D07CAE0F98145DC5147E84B77BCC557E2FC4B256B08907922637952C20A7B) repacked
# for DeerFlow: macOS metadata/history removed, nested SKILL.md renamed to
# GUIDE.md, `homepage` dropped from frontmatter, dynamic credential probe
# replaced with a plain instruction. Its repacked manifest is pinned here.
#
# This gate also catches the Windows CRLF trap: a fresh clone with
# core.autocrlf=true must checkout LF (see .gitattributes) or the hashes drift
# and a client ships bytes that differ from the reviewed release.
#
# Exit codes: 0 = pass; 1 = a real defect; 2 = cannot check.

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
# Two layouts: repo checkout (deploy/client-bundle/) and the extracted client
# bundle (seed dir beside install.ps1); README-client.md tells clients to run
# this gate from the bundle. Same probe as test-aipc-capacity-fit.ps1.
$bundleRoot = Join-Path $repoRoot 'deploy/client-bundle'
if (-not (Test-Path -LiteralPath (Join-Path $bundleRoot 'deer-flow-config.yaml'))) {
    if (Test-Path -LiteralPath (Join-Path $repoRoot 'deer-flow-config.yaml')) { $bundleRoot = $repoRoot }
}
$seedRoot = Join-Path $bundleRoot 'deer-flow-skills'

$script:failures = 0
$script:passed = 0
function Write-Pass([string]$m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:passed++ }
function Write-Fail([string]$m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failures++ }
function Write-Info([string]$m) { Write-Host "  [ .. ] $m" -ForegroundColor DarkGray }

# Pinned release manifests. Do not edit without re-verifying the release
# packages with the bundle's verify_installed.py.
$manifest = @{
    'baichen-legal-docx' = @{
        'assets/baichen-templates/header-footer-template.docx' = 'd79e92fd71d9010528da02ec9b0db8fef64e7cb2983eb31ec2789403d6f10029'
        'references/baichen-docx-output.md' = '180a866a3944eef6ff5f23a3338e78c291b4a6f1968d922cdac39427b2975aea'
        'references/core.md' = '58d92f90485b6bbe706372ac1277b29038c28133d6da2819f3d55b6efdb8e649'
        'references/dr.md' = '5ad59c0cd726b511af1948e3d23f7a79891c2a701ad85a393c129646c0872b16'
        'references/ndr.md' = '723634b43acb2e1ca3631b60317db46a8e6ef9cc00c63611e2388d807f5030d5'
        'references/pacgate-review.md' = '4fd5d7df964b33a4e32c83b5d9aff1b202ea2752f720f34065f41c0e42946957'
        'references/pacgate.json' = '2e703323137b8a242ba6e094bc0153f23f1a4535044d2095d852e516132e9d01'
        'references/tasks-dr.md' = 'ef23b9746771be1da4ec9b037ccd10e909a6b6f9d264f48bd443c9f5ebcd9161'
        'references/tasks-ndr.md' = '2b8de61749cc414e88d0ae29a80aac2f60b5f856feeedcab0a8a500442203d73'
        'references/topics-dr.md' = 'fd52a2a1b354a2693a5d4c8420d931c2ec98425febbe95c58c8eac3ee81ac86b'
        'references/topics-ndr.md' = '1b4363c555ac83f835613c4c453a36a1389661ac1948489fa045fbcde006125e'
        # ASCII escapes: Windows PowerShell 5.1 decodes a BOM-less script as ANSI,
        # so a literal CJK filename here becomes mojibake and fails the hash gate.
        ('references/' + [string]([char]0x6392) + [string]([char]0x7248) + [string]([char]0x89C4) + [string]([char]0x8303) + '.md') = '07c5bb5af74d447dc4ab46472d9eca9440c05a7e2b02669e6d52c2046e2ef22b'
        'scripts/examples/external_issues_matrix.sample.json' = 'cf1a84cdab6dfb04bd4a4c66856c7480c28ecc4b90fb430e08fb39804eba5b0d'
        'scripts/examples/feasibility.sample.json' = 'c9effb374479288ac1d451477d12c21674a76c5873e39defbcbe811d3f9de03e'
        'scripts/examples/internal_review_report.sample.json' = '4bc776d42f30ec554ece06210d4310982f1cdf37b673e397b30d74007938d813'
        'scripts/generate_baichen_feasibility_docx.py' = 'a435bf9ff1867ad01193151c51c71fabe35080c0afe172df703fa8f9456b44f1'
        'scripts/generate_baichen_legal_docx.py' = '6ba50d648b7144b9af9358541098382bb481647d343428de1cbc810c9bf1184e'
        'scripts/office_pair.py' = '993067046dc3bd15613bd7138d159d31c027f6a3796d75739f70f684dec12763'
        'scripts/pacgate_review.py' = '23866cabdd2c339792de8092065cd53c01adec2dba6bc8e70d3335f8a5f06ce0'
        'SKILL.md' = '5ff4b43fd290a8d99d10a966f5632c6225750702e0212b4395149e0fec1e810d'
        'templates/pacgate-review.json' = 'c95d1f081853af91e2f0ebee1e07e4222dcaf46b07965892ddbfdd8e8c312a8e'
    }

    'pacgate-legal-quotation' = @{
        'agents/openai.yaml' = 'd2166ceb1a2d1713748716c17529a846fbf9199224494da5d03557183892481e'
        'assets/pacgate-letterhead-base.docx' = '69647bb03a249d5ea8c6f8eb77a82d7109793edd60b84ce416ee9cf174c5b222'
        'assets/pacgate-logo.png' = '2d1e05ad7dd34b77949f0bc0de1d4c42f0f4bc57aac1b6f9de99ded9c47ab717'
        'references/core.md' = '58d92f90485b6bbe706372ac1277b29038c28133d6da2819f3d55b6efdb8e649'
        'references/dr.md' = '5ad59c0cd726b511af1948e3d23f7a79891c2a701ad85a393c129646c0872b16'
        'references/historical-patterns.md' = '710bed31d5125407ba5139830e1c33f2a1af8c7da27e8bfb1b1ab47ba42eb07d'
        'references/ndr.md' = '723634b43acb2e1ca3631b60317db46a8e6ef9cc00c63611e2388d807f5030d5'
        'references/pacgate-review.md' = '4fd5d7df964b33a4e32c83b5d9aff1b202ea2752f720f34065f41c0e42946957'
        'references/pacgate.json' = 'f5f0b659c981eb27fefc78a786e6881ee60ccc7c4616ec0ac3544a24d11f6294'
        'references/qa-checklist.md' = 'c614d8419bac3a5eb655f1944e616a71bc623c2379d9183b2a7966b3de5ac232'
        'references/tasks-dr.md' = 'ef23b9746771be1da4ec9b037ccd10e909a6b6f9d264f48bd443c9f5ebcd9161'
        'references/tasks-ndr.md' = '2b8de61749cc414e88d0ae29a80aac2f60b5f856feeedcab0a8a500442203d73'
        'references/topics-dr.md' = 'fd52a2a1b354a2693a5d4c8420d931c2ec98425febbe95c58c8eac3ee81ac86b'
        'references/topics-ndr.md' = '1b4363c555ac83f835613c4c453a36a1389661ac1948489fa045fbcde006125e'
        'scripts/audit_quotation.py' = 'f89a7f84a50ffe20ac591a2e9faf3f50a7430e662e2eb4e46106554034d5b69b'
        'scripts/examples/test-quotation.json' = 'dbf8a98e6b407f5e590edbfe2f15b71faad47387d20175bfd398a9e4626c85dc'
        'scripts/format_tables.py' = '39810c39b9c838bb4452e76f062346591a2ed6206ee0c98f0dc8788909a588f4'
        'scripts/office_pair.py' = '993067046dc3bd15613bd7138d159d31c027f6a3796d75739f70f684dec12763'
        'scripts/pacgate_review.py' = '4343f90ab30bca92899483634d832cf03955182d9e0bbdf61dda30d8b5ec7515'
        'SKILL.md' = '2e5284feee545b595668497b8fc9d82d73509e9e983e1e10ce1c6d3983ce0497'
        'templates/pacgate-review.json' = '626d860d83bc5e52d51e711090790e49eed8f50338aaf9ac897f040c62075188'
    }

    'ima-skill' = @{
        'ima_api.cjs' = '3ef318c47cdcd894e41d3c33fb675b592a33c36555800a123119b7ed1451b1e5'
        'knowledge-base/GUIDE.md' = '454e14ff47b081ae99601bf394b0d147bfa273d2bfff7cbba25899154f76264e'
        'knowledge-base/references/api.md' = '9dad9e71072013cb93535a6dcb5118a17340b8b563cb31d0dd0812e11586bb40'
        'knowledge-base/scripts/cos-upload.cjs' = '523440e1f724b27fac79660a649afe1c38dcc788304e90003c774bbb332fd083'
        'knowledge-base/scripts/preflight-check.cjs' = '03e193c11b7256ff2fcd256366dc30e9f771f1c654e34281e56b330f2d32eaef'
        'meta.json' = '91d0f9f8372854e005c895368d86139b16603e27881a3014d63eb6e637d1f3a7'
        'notes/GUIDE.md' = 'e47f1db71bfeb429f8e03c7e92e14904dac896774534ea6324112aaac37e4747'
        'notes/references/api.md' = '1dcd0615eb913a62a09c4fc164a3f8294f745196783791d20fe350120589311a'
        'notes/scripts/note-images.cjs' = '3ee40feb18254ef81adeead4332fe9517d675f990809338ee92f459fa2477a7c'
        'SKILL.md' = '2feff43e53c4a48b24d18cc7097a962cc58a911c6b446219169c1f352c5447d6'
    }

}

Write-Host "=== bundled default legal skills ==="

if (-not (Test-Path -LiteralPath $seedRoot)) {
    Write-Fail "seed root missing: deploy/client-bundle/deer-flow-skills"
    exit 1
}

foreach ($skill in @($manifest.Keys | Sort-Object)) {
    $dir = Join-Path $seedRoot $skill
    if (-not (Test-Path -LiteralPath $dir)) {
        Write-Fail "bundled skill '$skill' is missing from deploy/client-bundle/deer-flow-skills"
        continue
    }
    Write-Info "checking $skill"
    $pinned = $manifest[$skill]
    $actual = @{}
    foreach ($f in Get-ChildItem -LiteralPath $dir -Recurse -File -Force) {
        $rel = $f.FullName.Substring($dir.Length + 1).Replace('\', '/')
        if ($f.Name -eq '.DS_Store' -or $rel -like '__MACOSX/*' -or $rel -like '.history/*') {
            Write-Fail "$skill carries macOS/history noise: $rel"
            continue
        }
        if ($rel -match '(^|/)SKILL\.md$' -and $rel -ne 'SKILL.md') {
            Write-Fail "$skill has a nested SKILL.md (DeerFlow rejects it): $rel"
        }
        $actual[$rel] = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLower()
    }
    if ($pinned.Count -gt 0) {
        $missing = @($pinned.Keys | Where-Object { -not $actual.ContainsKey($_) } | Sort-Object)
        $extra = @($actual.Keys | Where-Object { -not $pinned.ContainsKey($_) } | Sort-Object)
        $changed = @($pinned.Keys | Where-Object { $actual.ContainsKey($_) -and $actual[$_] -ne $pinned[$_] } | Sort-Object)
        if ($missing.Count -gt 0) { Write-Fail "$skill missing files: $($missing -join ', ')" }
        if ($extra.Count -gt 0) { Write-Fail "$skill unexpected files: $($extra -join ', ')" }
        if ($changed.Count -gt 0) { Write-Fail "$skill changed files: $($changed -join ', ')" }
        if ($missing.Count -eq 0 -and $extra.Count -eq 0 -and $changed.Count -eq 0) {
            Write-Pass "$skill matches the pinned release manifest ($($pinned.Count)/$($pinned.Count) files)"
        }
    }
}

Write-Host ''
if ($script:failures -gt 0) {
    Write-Host "RESULT: $($script:passed) passed, $($script:failures) failed" -ForegroundColor Red
    exit 1
}
Write-Host "RESULT: bundled legal skills are byte-pinned. ($($script:passed) passed)" -ForegroundColor Green
exit 0
