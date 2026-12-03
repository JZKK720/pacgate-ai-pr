# Gates the Rust workspace and keeps the warning ratchet on the cleanest crate.
#
# Measured 2026-09-26: run-all-checks.ps1 is 21 PowerShell gates, and neither it
# nor CI (build-ghcr.yml) runs any cargo command. So every Rust assertion in this
# repo - checksum validators, the recall harness, the pipeline tests - ran only
# when a human typed the command. That is why a silent recall miss sat in four
# shipped detectors: there was no mechanism whose job was to notice.
#
# The TEST layer now covers the whole workspace because the migration, lineage,
# principal, RAG and DOCX behavior moved into crates that -p pacgate-redact never
# compiled. Clippy remains scoped to pacgate-redact: the workspace has pre-existing
# warnings outside that crate, and widening -D warnings at the same time would turn
# this gate red on arrival and train the team to disable it.
#
# Exit codes: 0 pass, 1 real failure, 2 cannot check. A "cannot check" is never a pass.

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$cargoCommand = Get-Command cargo -ErrorAction SilentlyContinue
$cargo = $null
if ($cargoCommand) {
    $cargo = if ($cargoCommand.Source) { $cargoCommand.Source } else { $cargoCommand.Definition }
}
else {
    $candidates = @()
    if ($env:USERPROFILE) {
        $candidates += (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe')
    }
    if ($env:HOME) {
        $candidates += (Join-Path $env:HOME '.cargo/bin/cargo')
        $candidates += (Join-Path $env:HOME '.cargo/bin/cargo.exe')
    }
    $cargo = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $cargo -or -not (Test-Path $cargo)) {
    Write-Host '  exit 2 - cargo is not on PATH and no user-local cargo was found; cannot check' -ForegroundColor Yellow
    exit 2
}

# The workspace root is pacgate-ai/, which is where Cargo.toml lives.
$workspace = Join-Path (Get-Location) 'pacgate-ai'
if (-not (Test-Path (Join-Path $workspace 'Cargo.toml'))) {
    Write-Host "  exit 2 - no Cargo.toml at $workspace; cannot check" -ForegroundColor Yellow
    exit 2
}

# Run a cargo subcommand and report whether it really passed.
#
# Two PowerShell bugs this shim exists to avoid, both measured on 2026-09-26:
#
#  1. `& $cargo ... 2>&1 | Out-String` then reading $LASTEXITCODE does NOT work.
#     After a pipeline, $LASTEXITCODE belongs to the pipeline's last command
#     (Out-String), not to cargo, so a failing cargo can read as success.
#  2. Under Windows PowerShell 5.1, $ErrorActionPreference = 'Stop' turns
#     cargo's stderr - merged by `2>&1` - into a terminating
#     NativeCommandError. The gate then died part-way through its own output.
#
# Symptom before the fix: exit 1 on a CLEAN tree under 5.1, exit 0 under pwsh 7.
# A gate that goes red on clean code is worse than no gate: it gets disabled.
#
# NOTE ON MEASUREMENT: do not diagnose this by piping the gate itself through
# Select-String or Out-String - that clobbers $LASTEXITCODE with the *pipeline's*
# code and makes a working gate look broken and a broken gate look fine. Run it
# with `*> $null` and read $LASTEXITCODE, or run it bare and read the console.
function Invoke-Cargo {
    param([string[]] $Arguments, [string] $Label)

    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & $cargo @Arguments 2>&1
        $code = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $previous
    }

    # Print what cargo said regardless of outcome, so a failure is diagnosable
    # from the gate's own output rather than only from re-running cargo by hand.
    $output | Out-String | Write-Host

    if ($code -ne 0) {
        Write-Host "  FAIL $Label (cargo exit $code)" -ForegroundColor Red
        return $false
    }
    return $true
}

Push-Location $workspace
try {
    Write-Host '=== Rust gate: workspace tests ===' -ForegroundColor Cyan
    if (-not (Invoke-Cargo @('test', '--workspace', '--all-targets') `
                          'cargo test --workspace --all-targets')) {
        exit 1
    }

    # SAY WHETHER THE NER MODEL ROWS ACTUALLY RAN.
    #
    # `tests/recall.rs` skips its three `model_layer_*` tests when
    # PACGATE_NER_MODEL_DIR is unset, and a skipped test still reports `ok`. Measured
    # 2026-11-10 on 0.2.34: the identical "10 passed" line comes back in 0.08s with no
    # weights and 279.29s with them. So the suite cannot distinguish "NER verified"
    # from "NER never ran", and reporting a bare PASS over that is a green claim about
    # coverage that was not exercised.
    #
    # This does NOT fail the build - the weights are 406MB and are baked into the
    # image, not checked out, so a plain dev box legitimately has none. It prints
    # which of the two situations this run is, so a reader cannot mistake one for the
    # other. The real NER proof is `-WithWeights` below, or the deployed stack's own
    # mapping rows (which carry ORG/PERSON entries when NER fires).
    $modelDir = $env:PACGATE_NER_MODEL_DIR
    $haveWeights = $modelDir -and (Test-Path (Join-Path $modelDir 'model.safetensors'))
    if ($haveWeights) {
        Write-Host "  NER model rows: EXERCISED (weights at $modelDir)" -ForegroundColor Green
    } else {
        Write-Host '  NER model rows: NOT EXERCISED - PACGATE_NER_MODEL_DIR unset or missing.' -ForegroundColor Yellow
        Write-Host '    The three model_layer_* tests skip and still report ok, so this run' -ForegroundColor DarkGray
        Write-Host '    proves the RULE layer only. To exercise the model layer:' -ForegroundColor DarkGray
        Write-Host '      docker cp pacgate-api:/app/models/ner/. $env:TEMP\ner-weights' -ForegroundColor DarkGray
        Write-Host '      $env:PACGATE_NER_MODEL_DIR="$env:TEMP\ner-weights"' -ForegroundColor DarkGray
        Write-Host '      cargo test -p pacgate-redact --test recall   # ~280s, not 0.1s' -ForegroundColor DarkGray
    }

    Write-Host '=== Rust gate: pacgate-redact clippy -D warnings ===' -ForegroundColor Cyan
    if (-not (Invoke-Cargo @('clippy', '-p', 'pacgate-redact', '--all-targets', '--', '-D', 'warnings') `
                          'cargo clippy -D warnings -p pacgate-redact')) {
        exit 1
    }

    Write-Host '  PASS Rust workspace tests; pacgate-redact clippy clean' -ForegroundColor Green
    exit 0
}
finally {
    Pop-Location
}
