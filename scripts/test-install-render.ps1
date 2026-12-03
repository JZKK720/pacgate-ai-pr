# Test the render-and-compare behaviour in the REAL install.ps1.
#
# WHY A HARNESS: install.ps1 requires Docker and Ollama. Rather than trust the
# logic by reading it, this runs the actual shipped file in a temp dir with
# stubbed `docker`/`ollama` on PATH, and asserts the three behaviours that
# matter:
#
#   1. first run        -> renders the file
#   2. unchanged run    -> NO rewrite, no backup  (idempotent)
#   3. changed template -> backs up the old file, writes the new one, and
#                          REPORTS what changed (the pacgate-mcp case)
#
# Case 3 is the regression this exists to prevent: a template change used to be
# dropped silently, which is how pacgate-mcp went missing on installed machines.
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$work = Join-Path $env:TEMP ("pacgate-install-test-" + [guid]::NewGuid().ToString('N').Substring(0, 8))

$pass = 0
$fail = 0
function Check($name, $cond, $detail = '') {
    if ($cond) { Write-Host "  [PASS] $name" -ForegroundColor Green; $script:pass++ }
    else { Write-Host "  [FAIL] $name  $detail" -ForegroundColor Red; $script:fail++ }
}

try {
    Write-Host "=== install.ps1 render-and-compare test ===" -ForegroundColor Cyan
    Write-Host "  temp dir: $work"
    Write-Host ""

    New-Item -ItemType Directory -Path $work -Force | Out-Null

    # ── Stub docker + ollama so the script can run without a daemon ─────────
    $stubDir = Join-Path $work '_stubs'
    New-Item -ItemType Directory -Path $stubDir -Force | Out-Null

    # docker stub: succeed, print nothing (so `ps -q` yields empty => "not running")
    Set-Content -Path (Join-Path $stubDir 'docker.cmd') -Value '@echo off`r`nexit /b 0' -Encoding ASCII
    Set-Content -Path (Join-Path $stubDir 'ollama.cmd') -Value '@echo off`r`nexit /b 0' -Encoding ASCII
    # NOTE: this used to be `$env:PATH = "$stubDir;$env:PATH"`. That mutated the
    # CALLER's environment, and because the terminal session is persistent the
    # stub dir stayed on PATH after the test finished - where it shadowed the
    # real docker.exe. A later `docker compose config --quiet` in this session
    # then returned exit 0 having run nothing at all, which is a false pass on a
    # real validation. The stub dir is now passed to the child process only.

    # ── Fixtures ────────────────────────────────────────────────────────────
    Copy-Item (Join-Path $repoRoot 'deploy/client-bundle/install.ps1') $work
    Copy-Item (Join-Path $repoRoot 'deploy/client-bundle/.env.example') $work
    Copy-Item (Join-Path $repoRoot 'deploy/client-bundle/deer-flow-extensions-config.template.json') $work
    # The OpenViking template is the OTHER render-and-compare lane. It was left on
    # render-IF-ABSENT while the extensions lane was fixed, so it needs the same
    # coverage: a template change must reach a machine whose .env already has the key.
    New-Item -ItemType Directory -Path (Join-Path $work 'openviking') -Force | Out-Null
    Copy-Item (Join-Path $repoRoot 'deploy/client-bundle/openviking/ov.conf.template') (Join-Path $work 'openviking')
    'model-a' | Set-Content (Join-Path $work 'ollama-models.txt')
    # Minimal compose so `-f compose.prod.yaml` has a target; the stub ignores it.
    "services: {}" | Set-Content (Join-Path $work 'compose.prod.yaml')

    # install.ps1 -Update refreshes the repo working tree with git. Run the fixture in a
    # throwaway repo so that step does not touch the real checkout or the network.
    # Commit AFTER the fixtures are staged so HEAD exists and `git rev-parse HEAD` works;
    # 'origin' points at the directory itself, so a fast-forward is a no-op.
    Push-Location $work
    try {
        git init -q; git checkout -q -b main
        git config user.email 'test@example.invalid'; git config user.name 'fixture'
        git add -A; git commit -qm 'fixture' --no-gpg-sign
        git remote add origin $work
    } catch {
        Write-Host "  [note] git fixture unavailable, the -Update refresh will warn and continue: $($_.Exception.Message)"
    } finally { Pop-Location }

    # .env with a usable key
    @(
        'OPENVIKING_ROOT_API_KEY=0123456789abcdef0123456789abcdef'
        'OPENVIKING_API_KEY=0123456789abcdef0123456789abcdef'
        # 0.5.x: the extensions template substitutes `` into the
        # openviking MCP header. A fixture without one leaves a literal placeholder, so
        # Case 1's 'no literal ${...}' assertion fails on a correct install.
        'OPENVIKING_SERVICE_KEY=fixture-account.fixture-user.0123456789abcdef0123456789abcdef'
        'OPENVIKING_SERVICE_USER=fixture-user'
        'PACGATE_DB_PASSWORD=fixture-db-password-0123456789abcdef'
        'PACGATE_JWT_SECRET=fixture-jwt-secret-0123456789abcdef0123456789abcdef'
        'PACGATE_API_PASSWORD=fixture-api-password-0123456789abcdef'
        'PACGATE_SANITIZER_KEY=fixture-sanitizer-key-0123456789abcdef0123456789abcdef'
    ) | Set-Content (Join-Path $work '.env')

    $workEnv = Join-Path $work '.env'
    function Get-WorkEnvKey([string]$key) {
        $m = Select-String -Path $workEnv -Pattern ("^\s*" + [regex]::Escape($key) + "\s*=(.*)$") | Select-Object -First 1
        if ($m) { return $m.Matches[0].Groups[1].Value }
        return $null
    }
    function Get-WorkEnvKeyCount([string]$key) {
        return @(Select-String -Path $workEnv -Pattern ("^\s*" + [regex]::Escape($key) + "\s*=")).Count
    }

    $run = {
        param($dir, [string[]]$ExtraArgs = @())
        # NOTE: no embedded quotes - the child reparses this command line, so quoting
        # here would pass a literal '-RotateSecrets' argument instead of the switch.
        $argList = ($ExtraArgs -join ' ')
        # Run the child with the stub directory PREPENDED to ITS OWN PATH.
        # Doing this explicitly (rather than mutating ours) keeps the caller's
        # environment clean and makes the stub visible in one place.
        #
        # The -Command fallback matters: if PATH prepending ever fails the child
        # would find the REAL docker and start touching real containers. Failing
        # loudly is the only safe behaviour for a test harness.
        $inner = @"
Set-Location '$dir'
`$env:PATH = '$stubDir;' + `$env:PATH
if (-not (Get-Command docker -CommandType Application -ErrorAction SilentlyContinue)) {
    Write-Output 'HARNESS-ERROR: no docker on PATH for the child process'
    exit 99
}
`$d = (Get-Command docker).Source
if (`$d -notlike '*_stubs*') {
    Write-Output "HARNESS-ERROR: child resolved docker to `$d, expected the stub"
    exit 98
}
`$out = & (Join-Path '$dir' 'install.ps1') -Update $argList 6>&1 2>&1
`$out | ForEach-Object { `$_ }
"@
        $tmp = Join-Path $dir '_run.ps1'
        [System.IO.File]::WriteAllText($tmp, $inner)
        # Write-Host output goes to the Information stream, which plain `2>&1`
        # does NOT capture. Redirecting 6>&1 is required, otherwise assertions
        # on the script's messages silently see nothing and can pass for the
        # wrong reason.
        $out = & pwsh -NoProfile -File $tmp 6>&1 2>&1
        return $out
    }

    $rendered = Join-Path $work 'deer-flow-extensions-config.json'

    # ── Case 1: first run renders ───────────────────────────────────────────
    Write-Host 'CASE 1: first run renders the config'
    $out1 = & $run $work
    Check 'rendered file created' (Test-Path $rendered)
    if (Test-Path $rendered) {
        $txt = Get-Content $rendered -Raw
        Check 'placeholder substituted (no literal ${...})' (-not ($txt -match '\$\{OPENVIKING'))
        # -AsByteStream is PowerShell 7-only and throws ParameterBindingException on
        # the built-in 5.1, so this check silently did not run on a client AIPC.
        # [System.IO.File]::ReadAllBytes works on both shells.
        $head = [System.IO.File]::ReadAllBytes($rendered)
        $first3 = if ($head.Length -ge 3) { ($head[0..2] -join ',') } else { '' }
        Check 'no BOM written' (-not ($first3 -eq '239,187,191'))
    }
    Check 'first run rendered OPENVIKING_CONF_CONTENT into .env' ((Get-WorkEnvKeyCount 'OPENVIKING_CONF_CONTENT') -eq 1)
    $mtime1 = if (Test-Path $rendered) { (Get-Item $rendered).LastWriteTimeUtc } else { $null }
    Write-Host ''

    # ── Case 2: unchanged run is a no-op ────────────────────────────────────
    Write-Host 'CASE 2: running again with no template change is a no-op'
    Start-Sleep -Milliseconds 1100   # ensure a rewrite would change mtime detectably
    $out2 = & $run $work
    $mtime2 = if (Test-Path $rendered) { (Get-Item $rendered).LastWriteTimeUtc } else { $null }
    Check 'file NOT rewritten (idempotent)' ($mtime1 -eq $mtime2) "mtime1=$mtime1 mtime2=$mtime2"
    Check 'no .bak created' (@(Get-ChildItem $work -Filter '*.bak.*').Count -eq 0)
    Check 'reports already-current' (($out2 -join "`n") -match 'already current')
    Write-Host ''

    # ── Case 3: template change is applied AND reported ─────────────────────
    Write-Host 'CASE 3: template change reaches an already-installed machine'
    # Inject a genuinely NEW server name. The real template already contains
    # `openviking` and `pacgate`, so adding either would not exercise the
    # gained-detection. The detection needles cover openviking/pacgate/firecrawl,
    # so inject `firecrawl` (absent from the template today) - which mirrors the
    # real 453646f scenario where `pacgate` was added to an already-rendered file.
    $tplPath = Join-Path $work 'deer-flow-extensions-config.template.json'
    $tpl = Get-Content $tplPath -Raw
    $marker = '"mcpServers": {'
    if ($tpl -notmatch [regex]::Escape($marker)) {
        Check 'template has mcpServers block' $false 'cannot inject test server'
    }
    else {
        $tpl = $tpl.Replace($marker, $marker + "`r`n    `"firecrawl`": { `"enabled`": true, `"type`": `"http`", `"url`": `"http://firecrawl:3002/mcp`" },")
        [System.IO.File]::WriteAllText($tplPath, $tpl, [System.Text.UTF8Encoding]::new($false))
    }

    $out3 = & $run $work
    $out3txt = $out3 -join "`n"
    Check 'rendered file was rewritten' ((Get-Item $rendered).LastWriteTimeUtc -ne $mtime2)
    Check 'old version backed up (.bak)' (@(Get-ChildItem $work -Filter '*.bak.*').Count -ge 1)
    Check 'CHANGE IS REPORTED (not silent)' ($out3txt -match 'MCP servers gained')
    Check 'named the gained server' ($out3txt -match 'firecrawl')
    $newTxt = Get-Content $rendered -Raw
    Check 'new content actually present in rendered file' ($newTxt -match 'firecrawl')
    Write-Host ''

    # ── Case 4: the OpenViking lane reaches an already-installed machine ────
    #
    # This is the regression the extensions lane was fixed for and this lane was
    # NOT. Before the fix the guard was `-not ($envVars.ContainsKey(
    # 'OPENVIKING_CONF_CONTENT') -and $envVars[...])`, so once .env carried the key
    # the template was never read again. The concrete consequence: commit e180fc8
    # changed the VLM from gemma4:12b-it-q8_0 (13 GB) to gemma4:12b-it-qat (7.2 GB)
    # on 2026-09-21, and every machine that had already rendered kept q8_0 -
    # silently, across every later -Update.
    #
    # Case 4 pins the KEY property: a template change is applied to a .env that
    # ALREADY has the key. Using a model-tag change makes the failure mode concrete
    # (that is the real historical drift) rather than a synthetic marker.
    Write-Host 'CASE 4: OpenViking template change reaches an already-installed machine'
    $ovBefore = Get-WorkEnvKey 'OPENVIKING_CONF_CONTENT'
    Check 'OPENVIKING_CONF_CONTENT present before the change' ($null -ne $ovBefore)
    Check '...and is a single line (not appended twice)' ((Get-WorkEnvKeyCount 'OPENVIKING_CONF_CONTENT') -eq 1)

    # Rewrite the template's VLM tag to simulate a VLM change reaching the machine.
    $ovTplPath = Join-Path $work 'openviking/ov.conf.template'
    $ovTpl = Get-Content $ovTplPath -Raw -Encoding UTF8
    # 2026-11-25: the template default IS 74b now (0.5.6 extraction needs it), so the
    # simulated change must move to a THIRD tag - swapping to the current default would
    # be a no-op and the test would pass without proving anything.
    # The swap must start from the template's CURRENT default, or it is a no-op and
    # the test would pass without proving anything. Anchored on e4b-q8_0 (the shipping
    # default since the tier fix); a future default change updates this line.
    $ovTpl = $ovTpl.Replace('nemotron-3.5-bolt:e4b-q8_0', 'nemotron-3.5-lightning:30b-a3b')
    [System.IO.File]::WriteAllText($ovTplPath, $ovTpl, [System.Text.UTF8Encoding]::new($false))

    $out4 = & $run $work
    $out4txt = $out4 -join "`n"
    $ovAfter = Get-WorkEnvKey 'OPENVIKING_CONF_CONTENT'
    Check 'template change WAS applied to .env (the defect was that it was not)' ($ovAfter -match 'lightning:30b-a3b')
    Check 'stale value is GONE (no duplicate line left above)' ((Get-WorkEnvKeyCount 'OPENVIKING_CONF_CONTENT') -eq 1)
    Check 'CHANGE IS REPORTED (not silent)' ($out4txt -match 'from template')
    Check 'named the VLM model' ($out4txt -match 'OpenViking VLM now')

    # Idempotency: an unchanged template must not rewrite .env.
    $envMtime = (Get-Item $workEnv).LastWriteTimeUtc
    Start-Sleep -Milliseconds 1100
    $out5 = & $run $work
    Check 'unchanged run does NOT rewrite .env (idempotent)' ((Get-Item $workEnv).LastWriteTimeUtc -eq $envMtime) `
        'a rewrite on every run would churn the file and could re-order/fuse lines'
    Check 'reports the OpenViking config already current' (($out5 -join "`n") -match 'OPENVIKING_CONF_CONTENT already current')
    # The account-store password placeholder must resolve to PACGATE_DB_PASSWORD.
    # Regression: install.ps1 substituted ${OPENVIKING_ROOT_API_KEY} only, so a fresh
    # install baked the literal ${POSTGRES_PASSWORD} into OPENVIKING_CONF_CONTENT and
    # the account store could not authenticate (0.5.7 crashes at startup; 0.5.6 silently
    # falls back to the file account store).
    $ovEnvNow = Get-WorkEnvKey 'OPENVIKING_CONF_CONTENT'
    Check 'account-store password placeholder is substituted in OPENVIKING_CONF_CONTENT' ($ovEnvNow -notmatch '\$\{POSTGRES_PASSWORD\}')
    Check 'account-store password matches PACGATE_DB_PASSWORD' ($ovEnvNow -match ([regex]::Escape('fixture-db-password-0123456789abcdef')))


    # The unrelated keys must survive the in-place rewrite.
    Check 'unrelated .env keys preserved' (
        ($null -ne (Get-WorkEnvKey 'PACGATE_JWT_SECRET')) -and
        ($null -ne (Get-WorkEnvKey 'OPENVIKING_API_KEY')) -and
        ($null -ne (Get-WorkEnvKey 'OPENVIKING_ROOT_API_KEY'))
    )
    Write-Host ''

    # ── Case 5: the ov.conf FILE VLM tag is propagated (the file OpenViking reads) ──
    #
    # OpenViking reads ./openviking/ov.conf, NOT OPENVIKING_CONF_CONTENT - the env
    # only seeds the file on FIRST boot. Block 4b-i-2 swaps the vlm model tag in the
    # file in place. The container-generated ov.conf holds a root_api_key that
    # DIFFERS from .env's; the swap must preserve it (rewriting the whole file from
    # the render would rotate the key and break auth). Measured 2026-11-05: the VLM
    # stayed stale across every -Update and 404'd once the old tag left Ollama.
    Write-Host 'CASE 5: ov.conf file VLM tag swapped in place, container key preserved'
    $ovTplNow = Get-Content (Join-Path $work 'openviking/ov.conf.template') -Raw
    $tplVlmNow = if ($ovTplNow -match '"vlm"\s*:\s*\{[^}]*?"model"\s*:\s*"([^"]+)"') { $Matches[1] } else { '' }
    $ovConfPath = Join-Path $work 'openviking/ov.conf'
    $containerKey = 'CONTAINER_BAKED_KEY_ffffffffffffffff'
    $ovConfBody = '{ "server": { "root_api_key": "' + $containerKey + '" }, "embedding": { "dense": { "model": "nomic-embed-text" } }, "vlm": { "provider": "ollama", "model": "gemma4:12b-it-qat", "api_base": "http://host.docker.internal:11434" } }'
    [System.IO.File]::WriteAllText($ovConfPath, $ovConfBody, [System.Text.UTF8Encoding]::new($false))
    $out6 = & $run $work
    $out6txt = $out6 -join "`n"
    $ovConfAfter = Get-Content $ovConfPath -Raw
    Check 'ov.conf VLM swapped to the template tag' ($tplVlmNow -and ($ovConfAfter -match ([regex]::Escape('"model": "' + $tplVlmNow + '"'))))
    Check 'ov.conf no longer names the stale VLM' (-not ($ovConfAfter -match 'gemma4:12b-it-qat'))
    Check 'container root_api_key PRESERVED (not rotated to the .env key)' ($ovConfAfter -match ([regex]::Escape($containerKey)))
    Check 'ov.conf change REPORTED (not silent)' ($out6txt -match 'ov.conf VLM')
    Check 'a timestamped .bak of ov.conf was written (matches .gitignore ov.conf.bak.*)' (@(Get-ChildItem "$ovConfPath.bak.*" -ErrorAction SilentlyContinue).Count -ge 1)
    Write-Host ''

    # ── Case 6: every deploy-managed ov.conf field reaches existing installs ──
    #
    # VLM-only synchronization fixed one stale field while leaving the 0.3.x
    # account store and memory settings stranded in the template. The image
    # entrypoint reads OPENVIKING_CONF_CONTENT only when ov.conf is absent, so an
    # existing file must be merged in place without rotating its generated key.
    Write-Host 'CASE 6: existing ov.conf gains account-store and memory config'
    $containerKey = 'CONTAINER_BAKED_KEY_aaaaaaaaaaaaaaaa'
    $ovConfBody = @(
        '{'
        '  "server": { "host": "0.0.0.0", "port": 1933, "root_api_key": "' + $containerKey + '", "runtime_only": true },'
        '  "storage": { "workspace": "/app/.openviking/workspace" },'
        '  "embedding": { "dense": { "provider": "ollama", "model": "nomic-embed-text", "dimension": 768 } },'
        '  "vlm": { "provider": "ollama", "model": "' + $tplVlmNow + '", "api_base": "http://host.docker.internal:11434" }'
        '}'
    ) -join "`n"
    [System.IO.File]::WriteAllText($ovConfPath, $ovConfBody, [System.Text.UTF8Encoding]::new($false))
    $backupsBefore = @(Get-ChildItem "$ovConfPath.bak.*" -ErrorAction SilentlyContinue).Count
    $out7 = & $run $work
    $out7txt = $out7 -join "`n"
    $ovConfSynced = Get-Content $ovConfPath -Raw | ConvertFrom-Json
    Check 'ov.conf account_store provider converges from template' (
        $ovConfSynced.server.account_store -and
        $ovConfSynced.server.account_store.provider -eq 'postgres'
    )
    Check 'ov.conf memory extraction protocol converges from template' (
        $ovConfSynced.memory.extraction_output_format -eq 'json'
    )
    Check 'ov.conf generated root key survives structural sync' (
        $ovConfSynced.server.root_api_key -eq $containerKey
    )
    Check 'ov.conf runtime-only state survives structural sync' (
        $ovConfSynced.server.runtime_only -eq $true
    )
    Check 'ov.conf structural change is reported' ($out7txt -match 'OpenViking ov.conf')
    Check 'ov.conf account_store password placeholder is substituted' ($ovConfSynced.server.account_store.params.password -ne '${POSTGRES_PASSWORD}')
    Check 'ov.conf account_store password equals PACGATE_DB_PASSWORD fixture' ($ovConfSynced.server.account_store.params.password -eq 'fixture-db-password-0123456789abcdef')
    Check 'structural ov.conf sync creates a backup' (
        @(Get-ChildItem "$ovConfPath.bak.*" -ErrorAction SilentlyContinue).Count -gt $backupsBefore
    )
    Write-Host ''

    # ── Case 7: a placeholder .env is REFUSED on a fresh run (no auto-rotate) ──
    # The old behaviour was a hard stop with instructions. The new contract:
    # weak secrets in an EXISTING .env are never silently rewritten - sessions
    # would be invalidated and pseudonymised entities de-correlated under the
    # operator with no warning. Rotation must be asked for (-RotateSecrets).
    Write-Host 'CASE 7: placeholder secret is refused, not silently rotated'
    $origEnv = Get-Content $workEnv -Raw
    $placeholderEnv = $origEnv -replace '(?m)^PACGATE_JWT_SECRET=.*$', 'PACGATE_JWT_SECRET=change-me-to-a-random-hex-string'
    [System.IO.File]::WriteAllText($workEnv, $placeholderEnv, [System.Text.UTF8Encoding]::new($false))
    $out7b = & $run $work
    $out7btxt = ($out7b | Out-String)
    Check 'placeholders are refused with exit output' ($out7btxt -match 'too weak' -or $out7btxt -match 'placeholders or too weak')
    Check 'JWT was NOT rotated in place' ((Get-WorkEnvKey 'PACGATE_JWT_SECRET') -eq 'change-me-to-a-random-hex-string')
    # restore for the next case
    [System.IO.File]::WriteAllText($workEnv, $origEnv, [System.Text.UTF8Encoding]::new($false))
    Write-Host ''

    # ── Case 8: -RotateSecrets rotates the rotatable three, backs up, leaves the rest
    Write-Host 'CASE 8: -RotateSecrets rewrites weak values with fresh ones'
    $weakEnv = $origEnv `
        -replace '(?m)^PACGATE_JWT_SECRET=.*$', 'PACGATE_JWT_SECRET=change-me-to-a-random-hex-string' `
        -replace '(?m)^PACGATE_SANITIZER_KEY=.*$', 'PACGATE_SANITIZER_KEY=change-me-to-a-random-hex-string'
    [System.IO.File]::WriteAllText($workEnv, $weakEnv, [System.Text.UTF8Encoding]::new($false))
    $backupsBefore = @(Get-ChildItem $work -Filter '.env.bak-*' -File).Count
    $out8 = & $run $work -ExtraArgs @('-RotateSecrets')
    $out8txt = ($out8 | Out-String)
    $newJwt = Get-WorkEnvKey 'PACGATE_JWT_SECRET'
    $newKey = Get-WorkEnvKey 'PACGATE_SANITIZER_KEY'
    $dbUnchanged = (Get-WorkEnvKey 'PACGATE_DB_PASSWORD') -eq 'fixture-db-password-0123456789abcdef'
    Check 'JWT secret was rotated to a generated value' ($newJwt -and $newJwt -ne 'change-me-to-a-random-hex-string' -and $newJwt.Length -ge 32)
    Check 'SANITIZER key was rotated to a generated value' ($newKey -and $newKey -ne 'change-me-to-a-random-hex-string' -and $newKey.Length -ge 32)
    Check 'JWT and SANITIZER are different values' ($newJwt -ne $newKey)
    Check 'PACGATE_DB_PASSWORD is NOT rotated (baked into the cluster)' $dbUnchanged
    Check 'a timestamped .env backup was taken' ((@(Get-ChildItem $work -Filter '.env.bak-*' -File).Count) -gt $backupsBefore)
    Check 'rotation is reported' ($out8txt -match '[Rr]otat')
    # restore for subsequent cases
    [System.IO.File]::WriteAllText($workEnv, $origEnv, [System.Text.UTF8Encoding]::new($false))
    Write-Host ''

    # ── Case 9: blocked key present with -RotateSecrets fails BEFORE touching anything
    # PACGATE_DB_PASSWORD cannot be rotated safely, so the run must stop before the
    # JWT/SANITIZER keys are rewritten - no half-rotated .env.
    Write-Host 'CASE 9: an unrotatable placeholder blocks the whole run untouched'
    $blockedEnv = $origEnv `
        -replace '(?m)^PACGATE_JWT_SECRET=.*$', 'PACGATE_JWT_SECRET=change-me-to-a-random-hex-string' `
        -replace '(?m)^PACGATE_DB_PASSWORD=.*$', 'PACGATE_DB_PASSWORD=change-me-to-a-strong-password'
    [System.IO.File]::WriteAllText($workEnv, $blockedEnv, [System.Text.UTF8Encoding]::new($false))
    $out9 = & $run $work -ExtraArgs @('-RotateSecrets')
    $out9txt = ($out9 | Out-String)
    Check 'blocked key reported' ($out9txt -match 'PACGATE_DB_PASSWORD')
    Check 'JWT was NOT rotated (fail-before-write)' ((Get-WorkEnvKey 'PACGATE_JWT_SECRET') -eq 'change-me-to-a-random-hex-string')
    Check 'DB password left as-is' ((Get-WorkEnvKey 'PACGATE_DB_PASSWORD') -eq 'change-me-to-a-strong-password')
    [System.IO.File]::WriteAllText($workEnv, $origEnv, [System.Text.UTF8Encoding]::new($false))
    Write-Host ''

    # ── Case 10: fresh seed generates every secret, no placeholders survive ────
    # No .env at all: the installer seeds one from .env.example and must generate
    # every change-me value, not copy the example through.
    Write-Host 'CASE 10: missing .env is seeded with generated secrets'
    $envStash = Get-Content $workEnv -Raw
    Remove-Item $workEnv -Force
    $out10 = & $run $work
    $out10txt = ($out10 | Out-String)
    Check 'a fresh .env was created' (Test-Path $workEnv)
    if (Test-Path $workEnv) {
        $seeded = Get-Content $workEnv -Raw
        Check 'no change-me placeholder survives in an assignment' (
            -not ($seeded -match '(?m)^\s*[A-Za-z_][A-Za-z0-9_]*\s*=.*change-me'))
        Check 'seeded JWT secret is generated' ((Get-WorkEnvKey 'PACGATE_JWT_SECRET').Length -ge 32)
        Check 'seeded DB password is generated' ((Get-WorkEnvKey 'PACGATE_DB_PASSWORD').Length -ge 32)
        Check 'seeded sanitizer key is generated' ((Get-WorkEnvKey 'PACGATE_SANITIZER_KEY').Length -ge 32)
    }
    # restore for the remainder of the suite
    [System.IO.File]::WriteAllText($workEnv, $envStash, [System.Text.UTF8Encoding]::new($false))
    Write-Host ''

    Write-Host "RESULT: $pass passed, $fail failed" -ForegroundColor $(if ($fail -eq 0) { 'Green' } else { 'Red' })
}
finally {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}

