# Guard: the lead-agent prompt must forbid hand-assembled OOXML for deliverables.
#
# WHY THIS EXISTS (measured 2026-12-07, run 8bf6665a-b626-41be-b930-d71e283db8cd)
#
# A lawyer asked for a branded bilingual Word version of a legal-journey article.
# The agent produced pacgate-ai-legal-journey-branded.docx by writing bespoke
# lxml mutators against word/document.xml (run()/pPr_base()/callout() builders),
# then wrote one-off dump/compare scripts (dump_runs*.py, check_back.py,
# cmp_pages.py, outline2.py, preview_struct.html, pdf_p1..p7.png) to inspect its
# own output, then re-rendered the PDF and compared pages, for 8+ hours across
# three sessions. The first artifact it produced was 16 KB with 0 paragraphs of
# body text; the final one had content but still took 42 tool calls of
# measurement to get there.
#
# The prompt already said "Iterate on layout at most THREE times" and "prefer one
# robust render over many probes" - the agent complied with the letter (it kept
# ONE artifact) and missed the point (it never used the renderer it was told to
# prefer, and never stopped building its own). Prose about iteration budgets does
# not stop this class of failure. Naming the forbidden PATH does.
#
# This gate asserts the prompt continues to forbid hand-assembled OOXML and
# one-off measurement scripts for deliverables. Exit 2 means CANNOT CHECK.

$ErrorActionPreference = 'Continue'
Set-Location (Split-Path -Parent $PSScriptRoot)

$prompt = 'deploy/client-bundle/patches/deer-flow-prompt.py'
$script:passed = 0
$script:failed = 0
function Check($n, $ok, $d) {
    if ($ok) { $script:passed++; Write-Host "  [PASS] $n" -ForegroundColor Green }
    else { $script:failed++; Write-Host "  [FAIL] $n" -ForegroundColor Red; if ($d) { Write-Host "         $d" -ForegroundColor DarkGray } }
}

Write-Host '=== prompt vs hand-assembled OOXML contract ===' -ForegroundColor Cyan
Check 'the prompt patch exists' (Test-Path $prompt) $prompt
if (-not (Test-Path $prompt)) { Write-Host 'RESULT: cannot continue'; exit 2 }
$src = Get-Content $prompt -Raw

# ── D1 ───────────────────────────────────────────────────────────────────────
# The prompt must name hand-assembled OOXML as forbidden. Assert on the
# mechanism (lxml/xml.etree constructing w: elements), not on one English
# phrasing, so a reword that keeps the prohibition still passes.
$mentionsBuilder = $src -match 'lxml|xml\.etree|xml\.etree|ElementTree'
$forbidsHandAssembly = $src -match '(?is)(do not|never|must not)[^\n]{0,80}(hand[- ]?assemb|build|construct|write|author)[^\n]{0,120}(OOXML|word/document\.xml|w:p\b|document\.xml)'
Check 'D1 the prompt names the hand-assembled OOXML path' ($mentionsBuilder -and $forbidsHandAssembly) `
      'the prompt must forbid constructing OOXML by hand (lxml/ElementTree against w:*), not merely prefer pandoc'

# ── D2 ───────────────────────────────────────────────────────────────────────
# officecli batch must be named as the structured-document path. Without this the
# prohibition above leaves the agent with no sanctioned way to build tables,
# headers/footers, or charts.
Check 'D2 the prompt names officecli batch as the structured path' `
      (($src -match 'officecli create') -and ($src -match 'officecli batch'))

# ── D3 ───────────────────────────────────────────────────────────────────────
# The measurement-loop prohibition must remain. This is the half that was already
# present and did not hold; deleting it would be a silent regression of the only
# guidance that did exist.
Check 'D3 the prompt still caps layout iteration' `
      ($src -match 'at most THREE times' -or $src -match 'at most three times')
Check 'D3 the prompt still forbids re-measuring a measured property' `
      ($src -match 're-measure the same property')

# ── D4 ───────────────────────────────────────────────────────────────────────
# One-off probe scripts are the loop's fuel. The prompt must tell the agent not
# to write them for its own output.
Check 'D4 the prompt tells the agent not to write one-off inspect-your-own-output scripts' `
      ($src -match '(?is)(one[- ]off|dump\*\.py|probe scripts?|inspect[^\n]{0,40}your own output)') `
      'without this, the agent re-creates dump_*.py / check_*.py to audit every edit'

# ── D5 ───────────────────────────────────────────────────────────────────────
# The deliverable must still be produced by a supported tool. Guard the escape
# hatch: forbidding hand-assembly without naming pandoc/officecli as the
# replacement pushes the agent back to nothing.
Check 'D5 pandoc and pandoc+weasyprint remain documented render paths' `
      (($src -match 'pandoc <file>\.md -o <file>\.docx') -and ($src -match 'weasyprint'))

Write-Host ''
$colour = if ($script:failed -gt 0) { 'Red' } else { 'Green' }
Write-Host "RESULT: $($script:passed) passed, $($script:failed) failed" -ForegroundColor $colour
if ($script:failed -gt 0) { exit 1 } else { exit 0 }
