# Unit test for scripts/stage-laya-models.ps1 against a loopback mock ModelScope.
#
# Proves the ModelScope optimization behavior WITHOUT downloading 1.5 GB:
#   1. Branch HEAD comes from ModelScope's own /commits API (listing Data.Revision
#      is null), never from huggingface.co, and snapshot/ folder = commit SHA.
#   2. Every download URL pins Revision=<commit SHA>, not mutable master.
#   3. A pre-existing partial .part file is resumed with HTTP Range (206) rather
#      than restarted from byte 0.
#   4. A complete-length wrong-body response (same size, wrong sha256) is rejected,
#      its .part deleted (NOT resumed from full size), and retried cleanly.
#   5. A server that ignores Range (returns 200 instead of 206) does not produce
#      a duplicated/corrupted file when a .part already exists.
#   6. Output layout has refs/main = SHA, no trees/, and stale sibling snapshots
#      are pruned so deploy/laya-serve/Dockerfile sees exactly ONE snapshot dir.
#
# Usage: pwsh -NoProfile -File scripts/test-stage-laya-models.ps1

$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
$stagerPath = Join-Path $repo 'scripts\stage-laya-models.ps1'
$launcher = if (Get-Command pwsh -ErrorAction SilentlyContinue) {
    (Get-Command pwsh -ErrorAction Stop).Source
} else {
    (Get-Command powershell.exe -ErrorAction Stop).Source
}

$script:passed = 0
$script:failed = 0
function Check([string]$Name, [bool]$Ok, [string]$Detail = '') {
    if ($Ok) {
        $script:passed++
        Write-Host "  [PASS] $Name" -ForegroundColor Green
    } else {
        $script:failed++
        Write-Host "  [FAIL] $Name" -ForegroundColor Red
        if ($Detail) { Write-Host "         $Detail" -ForegroundColor DarkGray }
    }
}

$sha = ('a' * 40)
$commitSha = $sha

# Deterministic synthetic checkpoint payloads (small enough for a fast unit test).
$utf8 = New-Object System.Text.UTF8Encoding($false)
$engWeights = [byte[]](1..200 | ForEach-Object { $_ % 256 })
$mlWeights = [byte[]](101..300 | ForEach-Object { $_ % 256 })
$configJson = $utf8.GetBytes('{"model":"laya-mock"}')
$tokJson = $utf8.GetBytes('{"tok":true}')
$rlConfigJson = $utf8.GetBytes('{"rl":true}')

function Get-ShaHex([byte[]]$Bytes) {
    $shaObj = [System.Security.Cryptography.SHA256]::Create()
    try {
        return ([BitConverter]::ToString($shaObj.ComputeHash($Bytes)) -replace '-', '').ToLowerInvariant()
    } finally {
        $shaObj.Dispose()
    }
}

$engHash = Get-ShaHex $engWeights
$mlHash = Get-ShaHex $mlWeights

$files = [ordered]@{
    'config.json' = $configJson
    'rl_agent_config.json' = $rlConfigJson
    'model.safetensors' = $engWeights
    'tokenizer/tok.json' = $tokJson
    'multilingual/config.json' = $configJson
    'multilingual/model.safetensors' = $mlWeights
    'multilingual/tokenizer/tok.json' = $tokJson
}
# File the mock should corrupt on the first download attempt only (same length).
$corruptTarget = 'model.safetensors'

# Encode file contents + hex map as base64 for the embedded Python server.
$pyFiles = @{}
foreach ($kv in $files.GetEnumerator()) {
    $pyFiles[$kv.Key] = [Convert]::ToBase64String([byte[]]$kv.Value)
}

$pyBody = @'
import base64, hashlib, json, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse, parse_qs, unquote

CFG = json.load(open(sys.argv[1], encoding="utf-8"))
PORT = int(CFG["port"])
LOG = CFG["log"]
MODE = CFG["mode"]
FILES = {k: base64.b64decode(v) for k, v in CFG["files"].items()}
CORRUPT_TARGET = CFG["corrupt"]
COMMIT = CFG["commit"]

counts = {}
log_lock = threading.Lock()

def log(line):
    with log_lock:
        with open(LOG, "a", encoding="utf-8") as f:
            f.write(line + "\n")

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send(self, code, body, extra=None):
        self.send_response(code)
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        u = urlparse(self.path)
        q = parse_qs(u.query)
        rng = self.headers.get("Range", "")
        log(f"{u.path}|{u.query}|Range={rng}")

        if "/commits" in u.path:
            payload = {"Success": True, "Data": {"Commit": [{"Id": COMMIT}]}}
            self._send(200, json.dumps(payload).encode())
            return

        if u.path.endswith("/repo/files"):
            listing = []
            for p, b in FILES.items():
                listing.append({
                    "Path": p,
                    "Type": "blob",
                    "Size": len(b),
                    "Sha256": hashlib.sha256(b).hexdigest(),
                    "Revision": "0" * 40,  # per-blob revision, deliberately NOT HEAD
                })
            payload = {"Success": True, "Data": {"Revision": None, "Files": listing}}
            self._send(200, json.dumps(payload).encode())
            return

        if u.path.endswith("/repo"):
            rev = q.get("Revision", [""])[0]
            rel = unquote(q.get("FilePath", [""])[0])
            body = FILES.get(rel)
            if body is None:
                self._send(404, b"not found")
                return

            key = (rev, rel)
            counts[key] = counts.get(key, 0) + 1
            attempt = counts[key]

            # Fault injection: complete-length wrong body on attempt 1.
            if rel == CORRUPT_TARGET and MODE in ("corrupt", "corrupt-all") and (MODE == "corrupt-all" or attempt == 1):
                body = bytes((b + 1) % 256 for b in body)

            if rng.startswith("bytes="):
                start = int(rng[6:].split("-")[0])
                if start >= len(body):
                    self._send(416, b"range not satisfiable")
                    return
                if MODE != "no-range":
                    chunk = body[start:]
                    self._send(206, chunk, {"Content-Range": f"bytes {start}-{len(body)-1}/{len(body)}"})
                    return

            self._send(200, body)
            return

        self._send(404, b"not found")

srv = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
print("READY", flush=True)
srv.serve_forever()
'@

$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("laya-stager-test-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tempRoot | Out-Null

$mockPyPath = Join-Path $tempRoot 'mock_modelscope.py'
[IO.File]::WriteAllText($mockPyPath, $pyBody, (New-Object System.Text.UTF8Encoding($false)))
$pyLauncher = if (Get-Command python -ErrorAction SilentlyContinue) {
    (Get-Command python -ErrorAction Stop).Source
} elseif (Get-Command py -ErrorAction SilentlyContinue) {
    (Get-Command py -ErrorAction Stop).Source
} else {
    Write-Host 'SKIP: python not found for the mock HTTP server' -ForegroundColor Yellow
    exit 2
}

function Get-FreePort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $p = $listener.LocalEndpoint.Port
    $listener.Stop()
    return $p
}

function Invoke-StagerCase {
    param(
        [string]$Name,
        [string]$Mode,
        [bool]$SeedPartial = $false,
        [bool]$SeedStaleSnapshot = $false,
        [bool]$UseRelativeOutDir = $false
    )
    Write-Host ''
    Write-Host "=== $Name (mode=$Mode) ===" -ForegroundColor Cyan

    $caseDir = Join-Path $tempRoot $Name
    $outDir = Join-Path $caseDir 'cache'
    $logFile = Join-Path $caseDir 'requests.log'
    New-Item -ItemType Directory -Force -Path $caseDir | Out-Null
    Set-Content -LiteralPath $logFile -Value '' -Encoding utf8

    $port = Get-FreePort
    $cfgPath = Join-Path $caseDir 'server-config.json'
    $cfgObj = @{
        commit  = $script:commitSha
        port    = $port
        log     = $logFile
        mode    = $Mode
        files   = $pyFiles
        corrupt = $corruptTarget
    }
    [IO.File]::WriteAllText($cfgPath, ($cfgObj | ConvertTo-Json -Compress), (New-Object System.Text.UTF8Encoding($false)))

    $outFile = Join-Path $caseDir 'py.out'
    $errFile = Join-Path $caseDir 'py.err'
    $proc = Start-Process -FilePath $pyLauncher -ArgumentList @($mockPyPath, $cfgPath) -WorkingDirectory $caseDir -PassThru -WindowStyle Hidden -RedirectStandardOutput $outFile -RedirectStandardError $errFile

    try {
        $ready = $false
        for ($i = 0; $i -lt 50; $i++) {
            Start-Sleep -Milliseconds 200
            if ($proc.HasExited) { break }
            try {
                $c = New-Object System.Net.Sockets.TcpClient
                $c.Connect([System.Net.IPAddress]::Loopback, $port)
                $c.Close()
                $ready = $true
                break
            } catch { }
        }
        if (-not $ready) {
            $errTxt = (Get-Content $errFile -Raw -ErrorAction SilentlyContinue) + (Get-Content $outFile -Raw -ErrorAction SilentlyContinue)
            throw "mock server did not become ready: $errTxt"
        }

        $snapDir = Join-Path $outDir "hub\models--convaiinnovations--laya\snapshots\$script:commitSha"
        if ($SeedPartial) {
            $engDest = Join-Path $snapDir 'model.safetensors'
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $engDest) | Out-Null
            # First 60 bytes already present from a "crashed" download.
            [IO.File]::WriteAllBytes("$engDest.part", $engWeights[0..59])
        }
        if ($SeedStaleSnapshot) {
            $staleDir = Join-Path $outDir 'hub\models--convaiinnovations--laya\snapshots\deadbeef00000000000000000000000000000000'
            New-Item -ItemType Directory -Force -Path $staleDir | Out-Null
            Set-Content (Join-Path $staleDir 'old.txt') 'stale'
        }

        $baseUrl = "http://127.0.0.1:$port"
        $effectiveOutDir = $outDir
        Push-Location $caseDir
        if ($UseRelativeOutDir) {
            $effectiveOutDir = Join-Path $caseDir 'rel-cache'
            $outDir = $effectiveOutDir
            $snapDir = Join-Path $outDir "hub\models--convaiinnovations--laya\snapshots\$script:commitSha"
            $relPath = 'rel-cache'
        } else {
            $relPath = $outDir
        }
        try {
            $cmd = "& '$stagerPath' -OutDir '$relPath' -ModelScopeBaseUrl '$baseUrl' -ExpectedPins @{ 'model.safetensors' = '$engHash'; 'multilingual/model.safetensors' = '$mlHash' }"
            $out = & $launcher -NoProfile -ExecutionPolicy Bypass -Command $cmd 2>&1 | Out-String
        } finally { Pop-Location }
        $code = $LASTEXITCODE

        $lines = @(Get-Content $logFile -Encoding UTF8 | Where-Object { $_ -and $_ -notmatch '^\s*$' })
        Check "$Name : exits 0" ($code -eq 0) ($out.Substring([Math]::Max(0, $out.Length - 800)))
        Check "$Name : snapshot folder is branch HEAD commit SHA" (Test-Path $snapDir)
        Check "$Name : refs/main equals commit SHA" ((Get-Content (Join-Path $outDir "hub\models--convaiinnovations--laya\refs\main") -Raw) -eq $script:commitSha)
        Check "$Name : no trees/ listing exists" (-not (Test-Path (Join-Path $outDir 'hub\models--convaiinnovations--laya\trees')))

        $singleSnap = @(Get-ChildItem (Join-Path $outDir 'hub\models--convaiinnovations--laya\snapshots') -Directory).Count -eq 1
        Check "$Name : exactly one snapshot directory remains" $singleSnap

        $engOk = (Test-Path (Join-Path $snapDir 'model.safetensors')) -and ((Get-ShaHex ([IO.File]::ReadAllBytes((Join-Path $snapDir 'model.safetensors')))) -eq $engHash)
        $mlOk = (Test-Path (Join-Path $snapDir 'multilingual\model.safetensors')) -and ((Get-ShaHex ([IO.File]::ReadAllBytes((Join-Path $snapDir 'multilingual\model.safetensors')))) -eq $mlHash)
        Check "$Name : both model.safetensors match pinned SHA-256" ($engOk -and $mlOk)

        $dlLines = @($lines | Where-Object { $_ -like '/api/v1/models/convaiinnovations/laya/repo|*' })
        $unpinned = @($dlLines | Where-Object { $_ -notmatch [regex]::Escape("Revision=$script:commitSha") })
        Check "$Name : all downloads pinned to commit SHA, never master" ($unpinned.Count -eq 0) ($unpinned -join '; ')

        if ($Mode -eq 'normal') {
            $commitHits = @($lines | Where-Object { $_ -like '*/commits?*' })
            Check "$Name : branch HEAD resolved via ModelScope /commits API" ($commitHits.Count -ge 1)

            $partialRanges = @($lines | Where-Object { $_ -match 'FilePath=model\.safetensors' -and $_ -match 'Range=bytes=60-' })
            if ($SeedPartial) {
                Check "$Name : partial .part resumed via HTTP Range bytes=60-" ($partialRanges.Count -ge 1)
            }
        }
        if ($Mode -eq 'corrupt') {
            # Attempt 1 got full 200 (200 bytes, wrong sha256). Attempt 2 must NOT
            # request Range=bytes=200- (which would 416 forever).
            $rangeOnCorrupt = @($lines | Where-Object { $_ -match 'FilePath=model\.safetensors' -and $_ -match 'Range=bytes=200-' })
            Check "$Name : wrong-body .part discarded (no 416-producing resume)" ($rangeOnCorrupt.Count -eq 0)
            $engRequests = @($lines | Where-Object { $_ -match 'FilePath=model\.safetensors\|*' -or ($_ -match 'FilePath=model\.safetensors' -and $_ -notmatch 'multilingual') })
            Check "$Name : corrupt body was retried" ($engRequests.Count -ge 2) "count=$($engRequests.Count)"
        }
        if ($Mode -eq 'no-range' -and $SeedPartial) {
            $partialRanges = @($lines | Where-Object { $_ -match 'FilePath=model\.safetensors' -and $_ -match 'Range=bytes=60-' })
            Check "$Name : requested Range even when server ignores it (200 fallback)" ($partialRanges.Count -ge 1)
        }
        if ($SeedStaleSnapshot) {
            $staleLeft = Test-Path (Join-Path $outDir 'hub\models--convaiinnovations--laya\snapshots\deadbeef00000000000000000000000000000000')
            Check "$Name : stale old snapshot pruned after verification" (-not $staleLeft)
        }
        Check "$Name : no leftover .part files" (@(Get-ChildItem $snapDir -Recurse -Filter '*.part' -File).Count -eq 0)
    }
    finally {
        if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
        $proc.Dispose()
    }
}

try {
    Invoke-StagerCase -Name 'fresh' -Mode 'normal' -SeedPartial $false -SeedStaleSnapshot $true
    Invoke-StagerCase -Name 'resume' -Mode 'normal' -SeedPartial $true
    Invoke-StagerCase -Name 'wrongbody' -Mode 'corrupt'
    Invoke-StagerCase -Name 'norange' -Mode 'no-range' -SeedPartial $true
    Invoke-StagerCase -Name 'relative-outdir' -Mode 'normal' -SeedPartial $false -SeedStaleSnapshot $true -UseRelativeOutDir $true
}
finally {
    Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
Write-Host "RESULT: $script:passed passed, $script:failed failed"
if ($script:failed -gt 0) { exit 1 }
exit 0
