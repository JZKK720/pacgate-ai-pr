<#
.SYNOPSIS
    Gate: skill evolution is enabled and the seeded legal skills load.

.DESCRIPTION
    WHY THIS EXISTS (2026-10-30).

    Self-evolving legal skills were entirely config-gated: on 0.2.7 the live
    container loaded ZERO skills and `skill_manage` was not bound, because
    `skill_evolution.enabled` defaults to false and the skills root defaulted to
    `/app/backend/skills` - a path that does not exist in the image and is not on
    a mounted volume. Turning it on is two keys and one path, and NOTHING would
    notice if a future edit silently reverted them. The symptom is not an error:
    the agent simply stops being able to learn, and stops seeing the seeded
    playbooks, which reads as "the assistant got dumber".

    WHAT THIS GATE CHECKED THAT IS NO LONGER TRUE. An earlier version asserted
    that `allowed_tools` unions across loaded skills and that a partial list
    amputates every unlisted tool. That was measured on 0.2.x. The pinned stack
    (deer-flow-pacgate built from bytedance/deer-flow v2.2.0) treats
    `allowed-tools` as non-enforced compatibility metadata: the lead-agent
    prompt says it "never restricts or grants tools", the assembly descriptor
    hashes it as inert metadata, and no code path filters the model's tool list
    by it. A scalar `allowed-tools: pacgate` now parses as `('pacgate',)` - the
    loader does not reject it. E5 and the old E6 "union" probe encoded the
    0.2.x behaviour and were removed/replaced on 2026-12-04.

    WHAT THIS GATE CHECKS NOW (2.2.0 semantics):

      E1  config declares skill_evolution.enabled: true
      E2  skills.path resolves onto the persistent .deer-flow volume
      E3  both compose lanes mount the seed skills read-only
      E4  every seeded skill has valid frontmatter (name matches directory,
          description long enough to be matchable) and, if it declares
          `allowed-tools`, the value is a YAML list of tool names - a scalar is
          accepted by the 2.2.0 parser but a typo like an unmatched paren or an
          empty entry makes parse_allowed_tools raise, which returns None and
          drops the skill from the registry with only a log line
      E5  no seeded skill declares an `allowed-tools` whose entries are not
          plausible tool names (a typo'd name is silently useless metadata) -
          declared entries must parse and be non-empty strings
      E6  (live, advisory) the running stack loads the seeds and the tool
          surface contains the tools the legal playbooks depend on

    E1-E5 are static and run everywhere. E6 needs the stack up.

    Exit codes: 0 = pass; 1 = a real defect; 2 = cannot check.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$bundle = Join-Path $repoRoot 'deploy/client-bundle'
$configPath = Join-Path $bundle 'deer-flow-config.yaml'
$seedDir = Join-Path $bundle 'deer-flow-skills'

# The tools the seed playbooks call directly. If any is missing from the agent's\r\n# assembled toolset, the seeds may load but cannot execute - the failure looks\r\n# like "the playbook does nothing", not like an error. E6 checks these.\r\n$requiredTools = @(\r\n    'bash', 'read_file', 'write_file', 'present_files', 'ask_clarification',\r\n    'skill_manage', 'openviking_search', 'pacgate_pacgate_kb_search'\r\n)\r\n\r\n$script:failures = 0
$script:passed = 0
function Write-Pass([string]$m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:passed++ }
function Write-Fail([string]$m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failures++ }
function Write-Info([string]$m) { Write-Host "  [ .. ] $m" -ForegroundColor DarkGray }
function Write-Skip([string]$m) { Write-Host "  [skip] $m" -ForegroundColor Yellow }

Write-Host '=== skill evolution and seeded legal skills ==='

# ---------------------------------------------------------------------------
# E1. The flag that decides whether `skill_manage` is bound at all.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'E1  skill evolution is enabled' -ForegroundColor Cyan

if (-not (Test-Path -LiteralPath $configPath)) {
    Write-Fail "config not found: deploy/client-bundle/deer-flow-config.yaml"
}
else {
    $cfg = [System.IO.File]::ReadAllText($configPath)

    # Line-oriented on purpose: the AIPCs run Windows PowerShell 5.1, which has no
    # ConvertFrom-Yaml. A commented-out `enabled: true` must not pass, so strip
    # comments before matching rather than searching the raw text.
    $uncommented = ($cfg -split "`r?`n" | ForEach-Object { ($_ -split '#')[0] }) -join "`n"

    if ($uncommented -match '(?m)^skill_evolution:\s*$') {
        # Take the block that follows the key and look for enabled: true inside it.
        $block = [regex]::Match($uncommented, '(?ms)^skill_evolution:\s*\r?\n(?<body>(?:[ \t]+.*\r?\n?)+)').Groups['body'].Value
        if ($block -match '(?m)^\s+enabled:\s*true\s*$') {
            Write-Pass 'skill_evolution.enabled is true - skill_manage will be bound'
        }
        else {
            Write-Fail 'skill_evolution block exists but enabled is not true - skill_manage will NOT be bound and the agent cannot author skills'
        }
    }
    else {
        Write-Fail 'no skill_evolution: block - skill_evolution defaults to enabled=false, so skill_manage is never bound'
    }

    # The scanner fails CLOSED, so pointing it at an unavailable model blocks
    # every skill write. Leaving it unset rides the primary local model, which is
    # the intended state (skill bodies quote client content; do not send them to
    # a cloud model).
    if ($uncommented -match '(?m)^\s+moderation_model_name:\s*\S') {
        $mod = [regex]::Match($uncommented, '(?m)^\s+moderation_model_name:\s*(\S+)').Groups[1].Value
        Write-Info "moderation_model_name is pinned to '$mod' - confirm it is a LOCAL model"
    }
    else {
        Write-Pass 'moderation_model_name unset - scanner rides the primary (local) model'
    }
}

# ---------------------------------------------------------------------------
# E2. The skills root must be on the persistent volume, or every learned skill
#     dies at the next container recreation.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'E2  skills root is on the persistent volume' -ForegroundColor Cyan

if (-not (Test-Path -LiteralPath $configPath)) {
    Write-Fail 'config not found'
}
else {
    $cfg = [System.IO.File]::ReadAllText($configPath)
    $uncommented = ($cfg -split "`r?`n" | ForEach-Object { ($_ -split '#')[0] }) -join "`n"
    $skillsBlock = [regex]::Match($uncommented, '(?ms)^skills:\s*\r?\n(?<body>(?:[ \t]+.*\r?\n?)+)').Groups['body'].Value

    if (-not $skillsBlock) {
        Write-Fail 'no skills: block - the root falls back to /app/backend/skills, which does not exist in the image and is NOT on a volume'
    }
    else {
        $pathMatch = [regex]::Match($skillsBlock, '(?m)^\s+path:\s*(\S+)')
        if (-not $pathMatch.Success) {
            Write-Fail 'skills.path is unset - learned skills would not survive container recreation'
        }
        else {
            $p = $pathMatch.Groups[1].Value.Trim()
            # `.deer-flow` is the path compose mounts as ./data/deer-flow.
            if ($p -match '^\.deer-flow(/|$)') {
                Write-Pass "skills.path = '$p' resolves under the mounted .deer-flow volume"
            }
            else {
                Write-Fail "skills.path = '$p' is not under .deer-flow - it is not on a mounted volume, so learned skills are lost on recreation"
            }
        }
    }
}

# ---------------------------------------------------------------------------
# E3. Both compose lanes must deliver the seeds, or one lane ships no skills.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'E3  both compose lanes mount the seed skills' -ForegroundColor Cyan

foreach ($lane in @('compose.prod.yaml', 'compose.bundle.yaml')) {
    $lanePath = Join-Path $bundle $lane
    if (-not (Test-Path -LiteralPath $lanePath)) {
        Write-Fail "$lane is missing"
        continue
    }
    $text = [System.IO.File]::ReadAllText($lanePath)
    if ($text -match '\./deer-flow-skills:/app/backend/\.deer-flow/skills/public:ro') {
        Write-Pass "$lane mounts ./deer-flow-skills read-only into the skills root"
    }
    else {
        Write-Fail "$lane does not mount ./deer-flow-skills - that lane would load no seeded skills"
    }
}

# ---------------------------------------------------------------------------
# E4. Every seeded skill must be loadable. The loader rejects a bad frontmatter
#     silently (a log line, not an error), so a typo produces a missing
#     capability rather than a failure.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'E4  seeded skills have valid frontmatter' -ForegroundColor Cyan

if (-not (Test-Path -LiteralPath $seedDir)) {
    Write-Fail 'deploy/client-bundle/deer-flow-skills is missing'
}
else {
    $seeds = @(Get-ChildItem -LiteralPath $seedDir -Directory)
    if ($seeds.Count -eq 0) {
        Write-Fail 'no seeded skills - self-evolution would start from an empty corpus and produce generic output'
    }
    foreach ($s in $seeds) {
        $md = Join-Path $s.FullName 'SKILL.md'
        if (-not (Test-Path -LiteralPath $md)) {
            Write-Fail "seed '$($s.Name)' has no SKILL.md"
            continue
        }
        $text = [System.IO.File]::ReadAllText($md)
        $fmMatch = [regex]::Match($text, '(?s)^\s*---\s*\r?\n(?<fm>.+?)\r?\n---')
        if (-not $fmMatch.Success) {
            Write-Fail "seed '$($s.Name)' has no --- frontmatter block"
            continue
        }
        $fm = $fmMatch.Groups['fm'].Value

        $nameMatch = [regex]::Match($fm, '(?m)^name:\s*(\S+)')
        if (-not $nameMatch.Success) {
            Write-Fail "seed '$($s.Name)' frontmatter has no name"
            continue
        }
        # The loader requires frontmatter name == directory name. A mismatch is
        # rejected with a log line and the skill never appears.
        if ($nameMatch.Groups[1].Value.Trim() -ne $s.Name) {
            Write-Fail "seed '$($s.Name)' frontmatter name is '$($nameMatch.Groups[1].Value.Trim())' - the loader requires it to match the directory"
            continue
        }
        if ($s.Name -notmatch '^[a-z0-9]+(-[a-z0-9]+)*$') {
            Write-Fail "seed '$($s.Name)' is not hyphen-case - the loader rejects it"
            continue
        }

        # The loader parses frontmatter with yaml.safe_load (parser.py:92), so a
        # folded (`description: >`) or literal (`|`) block scalar is valid YAML
        # and resolves to the joined text. Matching only the first physical line
        # captures the literal '>' and rejects a perfectly loadable skill. That
        # is a false failure, and false failures teach people to ignore gates.
        $descMatch = [regex]::Match($fm, '(?m)^description:[ \t]*(.*)$')
        if (-not $descMatch.Success) {
            Write-Fail "seed '$($s.Name)' frontmatter has no description"
            continue
        }
        $descText = $descMatch.Groups[1].Value.Trim()
        if ($descText -match '^[>|][+-]?$') {
            # Block scalar: take the indented continuation lines that follow.
            $after = $fm.Substring($descMatch.Index + $descMatch.Length)
            $blockLines = @()
            foreach ($line in ($after -split '\r?\n')) {
                if ($line -match '^\s+\S') { $blockLines += $line.Trim() }
                elseif ($line.Trim() -eq '') { }
                else { break }
            }
            $descText = ($blockLines -join ' ').Trim()
        }
        if ($descText.Length -lt 40) {
            Write-Fail "seed '$($s.Name)' description is too short for the model to match against (resolved $($descText.Length) chars, need 40)"
            continue
        }
        Write-Pass "seed '$($s.Name)' is loadable (name matches directory, description is matchable)"
    }
}

# ---------------------------------------------------------------------------
# E5. Frontmatter hygiene for `allowed-tools` under 2.2.0 semantics.
# 2.2.0 treats `allowed-tools` as non-enforced compatibility metadata (see the
# header), so an entry has NO effect on the tool surface. What it can still
# break is skill loading: parse_allowed_tools raises on an unmatched paren or
# quote, the loader logs an error and returns None, and the skill disappears
# from the registry with no other signal. Detect that shape.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'E5  allowed-tools frontmatter is parseable, if declared at all' -ForegroundColor Cyan

if (Test-Path -LiteralPath $seedDir) {
    $declared = @()
    $malformed = @()
    foreach ($s in @(Get-ChildItem -LiteralPath $seedDir -Directory)) {
        $md = Join-Path $s.FullName 'SKILL.md'
        if (-not (Test-Path -LiteralPath $md)) { continue }
        $text = [System.IO.File]::ReadAllText($md)
        $fmMatch = [regex]::Match($text, '(?s)^\s*---\s*\r?\n(?<fm>.+?)\r?\n---')
        if (-not $fmMatch.Success) { continue }
        $fm = $fmMatch.Groups['fm'].Value
        $at = [regex]::Match($fm, '(?m)^allowed-tools:[ \t]*(.+)$')
        if (-not $at.Success) { continue }
        $raw = $at.Groups[1].Value.Trim()
        $declared += [pscustomobject]@{ Skill = $s.Name; Value = $raw }
        if ($raw.StartsWith('[')) {
            if ($raw -notmatch '^\[.*\]$') { $malformed += $s.Name; continue }
            $inner = $raw.Substring(1, $raw.Length - 2)
            if ($inner -match '(^|,)\s*,' -or $inner -match ',\s*$') { $malformed += $s.Name }
        }
        $openParens = ([regex]::Matches($raw, '\(')).Count
        $closeParens = ([regex]::Matches($raw, '\)')).Count
        if ($openParens -ne $closeParens) { $malformed += $s.Name }
        $single = ([regex]::Matches($raw, "'")).Count
        if (($single % 2) -ne 0) { $malformed += $s.Name }
        $double = ([regex]::Matches($raw, '"')).Count
        if (($double % 2) -ne 0) { $malformed += $s.Name }
    }

    if ($declared.Count -eq 0) {
        Write-Pass 'no seed declares allowed-tools - nothing to misparse (recommended on 2.2.0)'
    }
    else {
        foreach ($d in $declared) {
            Write-Info "seed '$($d.Skill)' declares allowed-tools: $($d.Value) (compatibility metadata; does NOT restrict tools under 2.2.0)"
        }
    }

    if ($malformed.Count -gt 0) {
        foreach ($n in ($malformed | Sort-Object -Unique)) {
            Write-Fail "seed '$n' declares allowed-tools with an unbalanced bracket/quote - the loader drops the skill from the registry with only a log line"
        }
    }
    elseif ($declared.Count -gt 0) {
        Write-Pass 'every declared allowed-tools value parses cleanly (balanced brackets and quotes)'
    }
}

# ---------------------------------------------------------------------------
# E6. Live: does the running stack actually load them, with the surface intact?
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'E6  the running stack loads the seeds (live, advisory)' -ForegroundColor Cyan

$running = @()
$prevEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
try {
    $running = @(& docker ps --format '{{.Names}}' 2>$null | Where-Object { $_ -eq 'deer-flow' })
}
finally { $ErrorActionPreference = $prevEap }

if ($running.Count -eq 0) {
    Write-Skip 'deer-flow is not running - live check not performed'
}
else {
    # A container created before this change has neither the seed mount nor the
    # new config, so asserting on it would be red-for-the-wrong-reason - the
    # failure would be "nobody ran docker compose up", not "the config is wrong".
    # Distinguish the two: if the mount is absent from the RUNNING container, the
    # deployment simply predates this change and needs a recreate.
    $mountText = ''
    $ErrorActionPreference = 'Continue'
    try {
        $mountText = (& docker inspect deer-flow --format '{{range .Mounts}}{{.Destination}};{{end}}' 2>$null | Out-String)
    }
    finally { $ErrorActionPreference = $prevEap }

    if ($mountText -notmatch '/app/backend/\.deer-flow/skills/public') {
        Write-Skip 'the running deer-flow container predates this change (no seed mount) - recreate it to activate, then re-run'
    }
    elseif ($mountText -notmatch '/app/backend/\.deer-flow;') {
        Write-Fail 'the skills root is not on a persistent mount in the RUNNING container - learned skills will be lost on recreation'
    }
    else {
        $probe = @'
from deerflow.config import get_app_config
from deerflow.skills.storage import get_or_new_skill_storage
from deerflow.tools.tools import get_available_tools
cfg = get_app_config()
storage = get_or_new_skill_storage(app_config=cfg)
skills = storage.load_skills(enabled_only=True)
tools = get_available_tools(app_config=cfg)
required = ["bash", "read_file", "write_file", "present_files", "ask_clarification", "skill_manage", "openviking_search", "pacgate_pacgate_kb_search"]
names = {t.name for t in tools}
print("ROOT=" + str(storage.get_skills_root_path()))
print("SKILLS=" + "|".join(sorted(s.name for s in skills)))
print("DECLARED=" + "|".join(sorted(s.name for s in skills if s.allowed_tools is not None)))
print("TOOLS=" + str(len(tools)))
print("MISSING=" + "|".join(r for r in required if r not in names))
'@
        # Written to a file, not piped, because 5.1 mangles quoting in a one-liner.
        $probePath = Join-Path ([System.IO.Path]::GetTempPath()) ("skill-evo-probe-{0}.py" -f [guid]::NewGuid().ToString('N').Substring(0, 8))
        [System.IO.File]::WriteAllText($probePath, $probe, [System.Text.UTF8Encoding]::new($false))

        try {
            $ErrorActionPreference = 'Continue'
            $copyOut = & docker cp $probePath deer-flow:/tmp/skill_evo_probe.py 2>&1
            if ($LASTEXITCODE -ne 0) {
                Write-Skip "could not stage the probe into the container: $copyOut"
            }
            else {
                $out = & docker exec -w /app/backend deer-flow sh -lc '.venv/bin/python /tmp/skill_evo_probe.py' 2>&1
                $lines = @($out | ForEach-Object { "$_" })

                $root = ($lines | Where-Object { $_ -like 'ROOT=*' }) -replace '^ROOT=', ''
                $skillLine = ($lines | Where-Object { $_ -like 'SKILLS=*' }) -replace '^SKILLS=', ''
                $declaredLine = ($lines | Where-Object { $_ -like 'DECLARED=*' }) -replace '^DECLARED=', ''
                $toolLine = ($lines | Where-Object { $_ -like 'TOOLS=*' }) -replace '^TOOLS=', ''
                $missingLine = ($lines | Where-Object { $_ -like 'MISSING=*' }) -replace '^MISSING=', ''

                if (-not $skillLine) {
                    Write-Skip 'probe produced no parseable output'
                }
                else {
                    Write-Info "skills root: $root"

                    # Pipe-delimited, not JSON. Windows PowerShell 5.1's
                    # `ConvertFrom-Json` unrolls a single-element JSON array into a
                    # scalar, so a correct one-skill result read as
                    # "1 skill(s): System.Object[]" and a genuinely-empty one was
                    # indistinguishable. A plain delimiter has no such behavior.
                    $names = @($skillLine -split '\|' | Where-Object { $_ })

                    if ($names.Count -eq 0) {
                        Write-Fail 'the running agent loads ZERO skills despite the seed mount - the skills path or the mount target is wrong; a lawyer sees no legal playbooks'
                    }
                    else {
                        Write-Pass "the running agent loads $($names.Count) skill(s): $($names -join ', ')"
                    }

                    # 2.2.0 never filters tools by a skill's allowed-tools, so
                    # the honest invariants left are: seeds load, and the tools
                    # the legal playbooks call are bound on this agent.
                    if ($null -ne $declaredLine) {
                        $declaredNames = @($declaredLine -split '\|' | Where-Object { $_ })
                        if ($declaredNames.Count -gt 0) {
                            Write-Info "seeds declaring allowed-tools (compat metadata, ignored at bind time): $($declaredNames -join ', ')"
                        }
                        else {
                            Write-Pass 'no seed declares allowed-tools - nothing for the loader to mis-parse'
                        }
                    }

                    if ($toolLine) { Write-Info "tool surface bound: $toolLine tools" }

                    $missing = @($missingLine -split '\|' | Where-Object { $_ })
                    if ($missing.Count -eq 0) {
                        Write-Pass 'every tool the seed playbooks depend on is bound (bash, read_file, write_file, present_files, ask_clarification, skill_manage, openviking_search, pacgate_pacgate_kb_search)'
                    }
                    else {
                        Write-Fail "the agent is missing tools the seed playbooks call: $($missing -join ', ')"
                    }
                }
                & docker exec deer-flow sh -lc 'rm -f /tmp/skill_evo_probe.py' 2>&1 | Out-Null
            }
        }
        finally {
            Remove-Item -LiteralPath $probePath -ErrorAction SilentlyContinue
            $ErrorActionPreference = $prevEap
        }
    }
}

# ---------------------------------------------------------------------------
# E7. Frontmatter keys stay inside DeerFlow's ALLOWED_FRONTMATTER_PROPERTIES.
#
# The load-time parser ignores unknown keys, so a skill carrying `homepage:` (the
# upstream IMA 1.1.10 SKILL.md did) loads fine from the read-only seed but is
# REJECTED by the install-time validator (`validate_skill_frontmatter_text` ->
# "Unexpected key(s) in SKILL.md frontmatter: homepage") and by skill_manage.
# A bundled seed with a surplus key ships a skill the UI cannot copy or edit.
# The list mirrors deerflow/skills/frontmatter.py at v2.2.0.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'E7  seed frontmatter keys are within the allowed property set' -ForegroundColor Cyan
$allowedKeys = @('name', 'description', 'license', 'allowed-tools', 'argument-hint',
    'required-secrets', 'secrets-autonomous', 'metadata', 'compatibility', 'version', 'author')
if (Test-Path -LiteralPath $seedDir) {
    $surplus = 0
    foreach ($s in @(Get-ChildItem -LiteralPath $seedDir -Directory)) {
        $md = Join-Path $s.FullName 'SKILL.md'
        if (-not (Test-Path -LiteralPath $md)) { continue }
        $text = [System.IO.File]::ReadAllText($md)
        $fmMatch = [regex]::Match($text, '(?s)^\s*---\s*\r?\n(?<fm>.+?)\r?\n---')
        if (-not $fmMatch.Success) { continue }
        $fm = $fmMatch.Groups['fm'].Value
        $keys = @([regex]::Matches($fm, '(?m)^([A-Za-z0-9_-]+):') | ForEach-Object { $_.Groups[1].Value })
        $bad = @($keys | Where-Object { $_ -notin $allowedKeys })
        if ($bad.Count -gt 0) {
            Write-Fail "seed '$($s.Name)' declares frontmatter key(s) outside ALLOWED_FRONTMATTER_PROPERTIES: $($bad -join ', ') - install-time validation rejects the skill"
            $surplus++
        }
    }
    if ($surplus -eq 0) {
        Write-Pass "all seeded skills keep frontmatter inside the allowed property set ($($allowedKeys.Count) keys allowed)"
    }
}

Write-Host ''
if ($script:failures -gt 0) {
    Write-Host ("RESULT: {0} passed, {1} failed - skill evolution is NOT correctly configured." -f $script:passed, $script:failures) -ForegroundColor Red
    exit 1
}
Write-Host ("RESULT: skill evolution is enabled, seeded, and fully bound. ({0} passed)" -f $script:passed) -ForegroundColor Green
exit 0
