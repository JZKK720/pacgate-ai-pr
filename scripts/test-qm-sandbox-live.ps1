# Live contract: the running QM core must provision its configured sandbox image,
# forward resident Pacgate credentials, authenticate to pacgate-api, and reach
# OpenViking. Portal health and mounted files are prerequisites, not proof.
[CmdletBinding()]
param(
    [string]$Container = 'qm-pacgate-core',
    [string]$SandboxImage = ''
)

$ErrorActionPreference = 'Continue'
$script:failed = 0

function Check([string]$Name, [bool]$Condition, [string]$Detail = '') {
    if ($Condition) {
        Write-Host "  [PASS] $Name" -ForegroundColor Green
        return
    }
    $script:failed++
    Write-Host "  [FAIL] $Name" -ForegroundColor Red
    if ($Detail) { Write-Host "         $Detail" -ForegroundColor DarkGray }
}

Write-Host '=== qm sandbox -> pacgate-api + OpenViking ===' -ForegroundColor Cyan

$running = @(docker ps --format '{{.Names}}' 2>$null | Where-Object { $_ -eq $Container })
if ($running.Count -eq 0) {
    Write-Host "CANNOT CHECK: $Container is not running" -ForegroundColor Yellow
    exit 2
}

$probe = @'
import { randomUUID } from "node:crypto";
import { createLocalSandbox } from "./src/sandbox/local-sandbox.ts";

const image = process.env.PACGATE_PROBE_SANDBOX_IMAGE || process.env.LOCAL_SANDBOX_IMAGE;
const commandTimeoutMs = 60000;
const scope = `pacgate-live-probe-${randomUUID().slice(0, 8)}`;
const sandbox = createLocalSandbox({
  image,
  coreContainer: process.env.QM_CORE_CONTAINER,
  repoRoot: process.cwd(),
});

console.log(`QM_IMAGE ${image ?? ""}`);

let probeError;
try {
  const handle = await sandbox.provision(scope);
  const envKeys = Object.keys(handle.env ?? {}).sort();
  const required = [
    "PACGATE_API_URL",
    "PACGATE_API_EMAIL",
    "PACGATE_API_PASSWORD",
    "OPENVIKING_URL",
    "OPENVIKING_ROOT_API_KEY",
  ];
  const missing = required.filter((key) => !envKeys.includes(key));
  console.log(`QM_ENV_KEYS ${envKeys.join(",")}`);
  if (missing.length) {
    throw new Error(`sandbox resident env missing: ${missing.join(",")}`);
  }

  const [api, ov] = await Promise.all([
    sandbox.run(handle, "pacgate-qm skills", { timeoutMs: commandTimeoutMs }),
    sandbox.run(
      handle,
      'pacgate-qm ov-search --query "pacgate-live-probe" --limit 1',
      { timeoutMs: commandTimeoutMs },
    ),
  ]);
  if (api.code !== 0 || api.timedOut) {
    throw new Error(`pacgate-qm skills failed: ${api.stderr || api.stdout || `exit ${api.code}`}`);
  }
  const skills = JSON.parse(api.stdout);
  if (!Array.isArray(skills) || !skills.some((item) => item?.name === "ima-skill")) {
    throw new Error("pacgate-qm skills did not return the bundled skill catalog");
  }
  console.log(`QM_PACGATE_API_OK ${skills.length}`);

  if (ov.code !== 0 || ov.timedOut || !ov.stdout.trim()) {
    throw new Error(`OpenViking search failed: ${ov.stderr || ov.stdout || `exit ${ov.code}`}`);
  }
  JSON.parse(ov.stdout);
  console.log("QM_OPENVIKING_OK");
} catch (error) {
  probeError = error;
} finally {
  try {
    if (sandbox.destroyScope) await sandbox.destroyScope(scope);
  } catch (cleanupError) {
    if (probeError) {
      console.error(`QM sandbox cleanup also failed: ${cleanupError}`);
    } else {
      probeError = cleanupError;
    }
  }
}
if (probeError) throw probeError;
'@

$execArgs = @('exec', '-i')
if ($SandboxImage) {
    $execArgs += @('-e', "PACGATE_PROBE_SANDBOX_IMAGE=$SandboxImage")
}
$execArgs += @($Container, 'sh', '-lc', 'cd /app && node --input-type=module -')
# Capture stderr as plain strings, not PowerShell ErrorRecords: with `2>&1` in
# Windows PowerShell 5.1, stderr lines become NativeCommandError ErrorRecords and
# `Out-String` formats them with script line numbers ("At C:\...ps1:106"), which
# buries the actual probe failure in the log.
$prevEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
try {
    $outLines = $probe | & docker @execArgs 2>&1 | ForEach-Object { "$_" }
    $exitCode = $LASTEXITCODE
} finally {
    $ErrorActionPreference = $prevEap
}
$raw = $outLines -join "`n"
$text = $raw.Trim()

if ($exitCode -ne 0) {
    Check 'the running core provisions its configured sandbox image' $false `
        (($text -split "`n" | Select-Object -First 8) -join ' | ')
    Write-Host ''
    Write-Host "RESULT: QM sandbox live proof failed." -ForegroundColor Red
    exit 1
}

$apiOk = $text -match '(?m)^QM_PACGATE_API_OK\s+\d+\s*$'
$ovOk = $text -match '(?m)^QM_OPENVIKING_OK\s*$'
$envOk = $text -match '(?m)^QM_ENV_KEYS '

Check 'the running core provisions its configured sandbox image' $true
Check 'the sandbox receives the resident Pacgate and OpenViking environment' $envOk
Check 'pacgate-qm reaches pacgate-api from the sandbox' $apiOk
Check 'pacgate-qm reaches OpenViking from the sandbox' $ovOk

if ($script:failed -eq 0) {
    Write-Host ''
    Write-Host 'RESULT: QM sandbox reaches both Pacgate lanes. (4 passed)' -ForegroundColor Green
    exit 0
}
Write-Host ''
Write-Host "RESULT: $script:failed QM sandbox proof(s) failed." -ForegroundColor Red
exit 1
