# Build the client-delivery bundle ZIP for an AIPC install.
#
# WHY THIS EXISTS
#
# The documented packaging step was:
#
#     Compress-Archive deploy/client-bundle/* pacgate-client-bundle-v0.1.0.zip
#
# Measured 2026-10-29, that sweeps in things that must NEVER leave the build
# machine. On Windows a leading dot does not make a file hidden, so `*` matches
# all of these:
#
#     .env                     live PACGATE_DB_PASSWORD, PACGATE_JWT_SECRET, keys
#     .deer-flow-credentials   live deer-flow admin password
#     qm-pacgate/.env          ~15 signing secrets (CORE_SIGNING_SECRET,
#                              AUTH_SIGNING_JWK, MODEL_API_KEY, ...)
#     openviking/ov.conf       this machine's live OpenViking config
#     openviking/workspace/    runtime index + sessions, 7.29 MB / 119 files
#     data/                    2.39 GB - run DB, matter docs, client threads
#
# A first draft of this script still leaked qm-pacgate/.env and openviking/ov.conf
# because it copied those directories wholesale and only checked a hand-written
# list of top-level names. The design below is the correction.
#
# DESIGN
#   1. ALLOWLIST, not denylist: fails closed on a new secret-bearing file.
#   2. Every allowlisted path is asserted to EXIST, so a typo cannot produce a
#      bundle that is missing something the install needs.
#   3. Nested excludes are applied per file while copying, not trusted.
#   4. A forbidden-path assertion runs against the STAGING copy and refuses to
#      write the zip, so even an allowlist edit cannot ship a secret.
#   5. A size ceiling catches "somebody re-added data/".
#   6. qm is taken from its TRACKED source (deploy/qm-pacgate), mirroring
#      setup-qm.ps1, instead of the dirty runtime copy.
#
# Exit codes: 0 = written (or a clean dry run); 1 = a real problem; 2 = cannot check
#
# Usage:
#   pwsh -File scripts/package-bundle.ps1 -WhatIf
#   pwsh -File scripts/package-bundle.ps1
#   pwsh -File scripts/package-bundle.ps1 -Version 0.2.7 -OutFile C:\temp\pacgate.zip

[CmdletBinding()]
param(
    [string]$Version,
    [string]$SourceDir = 'deploy/client-bundle',
    [string]$OutFile,
    [switch]$WhatIf
)

$ErrorActionPreference = 'Continue'
Set-Location (Split-Path -Parent $PSScriptRoot)
$repoRoot = (Get-Location).Path

function Get-RepoRelativePath([string]$Path) {
    $fullPath = if ([IO.Path]::IsPathRooted($Path)) {
        [IO.Path]::GetFullPath($Path)
    } else {
        [IO.Path]::GetFullPath((Join-Path $repoRoot $Path))
    }
    $directorySeparator = [IO.Path]::DirectorySeparatorChar
    $rootPath = [IO.Path]::GetFullPath($repoRoot).TrimEnd(
        [char[]]@([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar)
    )
    $rootPrefix = "$rootPath$directorySeparator"
    if (-not $fullPath.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "package source is outside the repository: $Path"
    }
    return $fullPath.Substring($rootPrefix.Length) -replace '[\\/]', '/'
}

if (-not (Test-Path $SourceDir)) {
    Write-Host "CANNOT CHECK: source dir not found: $SourceDir" -ForegroundColor Yellow
    exit 2
}
try {
    $SourceDir = Get-RepoRelativePath $SourceDir
} catch {
    Write-Host "CANNOT CHECK: $($_.Exception.Message)" -ForegroundColor Yellow
    exit 2
}

if (-not $Version) {
    $cargo = Join-Path $repoRoot 'pacgate-ai/Cargo.toml'
    if (Test-Path $cargo) {
        $m = [regex]::Match((Get-Content $cargo -Raw), '(?m)^version\s*=\s*"(?<v>\d+\.\d+\.\d+)"')
        if ($m.Success) { $Version = $m.Groups['v'].Value }
    }
}
if (-not $Version) {
    Write-Host 'CANNOT CHECK: no version in pacgate-ai/Cargo.toml; pass -Version' -ForegroundColor Yellow
    exit 2
}

$ArtifactVersion = $Version
$expectedTag = "v$Version"
$head = (& git rev-parse --short=12 HEAD 2>$null | Out-String).Trim()
if (-not $head) {
    Write-Host 'CANNOT CHECK: no Git HEAD is available to establish bundle release provenance; pass neither a copied script nor an incomplete checkout as a release.' -ForegroundColor Yellow
    exit 2
}
$tagAtHead = (& git tag --points-at HEAD 2>$null | Where-Object { $_ -eq $expectedTag })
if (-not $tagAtHead) {
    $ArtifactVersion = "$Version-git-$head"
}
if (-not $OutFile) {
    $OutFile = Join-Path $repoRoot "pacgate-client-bundle-v$ArtifactVersion.zip"
}
elseif ([IO.Path]::GetFileName($OutFile) -notmatch [regex]::Escape($ArtifactVersion)) {
    Write-Host "REFUSING: explicit output filename must include the full artifact version '$ArtifactVersion'." -ForegroundColor Red
    Write-Host "  Output: $OutFile" -ForegroundColor Red
    Write-Host "  Use:   pacgate-client-bundle-v$ArtifactVersion.zip" -ForegroundColor Yellow
    exit 1
}

$IncludeFiles = @(
    'install.ps1'
    'setup-qm.ps1'
    'smoke-deer-flow-outputs.ps1'
    'compose.prod.yaml'
    'compose.bundle.yaml'
    'deer-flow-config.yaml'
    'render-model-profile.ps1'
    'deer-flow-extensions-config.template.json'
    'ollama-models.txt'
    'ollama-models.aipc-32g.txt'
    'openviking/ov.conf.template'
    'README-client.md'
    '.env.example'
)

$IncludeDirs = @(
    'nginx'
    'patches'
    'personas'
    'workflows'
    # Pacgate 2026-10-30: the seeded legal skills deer-flow mounts at
    # .deer-flow/skills/public. Omitting this ships a compose file that mounts a
    # directory the client does not have, and the agent silently starts with no
    # skills - the exact failure this seed corpus exists to prevent.
    'deer-flow-skills'
    # openviking/ is deliberately NOT copied wholesale: only the tracked
    # ov.conf.template is allowlisted above. Runtime ov.conf and workspace/
    # state must stay on the client.
    # qm-pacgate/ is staged from its tracked source - see $StagedDeployments.
)

$IncludeDirExcludes = @(
    'openviking\ov.conf'
    'openviking\ov.conf.bak'
    'openviking\ovcli.settings.conf'
    'openviking\workspace'
)

$StagedDeployments = @(
    @{ Name = 'qm-pacgate'; Source = 'deploy/qm-pacgate' }
    # The account-store provisioning assets (init.sql + migrations/). The
    # installer reads them from a sibling of client-bundle in a repo clone and
    # from next to install.ps1 in a bundle; either layout must have them or a
    # fresh install of OpenViking 0.5.x crash-loops (no ov_accounts table).
    @{ Name = 'openviking-postgres'; Source = 'deploy/openviking-postgres' }
)

$RepoFileAssets = @(
    @{
        Source = 'scripts/test-aipc-capacity-fit.ps1'
        Destination = 'scripts/test-aipc-capacity-fit.ps1'
    }
    # Plan 043: install.ps1 runs these from the bundle's scripts/ directory
    # (skill shadow quarantine, OpenViking skill seeding, IMA credential helper).
    @{
        Source = 'scripts/quarantine-shadowed-skills.ps1'
        Destination = 'scripts/quarantine-shadowed-skills.ps1'
    }
    @{
        Source = 'scripts/seed-openviking-skills.ps1'
        Destination = 'scripts/seed-openviking-skills.ps1'
    }
    @{
        Source = 'scripts/set-ima-credentials.ps1'
        Destination = 'scripts/set-ima-credentials.ps1'
    }
    @{
        Source = 'scripts/test-bundled-legal-skills.ps1'
        Destination = 'scripts/test-bundled-legal-skills.ps1'
    }
)

# A commit SHA (or release tag) only identifies the package when every copied
# input is exactly at HEAD. Runtime secrets and generated AIPC state are ignored
# by Git; tracked or untracked package inputs are not.
$provenanceInputs = @(
    $SourceDir
    @($StagedDeployments | ForEach-Object { $_.Source })
    @($RepoFileAssets | ForEach-Object { $_.Source })
) | Where-Object { $_ } | Sort-Object -Unique
$statusArgs = @('status', '--porcelain=v1', '--untracked-files=all', '--') + $provenanceInputs
$packageInputStatus = @(& git @statusArgs 2>$null)
$statusExit = $LASTEXITCODE
if ($statusExit -ne 0) {
    Write-Host 'CANNOT CHECK: Git could not verify the packaged input state.' -ForegroundColor Yellow
    exit 2
}
if ($packageInputStatus.Count -gt 0) {
    Write-Host 'REFUSING TO PACKAGE: package inputs differ from HEAD.' -ForegroundColor Red
    $packageInputStatus | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
    Write-Host "  Commit, stash, or revert these paths before creating v$ArtifactVersion." -ForegroundColor Yellow
    exit 1
}

function Get-GitTrackedFiles {
    $gitPath = (Get-Command git -ErrorAction Stop).Source
    $startInfo = New-Object System.Diagnostics.ProcessStartInfo
    $startInfo.FileName = $gitPath
    $startInfo.Arguments = '-c core.quotepath=false ls-files -z'
    $startInfo.WorkingDirectory = $repoRoot
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $startInfo.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
    $startInfo.StandardErrorEncoding = [Text.UTF8Encoding]::new($false)

    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $startInfo
    if (-not $process.Start()) {
        throw 'could not start git ls-files'
    }
    $stdout = $process.StandardOutput.ReadToEnd()
    $stderr = $process.StandardError.ReadToEnd()
    $process.WaitForExit()
    if ($process.ExitCode -ne 0) {
        throw "git ls-files exited $($process.ExitCode): $stderr"
    }
    return @($stdout.Split(
        [char[]]@([char]0),
        [StringSplitOptions]::RemoveEmptyEntries
    ))
}

try {
    $trackedPackageFiles = @(Get-GitTrackedFiles)
} catch {
    Write-Host 'CANNOT CHECK: Git could not enumerate tracked package inputs.' -ForegroundColor Yellow
    Write-Host "  $($_.Exception.Message)" -ForegroundColor DarkGray
    exit 2
}
$trackedFileSet = @{}
foreach ($trackedFile in $trackedPackageFiles) {
    $trackedFileSet[$trackedFile.Replace('\', '/')] = $true
}

$Forbidden = @(
    '.env'
    '.deer-flow-credentials'
    'data'
    'openviking\ov.conf'
    'openviking\ovcli.settings.conf'
    'openviking\workspace'
    'qm-pacgate\.env'
    'e2e-audit.py'
    'strength-doc-loop.py'
    'compose.e2e-override.yaml'
)

$staging = Join-Path ([System.IO.Path]::GetTempPath()) ('pacgate-bundle-' + [guid]::NewGuid().ToString('N').Substring(0, 8))

function Cleanup {
    if (Test-Path $staging) { Remove-Item -Recurse -Force $staging -ErrorAction SilentlyContinue }
}

function Copy-PackageFile([string]$Source, [string]$Destination) {
    try {
        Copy-Item -LiteralPath $Source -Destination $Destination -Force -ErrorAction Stop
    } catch {
        Write-Host "REFUSING TO PACKAGE: could not copy package input '$Source'." -ForegroundColor Red
        Write-Host "  $($_.Exception.Message)" -ForegroundColor Red
        Cleanup
        exit 1
    }
}

# Resolve a repo-relative source path (e.g. 'deploy/qm-pacgate').
function Resolve-RepoPath($rel) {
    $resolved = $repoRoot
    foreach ($segment in ($rel -split '[\\/]')) {
        if ($segment) { $resolved = Join-Path $resolved $segment }
    }
    return $resolved
}

function Resolve-PackagePath([string]$Root, [string]$Relative) {
    $resolved = $Root
    foreach ($segment in ($Relative -split '[\\/]')) {
        if ($segment) { $resolved = Join-Path $resolved $segment }
    }
    return $resolved
}

function Join-PackagePath([string]$Root, [string]$Relative) {
    return "$($Root.TrimEnd('/'))/$($Relative.TrimStart('/'))"
}

function Test-PackageFileTracked([string]$RepoRelativePath) {
    return $trackedFileSet.ContainsKey($RepoRelativePath.Replace('\', '/'))
}

function Get-TrackedPackageFilesBelow([string]$Root) {
    $prefix = "$($Root.TrimEnd('/'))/"
    return @(
        $trackedFileSet.Keys |
            Where-Object { $_.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) } |
            Sort-Object
    )
}

# ── Preflight: every allowlisted path must exist ────────────────────────────
$missing = @()
$untrackedAllowlist = @()
foreach ($f in $IncludeFiles) {
    $repoFile = Join-PackagePath $SourceDir $f
    if (-not (Test-Path (Resolve-RepoPath $repoFile))) {
        $missing += $f
    } elseif (-not (Test-PackageFileTracked $repoFile)) {
        $untrackedAllowlist += $repoFile
    }
}
foreach ($d in $IncludeDirs) {
    $repoDir = Join-PackagePath $SourceDir $d
    if (-not (Test-Path (Resolve-RepoPath $repoDir))) {
        $missing += "$d/"
    } elseif ((Get-TrackedPackageFilesBelow $repoDir).Count -eq 0) {
        $untrackedAllowlist += "$repoDir/"
    }
}
foreach ($dep in $StagedDeployments) {
    if (-not (Test-Path (Resolve-RepoPath $dep.Source))) {
        $missing += "$($dep.Source)/"
    } elseif ((Get-TrackedPackageFilesBelow $dep.Source).Count -eq 0) {
        $untrackedAllowlist += "$($dep.Source)/"
    }
}
foreach ($asset in $RepoFileAssets) {
    if (-not (Test-Path (Resolve-RepoPath $asset.Source))) {
        $missing += $asset.Source
    } elseif (-not (Test-PackageFileTracked $asset.Source)) {
        $untrackedAllowlist += $asset.Source
    }
}
if ($missing.Count -gt 0) {
    Write-Host 'REFUSING: allowlist names paths that do not exist:' -ForegroundColor Red
    $missing | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
    Write-Host '  A silently missing file produces a bundle that fails on the client.' -ForegroundColor Yellow
    exit 1
}
if ($untrackedAllowlist.Count -gt 0) {
    Write-Host 'REFUSING: allowlisted package source is not tracked by Git:' -ForegroundColor Red
    $untrackedAllowlist | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
    Write-Host '  Add the file to the release commit, or remove it from the package allowlist.' -ForegroundColor Yellow
    exit 1
}

# ── Stage ───────────────────────────────────────────────────────────────────
New-Item -ItemType Directory -Path $staging -Force | Out-Null

foreach ($f in $IncludeFiles) {
    $repoFile = Join-PackagePath $SourceDir $f
    $dest = Resolve-PackagePath $staging $f
    New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
    Copy-PackageFile -Source (Resolve-RepoPath $repoFile) -Destination $dest
}

foreach ($d in $IncludeDirs) {
    $repoDir = Join-PackagePath $SourceDir $d
    $prefix = "$repoDir/"
    foreach ($repoFile in Get-TrackedPackageFilesBelow $repoDir) {
        $rel = $repoFile.Substring($prefix.Length)
        $relWithDir = "$d/$rel"
        $skip = $false
        foreach ($ex in $IncludeDirExcludes) {
            $excluded = $ex.Replace('\', '/')
            if ($relWithDir -eq $excluded -or $relWithDir.StartsWith("$excluded/")) {
                $skip = $true
                break
            }
        }
        if ($skip) { continue }
        $dest = Resolve-PackagePath $staging $relWithDir
        New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
        Copy-PackageFile -Source (Resolve-RepoPath $repoFile) -Destination $dest
    }
}

foreach ($dep in $StagedDeployments) {
    $dstRoot = Join-Path $staging $dep.Name
    New-Item -ItemType Directory -Path $dstRoot -Force | Out-Null
    $depExclude = @('.env', 'node_modules', '.generated', '.codex')
    $prefix = "$($dep.Source.TrimEnd('/'))/"
    foreach ($repoFile in Get-TrackedPackageFilesBelow $dep.Source) {
        $rel = $repoFile.Substring($prefix.Length)
        if ($depExclude -contains (($rel -split '/')[0])) { continue }
        $dest = Resolve-PackagePath $dstRoot $rel
        New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
        Copy-PackageFile -Source (Resolve-RepoPath $repoFile) -Destination $dest
    }
}

foreach ($asset in $RepoFileAssets) {
    $src = Resolve-RepoPath $asset.Source
    $dst = Resolve-PackagePath $staging $asset.Destination
    New-Item -ItemType Directory -Path (Split-Path $dst -Parent) -Force | Out-Null
    Copy-PackageFile -Source $src -Destination $dst
}

Set-Content -Path (Join-Path $staging 'VERSION') -Value $ArtifactVersion -Encoding ASCII

# ── Assert nothing forbidden reached the staging copy ───────────────────────
#
# Compare paths RELATIVE to the staging root, not leaf names. A leaf-name test
# flagged .env.example as a leak because its name ends in ".env"; a guard people
# learn to ignore is how a real leak ships.
$leaks = @()
foreach ($bad in $Forbidden) {
    if (Test-Path -LiteralPath (Resolve-PackagePath $staging $bad)) { $leaks += $bad; continue }
    $hit = Get-ChildItem -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName.Substring($staging.Length).TrimStart('\', '/') -eq $bad }
    if ($hit) { $leaks += $bad }
}
if ($leaks.Count -gt 0) {
    Write-Host 'REFUSING TO PACKAGE: forbidden path(s) reached the staging copy:' -ForegroundColor Red
    $leaks | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
    Write-Host '  These carry live credentials or client data. Do not ship this zip.' -ForegroundColor Yellow
    Cleanup
    exit 1
}

$forbiddenLeafFiles = @(Get-ChildItem $staging -Recurse -File -Force |
    Where-Object { $_.Name -in @('.env', '.deer-flow-credentials', 'ov.conf', 'ovcli.settings.conf') })
if ($forbiddenLeafFiles.Count -gt 0) {
    Write-Host 'REFUSING TO PACKAGE: secret-bearing leaf file reached the staging copy:' -ForegroundColor Red
    $forbiddenLeafFiles | ForEach-Object {
        Write-Host "  $($_.FullName.Substring($staging.Length).TrimStart('\', '/'))" -ForegroundColor Red
    }
    Cleanup
    exit 1
}

$bytes = (Get-ChildItem $staging -Recurse -File -Force | Measure-Object Length -Sum).Sum
if ($bytes -gt 500MB) {
    Write-Host ('REFUSING TO PACKAGE: staging is {0:N1} MB - that is data, not config.' -f ($bytes / 1MB)) -ForegroundColor Red
    Cleanup
    exit 1
}

# ── Static skill scan of the bundled seeds (plan 043; decision record
#    docs/superpowers/plans/2026-10-31-third-party-skill-adoption.md) ────────
# The seeds are mounted read-only and never pass through the upload-time
# SkillScan, so the scanner has no hook on the load path. This is the
# install-time gate the decision record requires before third-party skills
# ship: every live finding must be on the reviewed waiver list
# (deer-flow-skills/skillscan-waivers.json), and a non-waived CRITICAL refuses
# to pack. Exit 2 = cannot check (deer-flow not running) is reported, not fatal,
# so an offline packaging run still works - the gate itself is also registered
# in run-all-checks.
$scanGate = Join-Path $repoRoot 'scripts/test-bundled-skill-scan.ps1'
if (Test-Path -LiteralPath $scanGate) {
    $scanLog = Join-Path ([System.IO.Path]::GetTempPath()) ("bundle-skillscan-{0}.log" -f [guid]::NewGuid().ToString('N').Substring(0, 8))
    try {
        & $scanGate *> $scanLog
        $scanCode = $LASTEXITCODE
        $scanText = if (Test-Path -LiteralPath $scanLog) { Get-Content -LiteralPath $scanLog -Raw } else { '' }
        $unwaivedCritical = ($scanText -match 'UNWAIVED finding: .*\[CRITICAL\]')
        if ($unwaivedCritical) {
            Write-Host 'REFUSING TO PACKAGE: a bundled seed carries an UNWAIVED CRITICAL skill-scan finding:' -ForegroundColor Red
            $scanText -split "`r?`n" | Where-Object { $_ -match 'UNWAIVED finding' } | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
            Cleanup
            exit 1
        }
        if ($scanCode -eq 0) {
            Write-Host '  seed skill scan: every finding on the reviewed waiver list' -ForegroundColor Green
        }
        elseif ($scanCode -eq 2) {
            Write-Host '  seed skill scan: CANNOT CHECK (deer-flow not running) - the live scanner ships inside the image; run scripts/test-bundled-skill-scan.ps1 on a running stack' -ForegroundColor Yellow
        }
        else {
            Write-Host '  seed skill scan: non-CRITICAL findings differ from the waiver list - see scripts/test-bundled-skill-scan.ps1' -ForegroundColor Yellow
        }
    }
    finally { Remove-Item -LiteralPath $scanLog -Force -ErrorAction SilentlyContinue }
}

$fileCount = (Get-ChildItem $staging -Recurse -File -Force).Count
Write-Host '=== client bundle ===' -ForegroundColor Cyan
Write-Host "  version      : $ArtifactVersion"
Write-Host "  artifact     : v$ArtifactVersion"
Write-Host "  source       : $SourceDir"
Write-Host "  files        : $fileCount"
Write-Host ('  uncompressed : {0:N2} MB' -f ($bytes / 1MB))
Write-Host "  ships        : $($IncludeFiles.Count) file(s) + $($IncludeDirs.Count) dir(s) + $($RepoFileAssets.Count) repo asset(s) + staged: $($StagedDeployments.Name -join ', ')"
Write-Host "  excluded     : $($Forbidden -join ', ')" -ForegroundColor DarkGray

if ($WhatIf) {
    Cleanup
    Write-Host ''
    Write-Host "DRY RUN: would write $OutFile (no staging left behind)." -ForegroundColor Yellow
    exit 0
}

if (Test-Path $OutFile) { Remove-Item $OutFile -Force }
try {
    Compress-Archive -Path (Join-Path $staging '*') -DestinationPath $OutFile -CompressionLevel Optimal -Force
} catch {
    Write-Host "FAILED to write the zip: $($_.Exception.Message)" -ForegroundColor Red
    Cleanup
    exit 1
}
Cleanup

if (-not (Test-Path $OutFile)) {
    Write-Host 'FAILED: the zip was not created.' -ForegroundColor Red
    exit 1
}

Write-Host ''
Write-Host ('  wrote        : {0} ({1:N2} MB)' -f $OutFile, ((Get-Item $OutFile).Length / 1MB)) -ForegroundColor Green
Write-Host '  no .env, no .deer-flow-credentials, no qm secrets, no data/ (asserted)' -ForegroundColor Green
Write-Host ''
Write-Host 'Next, on the client machine:' -ForegroundColor Cyan
Write-Host "  Expand-Archive pacgate-client-bundle-v$ArtifactVersion.zip -DestinationPath C:\pacgate -Force"
Write-Host '  cd C:\pacgate'
Write-Host '  copy .env.example .env     # first install only; fill in YOUR secrets'
Write-Host '  .\install.ps1 -Update -ModelProfile Aipc32  # existing 32 GB/16 GB AIPC: one-time model migration'
Write-Host '  .\install.ps1 -Update                       # later updates preserve the recorded profile'
exit 0
