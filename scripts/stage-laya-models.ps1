<#
.SYNOPSIS
    Stage the laya checkpoints on a machine that can reach a model host.

.DESCRIPTION
    WHY THIS EXISTS (2026-11-01).

    laya makes optional clause judgement work on the client machine, but it needs
    checkpoints on disk. The documented way is `huggingface-cli download`, and that
    was measured unusable from this region: huggingface.co resolves to
    199.16.158.12 (an X/Twitter range) and transfers at roughly 10 KB/s with Xet
    enabled. ModelScope, on Alibaba Cloud, serves the same repository at
    0.59 MB/s - about 60x faster - so this script stages from ModelScope.

    It writes an HF *cache* layout ("$OutDir/hub/models--convaiinnovations--laya/
    snapshots/<sha>/"), because that is what laya reads. It does NOT write a
    `trees/` revision listing. That detail is load-bearing: with HF_HUB_OFFLINE=1,
    `snapshot_download` cross-checks `trees/<sha>.json` against the Hub's file
    metadata and raises IncompleteSnapshotError when files are missing from it -
    which they are, because we deliberately fetch only the checkpoints. Measured:
    without trees/, the cache resolves and serves; with it, every load fails.
    `blobs/` is NOT needed either (measured), so this does not duplicate ~1.4 GB.

    COMMIT PINNING AND RESUMABLE TRANSFER (2027-01-01):
    - ModelScope's file-listing `Data.Revision` is null and per-file `Revision` is
      the last-modifying commit of each blob, NOT branch HEAD. This script used
      to fall back to the Hugging Face Hub API for branch HEAD (slow/unreachable
      from the same region) and then download with Revision=master anyway.
    - Branch HEAD is now resolved from ModelScope's own commit API
      (/api/v1/models/<repo>/commits?Revision=...&PageSize=1) and every file
      download is pinned to `Revision=<that commit SHA>` whenever resolved.
      Nothing contacts the Hugging Face Hub on the ModelScope path, and `master` moving
      mid-stage cannot mix files from two commits.
    - Downloads stream through HttpClient into `<file>.part` and resume with an
      HTTP Range header when a previous attempt left partial bytes (ModelScope
      returns 206 Partial Content - verified live). `$ProgressPreference` is
      SilentlyContinue because Invoke-WebRequest's progress bar throttles large
      downloads by 10x or more on slow links.
    - After all files verify, stale snapshot directories from earlier revisions
      are removed so `snapshots/` holds exactly ONE directory on success, which
      is what deploy/laya-serve/Dockerfile's bake-time checksum script asserts.

.PARAMETER OutDir
    Where to write the cache. For a rebuild, point it at
    deploy/laya-serve/laya-weights (the Dockerfile's COPY source).

.PARAMETER Models
    Checkpoints to stage. Default stages both, which is what an en/zh deployment
    needs: laya routes Latin text to `english` and Han to `multilingual`, and a
    missing checkpoint makes that language fail with HTTP 500.

.PARAMETER Revision
    ModelScope branch name or 40-char commit SHA. Default master.

.PARAMETER ModelScopeBaseUrl
    ModelScope host origin. Default https://modelscope.cn. Override for a
    mirror or a loopback test server.

.PARAMETER Force
    Re-download even when a file already has the right size and hash.

.PARAMETER ExpectedPins
    Test-only override for the checkpoint SHA-256 map. Production callers leave
    this unset so the release-pinned hashes above always apply.

.EXAMPLE
    pwsh -NoProfile -File scripts/stage-laya-models.ps1 -OutDir ..\laya-hf-cache

.NOTES
    Exit codes: 0 = staged and verified; 1 = a defect; 2 = cannot check (no
    network, or the host does not serve the repo).
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$OutDir,

    [ValidateSet('multilingual', 'english', 'both')]
    [string]$Models = 'both',

    [string]$Revision = 'master',

    [string]$ModelScopeBaseUrl = 'https://modelscope.cn',

    [switch]$Force,

    [hashtable]$ExpectedPins
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

Add-Type -AssemblyName System.Net.Http -ErrorAction SilentlyContinue

$Repo = 'convaiinnovations/laya'
$ModelScopeBaseUrl = $ModelScopeBaseUrl.TrimEnd('/')
$FilesApi = "${ModelScopeBaseUrl}/api/v1/models/${Repo}/repo/files?Revision=${Revision}&Recursive=true"
$CommitsApi = "${ModelScopeBaseUrl}/api/v1/models/${Repo}/commits?Revision=${Revision}&PageNumber=1&PageSize=1"
$FileApi = "${ModelScopeBaseUrl}/api/v1/models/$Repo/repo"

# Release-pinned checkpoint identities. A byte-size check is not enough:
# ModelScope can return a complete-length but wrong body (observed on
# 2026-12-18; the 842,609,210-byte download hashed to 093a3769... instead of
# the required 891102d3...), so the build correctly refused the image but only
# after the whole staging/build sequence had run. Verify here on every attempt
# and do not accept a cached file until it passes the same pin the Dockerfile
# will enforce again.
$PinnedSha256 = @{
    'model.safetensors' = '891102d372688fc2a094dac56a384bc537b87c63f21f9f3dac0be2b7cbc8d86c'
    'multilingual/model.safetensors' = '9d628fd971b700382ac6f65920a86f149777b2e748e0c955fb3b19695aa8f204'
}
if ($ExpectedPins -and $ExpectedPins.Count -gt 0) {
    $PinnedSha256 = $ExpectedPins
}

function Get-ExpectedSha256([string]$RelativePath, $Metadata) {
    if ($PinnedSha256.ContainsKey($RelativePath)) {
        return $PinnedSha256[$RelativePath]
    }
    if ($Metadata -and $Metadata.Sha256 -and $Metadata.Sha256 -match '^[0-9a-fA-F]{64}$') {
        return [string]$Metadata.Sha256
    }
    return ''
}

function Get-FileSha256([string]$Path) {
    # Streamed .NET SHA256, not Get-FileHash: Get-FileHash is a script function in
    # Microsoft.PowerShell.Utility whose autoload breaks on PS 5.1 when PS 7 module
    # directories precede the 5.1 ones on PSModulePath (verified on a dev box with
    # PowerShell 7.7 installed). Streaming also avoids loading 800 MB into memory.
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $fs = New-Object System.IO.FileStream($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        return ([System.BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToLowerInvariant()
    } finally {
        $fs.Dispose()
        $sha.Dispose()
    }
}

# A checkpoint is the files laya hands snapshot_download: the config, the weights
# and the tokenizer/encoder subdirectories. multilingual lives in a subfolder;
# english lives at the repo root. Anything else is not a checkpoint.
function Get-CheckpointFiles([string]$Name, $AllPaths) {
    if ($Name -eq 'multilingual') {
        return @($AllPaths | Where-Object { $_ -like 'multilingual/*' })
    }
    return @($AllPaths | Where-Object {
            ($_ -notlike '*/*' -and $_ -in @('config.json', 'rl_agent_config.json', 'model.safetensors')) -or
            $_ -like 'tokenizer/*' -or $_ -like 'encoder/*'
        })
}

$script:HttpClient = $null
function Get-SharedHttpClient {
    if ($null -eq $script:HttpClient) {
        $handler = New-Object System.Net.Http.HttpClientHandler
        $handler.AllowAutoRedirect = $true
        $client = New-Object System.Net.Http.HttpClient($handler)
        $client.Timeout = [TimeSpan]::FromMinutes(60)
        $client.DefaultRequestHeaders.Add('User-Agent', 'pacgate-laya-stager/1.0')
        $script:HttpClient = $client
    }
    return $script:HttpClient
}

# Stream one URL into "$Dest.part" with HTTP Range resume, then move into place.
# Returns when the transfer itself completed (hash verified by the caller BEFORE
# calling Complete-PartFile, so a hash mismatch deletes .part and retries fresh
# rather than resuming a wrong-body file forever).
function Invoke-ResumablePartDownload {
    param(
        [Parameter(Mandatory = $true)][string]$Url,
        [Parameter(Mandatory = $true)][string]$PartPath,
        [int64]$ExpectedSize = 0
    )
    $client = Get-SharedHttpClient
    $have = if (Test-Path -LiteralPath $PartPath) { [int64](Get-Item -LiteralPath $PartPath).Length } else { [int64]0 }
    if ($ExpectedSize -gt 0 -and $have -gt $ExpectedSize) {
        Remove-Item -LiteralPath $PartPath -Force
        $have = 0
    }
    # A complete-size .part from a crashed previous attempt (before the move):
    # verify it directly instead of requesting Range: bytes=<size>- (416).
    if ($ExpectedSize -gt 0 -and $have -eq $ExpectedSize) { return }

    $req = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::Get, $Url)
    if ($have -gt 0) {
        $req.Headers.Range = New-Object System.Net.Http.Headers.RangeHeaderValue($have, $null)
    }
    $resp = $null
    try {
        try {
            $resp = $client.SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead).GetAwaiter().GetResult()
        } catch {
            throw "request failed: $($_.Exception.Message)"
        }
        if (-not $resp.IsSuccessStatusCode) {
            throw "HTTP $([int]$resp.StatusCode) $($resp.ReasonPhrase)"
        }
        $append = $false
        if ($have -gt 0) {
            if ([int]$resp.StatusCode -eq 206) {
                $cr = $resp.Content.Headers.ContentRange
                if ($null -eq $cr -or $cr.From -ne $have) {
                    $crFrom = if ($null -ne $cr) { $cr.From } else { 'missing' }
                    throw "Content-Range start $crFrom does not match local .part offset $have"
                }
                $append = $true
            } else {
                # Server ignored Range and returned 200 full body: restart at 0.
                $have = 0
            }
        }

        $stream = $resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
        try {
            $mode = if ($append) { [System.IO.FileMode]::Append } else { [System.IO.FileMode]::Create }
            $fs = New-Object System.IO.FileStream($PartPath, $mode, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
            try {
                $sw = [System.Diagnostics.Stopwatch]::StartNew()
                $startBytes = $have
                $buf = New-Object byte[] (1024 * 256)
                while ($true) {
                    $read = $stream.ReadAsync($buf, 0, $buf.Length).GetAwaiter().GetResult()
                    if ($read -le 0) { break }
                    $fs.Write($buf, 0, $read)
                    $have += $read
                    if ($ExpectedSize -gt 0 -and $sw.Elapsed.TotalSeconds -ge 15) {
                        $mb = [math]::Round($have / 1MB, 1)
                        $tot = [math]::Round($ExpectedSize / 1MB, 1)
                        $spd = [math]::Round((($have - $startBytes) / 1MB) / $sw.Elapsed.TotalSeconds, 2)
                        Write-Host ("    ... {0:n1}/{1:n1} MB ({2:n2} MB/s)" -f $mb, $tot, $spd) -ForegroundColor DarkGray
                        $sw.Restart()
                    }
                }
                $fs.Flush()
            } finally {
                $fs.Dispose()
            }
        } finally {
            $stream.Dispose()
        }

        $got = if (Test-Path -LiteralPath $PartPath) { [int64](Get-Item -LiteralPath $PartPath).Length } else { [int64]0 }
        if ($ExpectedSize -gt 0 -and $got -ne $ExpectedSize) {
            throw "incomplete body: got $got of $ExpectedSize bytes (resume offset $have)"
        }
    } finally {
        if ($null -ne $resp) { $resp.Dispose() }
        $req.Dispose()
    }
}

Write-Host "laya checkpoint staging" -ForegroundColor Cyan
Write-Host "  repo     : $Repo"
Write-Host "  source   : $ModelScopeBaseUrl"
Write-Host "  out      : $OutDir"
Write-Host "  models   : $Models"
Write-Host ''

# -- 1. resolve the file list ------------------------------------------------
$listing = $null
$lastErr = $null
for ($i = 1; $i -le 6; $i++) {
    try {
        $candidate = Invoke-RestMethod -Uri $FilesApi -TimeoutSec 90
        $n = @($candidate.Data.Files).Count
        if ($n -gt 0) { $listing = $candidate; break }
        $lastErr = "listing returned 0 files (attempt $i)"
    }
    catch {
        $lastErr = "$($_.Exception.Message) (attempt $i)"
    }
    Start-Sleep -Seconds (2 * $i)
}

if (-not $listing) {
    Write-Host "  CANNOT CHECK: model host unreachable or listing truncated - $lastErr" -ForegroundColor Yellow
    Write-Host '  Run this on a machine with internet access, then copy the result.' -ForegroundColor Yellow
    exit 2
}

$paths = @($listing.Data.Files | Where-Object { $_.Type -eq 'blob' -or $_.Type -eq 'file' } | ForEach-Object { $_.Path })
if ($paths.Count -eq 0) {
    Write-Host "  CANNOT CHECK: the listing returned no usable files - the API shape may have changed." -ForegroundColor Yellow
    exit 2
}
Write-Host "  resolved $($paths.Count) file(s) in the repository"

# The commit id the cache must be keyed by AND pinned for every download URL.
# ModelScope's listing returns Data.Revision = null and per-file Revision = the
# last commit that touched THAT blob (different files have different values), so
# neither is branch HEAD. Resolve branch HEAD from ModelScope's own /commits API
# so no request ever leaves ModelScope on the normal path.
$sha = $null
if ($Revision -match '^[0-9a-fA-F]{40}$') {
    $sha = $Revision.ToLowerInvariant()
}
if (-not $sha) {
    for ($i = 1; $i -le 4 -and -not $sha; $i++) {
        try {
            $commits = Invoke-RestMethod -Uri $CommitsApi -TimeoutSec 30
            $commitList = @($commits.Data.Commit)
            if ($commitList.Count -eq 0 -or -not $commitList[0]) { $commitList = @($commits.Data) }
            foreach ($c in $commitList) {
                if (-not $c) { continue }
                $id = if ($c.Id) { [string]$c.Id } elseif ($c.id) { [string]$c.id } elseif ($c.CommitId) { [string]$c.CommitId } else { '' }
                if ($id -match '^[0-9a-fA-F]{40}$') { $sha = $id.ToLowerInvariant(); break }
            }
            if (-not $sha) {
                Write-Host "  commit API returned no 40-hex commit id (attempt $i)" -ForegroundColor DarkYellow
            }
        }
        catch {
            Write-Host "  ModelScope commit lookup failed (attempt $i): $($_.Exception.Message)" -ForegroundColor DarkYellow
        }
        if (-not $sha -and $i -lt 4) { Start-Sleep -Seconds (2 * $i) }
    }
}

# Pinned revision for download URLs: resolved commit SHA when known, else the
# requested branch name (with per-file SHA-256 checks still enforcing content).
$downloadRev = if ($sha) { $sha } else { $Revision }
if (-not $sha) {
    $sha = ([System.BitConverter]::ToString(
            [System.Security.Cryptography.SHA256]::Create().ComputeHash(
                [System.Text.Encoding]::UTF8.GetBytes("laya|$ModelScopeBaseUrl|$Revision"))) -replace '-', '').ToLowerInvariant()
    Write-Host "  WARNING: commit API unavailable; using local cache key and branch-pinned URLs (sha256 still enforced)" -ForegroundColor Yellow
}
Write-Host "  download revision: $downloadRev"
Write-Host "  cache key: $sha"

# -- 2. work out which files each checkpoint needs ---------------------------
$wanted = [System.Collections.Generic.List[string]]::new()
$sets = if ($Models -eq 'both') { @('multilingual', 'english') } else { @($Models) }
foreach ($m in $sets) {
    foreach ($f in (Get-CheckpointFiles $m $paths)) { if (-not $wanted.Contains($f)) { $wanted.Add($f) } }
}
Write-Host "  files needed: $($wanted.Count)"
Write-Host ''

# -- 3. download into the HF cache layout ------------------------------------
# Canonicalize $OutDir to an absolute path so $snapDir is always absolute too.
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path
$repoDir = Join-Path (Join-Path $OutDir 'hub') 'models--convaiinnovations--laya'
$snapRoot = Join-Path $repoDir 'snapshots'
$snapDir = Join-Path $snapRoot $sha
New-Item -ItemType Directory -Force -Path $snapDir | Out-Null

# Never leave a trees/ listing behind: see the note at the top.
$treesDir = Join-Path $repoDir 'trees'
if (Test-Path -LiteralPath $treesDir) {
    Remove-Item -LiteralPath $treesDir -Recurse -Force
    Write-Host '  removed a stale trees/ listing (it makes offline load fail)' -ForegroundColor DarkGray
}

$index = @{}
foreach ($p in $listing.Data.Files) { $index[$p.Path] = $p }

$okCount = 0
$failCount = 0
foreach ($rel in $wanted) {
    $meta = $index[$rel]
    $size = if ($meta) { [int64]$meta.Size } else { 0 }
    $expectedHash = Get-ExpectedSha256 $rel $meta
    $dest = Join-Path $snapDir ($rel -replace '/', [System.IO.Path]::DirectorySeparatorChar)
    $part = "$dest.part"
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest) | Out-Null

    if (-not $Force -and (Test-Path -LiteralPath $dest)) {
        $haveSize = (Get-Item -LiteralPath $dest).Length
        if ($size -gt 0 -and $haveSize -eq $size) {
            if (-not $expectedHash -or (Get-FileSha256 $dest) -eq $expectedHash.ToLowerInvariant()) {
                Write-Host ("  have    {0}  ({1:n1} MB)" -f $rel, ($haveSize / 1MB)) -ForegroundColor DarkGray
                $okCount++
                continue
            }
            Write-Host ("  retry   {0} - cached content hash does not match the pinned SHA-256" -f $rel) -ForegroundColor DarkYellow
            Remove-Item -LiteralPath $dest -Force
        }
    }

    # ${FileApi} braces are REQUIRED: PowerShell allows '?' inside a variable name,
    # so "$FileApi?Revision=..." expands an undefined $FileApi?Revision to nothing.
    $url = "${FileApi}?Revision=$([uri]::EscapeDataString($downloadRev))&FilePath=$([uri]::EscapeDataString($rel))"
    $attempt = 0
    $done = $false
    while (-not $done -and $attempt -lt 4) {
        $attempt++
        try {
            Invoke-ResumablePartDownload -Url $url -PartPath $part -ExpectedSize $size
            if ($expectedHash) {
                $actualHash = Get-FileSha256 $part
                if ($actualHash -ne $expectedHash.ToLowerInvariant()) {
                    # A complete-length wrong body is NOT resumable: resume would
                    # 416 on a complete-size .part and loop forever on the same
                    # bytes. Discard and fetch fresh.
                    Remove-Item -LiteralPath $part -Force
                    throw "sha256 $actualHash != expected $($expectedHash.ToLowerInvariant())"
                }
            }
            Move-Item -LiteralPath $part -Destination $dest -Force
            $done = $true
            break
        }
        catch {
            Write-Host ("  retry   {0} (attempt {1}/4, resuming from {2} bytes if partial): {3}" -f $rel, $attempt, $(if (Test-Path -LiteralPath $part) { (Get-Item -LiteralPath $part).Length } else { 0 }), $_.Exception.Message) -ForegroundColor DarkYellow
            Start-Sleep -Seconds (3 * $attempt)
        }
    }
    if (-not $done) {
        Write-Host ("  FAIL    {0} after {1} attempt(s)" -f $rel, $attempt) -ForegroundColor Red
        $failCount++
        continue
    }

    $got = (Get-Item -LiteralPath $dest).Length
    if ($size -gt 0 -and $got -ne $size) {
        Write-Host ("  FAIL    {0} - size {1} != expected {2}" -f $rel, $got, $size) -ForegroundColor Red
        $failCount++
        continue
    }
    Write-Host ("  fetched {0}  ({1:n1} MB)" -f $rel, ($got / 1MB)) -ForegroundColor Green
    $okCount++
}

# refs/main tells snapshot_download which snapshot a bare repo id resolves to.
# Written even on partial failure (so a re-run resolves the same path), but stale
# sibling snapshots are only pruned AFTER full verification below.
$refsDir = Join-Path $repoDir 'refs'
New-Item -ItemType Directory -Force -Path $refsDir | Out-Null
Set-Content -LiteralPath (Join-Path $refsDir 'main') -Value $sha -NoNewline -Encoding ascii

# -- 4. verify the layout is complete for the requested checkpoints ----------
Write-Host ''
Write-Host 'verify' -ForegroundColor Cyan
$missing = @()
foreach ($m in $sets) {
    $need = Get-CheckpointFiles $m $paths
    $haveAll = $true
    foreach ($rel in $need) {
        if (-not (Test-Path -LiteralPath (Join-Path $snapDir ($rel -replace '/', [System.IO.Path]::DirectorySeparatorChar)))) {
            $missing += $rel
            $haveAll = $false
        }
    }
    if ($haveAll) { Write-Host "  [PASS] $m is complete" -ForegroundColor Green }
    else { Write-Host "  [FAIL] $m is incomplete" -ForegroundColor Red }
}
if (Test-Path -LiteralPath $treesDir) { Write-Host '  [FAIL] a trees/ listing exists - offline load will fail' -ForegroundColor Red }

$checksumMismatch = @()
foreach ($entry in $PinnedSha256.GetEnumerator()) {
    $path = Join-Path $snapDir ($entry.Key -replace '/', [System.IO.Path]::DirectorySeparatorChar)
    if (-not (Test-Path -LiteralPath $path)) { continue }
    $actualHash = Get-FileSha256 $path
    if ($actualHash -ne $entry.Value) {
        $checksumMismatch += "$($entry.Key):$actualHash"
        Write-Host ("  [FAIL] {0} sha256 {1} != {2}" -f $entry.Key, $actualHash, $entry.Value) -ForegroundColor Red
    }
}

$totalMb = [math]::Round((Get-ChildItem -LiteralPath $snapDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB, 0)
Write-Host ''
Write-Host "  staged $okCount file(s), $totalMb MB total at $snapDir"

if ($failCount -gt 0 -or $missing.Count -gt 0 -or $checksumMismatch.Count -gt 0) {
    Write-Host "RESULT: staging INCOMPLETE ($failCount download failure(s), $($missing.Count) missing file(s), $($checksumMismatch.Count) checksum mismatch(es))." -ForegroundColor Red
    exit 1
}

# Full verification passed. Prune stale snapshot directories from earlier
# revisions and leftover .part files so the Docker bake gate (which requires
# exactly ONE directory under snapshots/) and offline snapshot_download both
# see a clean single-snapshot cache.
#
# Compare RESOLVED FULL PATHS (and $dir.Name -ne $sha as belt-and-braces), never
# $dir.FullName against a possibly-relative $snapDir: CI passes
# `-OutDir deploy/laya-serve/laya-weights` (relative), where string comparison
# `$dir.FullName -ne $snapDir` deleted the snapshot we just verified (run
# 53108902453). Also resolve $OutDir to a full path up front for all paths.
if (Test-Path -LiteralPath $snapRoot) {
    $resolvedSnapFull = [System.IO.Path]::GetFullPath($snapDir)
    foreach ($dir in @(Get-ChildItem -LiteralPath $snapRoot -Directory)) {
        $candidateFull = [System.IO.Path]::GetFullPath($dir.FullName)
        if ($dir.Name -ne $sha -and $candidateFull -ne $resolvedSnapFull) {
            Remove-Item -LiteralPath $candidateFull -Recurse -Force
            Write-Host ("  pruned old snapshot {0}" -f $dir.Name) -ForegroundColor DarkGray
        }
    }
}
foreach ($leftover in @(Get-ChildItem -LiteralPath $snapDir -Recurse -Filter '*.part' -File -ErrorAction SilentlyContinue)) {
    Remove-Item -LiteralPath $leftover.FullName -Force
}

Write-Host ''
Write-Host 'Next:' -ForegroundColor Cyan
Write-Host "  This output is the laya-serve BUILD CONTEXT for baking, not a runtime mount."
Write-Host "  From 0.2.13 the checkpoints ship inside ghcr.io/jzkk720/laya-serve, so a"
Write-Host '  client install needs no staging at all. This script is for the two cases'
Write-Host '  that baking cannot cover:'
Write-Host "    1. REBUILDING the image. Copy '$OutDir' to deploy/laya-serve/laya-weights"
Write-Host '       and rebuild:  docker build -t laya-serve:local deploy/laya-serve'
Write-Host "    2. PINNING different weights on one machine, by mounting this directory"
Write-Host '       over /home/laya/.cache/huggingface. That REPLACES the baked layer, so'
Write-Host '       it only works with a complete directory - a partial or empty one'
Write-Host '       crash-loops the container.'
Write-Host ''
Write-Host '  To use the shipped image instead, do nothing here:'
Write-Host '       docker compose --profile laya up -d laya'
Write-Host 'RESULT: checkpoints staged and verified.' -ForegroundColor Green
exit 0