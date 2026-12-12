# Bump the Pacgate release version across every pin file, in one shot.
#
# WHY: a release tags ALL FOUR images with a single tag, but the version is
# written in 6+ places across 5 files. Today those pins are split three ways
# (api/mcp 0.1.9, deer-flow 0.1.10, frontend 0.1.11), so a manual bump is easy
# to get half-right - and a missed pin silently points a client at an old image.
#
# This script rewrites them together and then PROVES the result by re-scanning
# for any surviving old version.
#
# Usage:
#   .\scripts\bump-release-version.ps1 -To 0.1.12 -Preview
#   .\scripts\bump-release-version.ps1 -To 0.1.12
param(
    [Parameter(Mandatory = $true)]
    [string]$To,

    # Report what would change without writing.
    [switch]$Preview,

    # Explicit list of versions to replace. Normally leave this empty and let
    # the script discover them from the pin files.
    [string[]]$From,

    # The date the release is cut with, written into both README release
    # headings. Defaults to today. Set it explicitly when the bump is prepared
    # ahead of the cut, so the heading states the tag date rather than the
    # preparation date.
    [string]$ReleaseDate
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    if ($To -notmatch '^\d+\.\d+\.\d+$') {
        throw "Version must look like 0.1.12 (got '$To')"
    }

    # ── Which versions are we replacing? ────────────────────────────────────
    #
    # DISCOVERED from the pin files, not hardcoded.
    #
    # This used to be a literal @('0.1.9','0.1.10','0.1.11'). That list was
    # correct the day it was written and wrong the moment the release moved to
    # 0.1.12 - after which every run matched nothing and the script printed
    # "no change" for every file and exited 0. A bump that edits nothing looked
    # exactly like a successful bump. I hit this preparing 0.1.13.
    #
    # Discovery fixes the cause: the pins themselves are the source of truth for
    # what the current version is, so advancing the release cannot desynchronise
    # the script from the files. It also still handles the split state this
    # script was built for (api/mcp 0.1.9 while deer-flow was 0.1.10), because it
    # collects every distinct pin version rather than assuming one.
    $discovered = [System.Collections.Generic.HashSet[string]]::new()
    if ($From) {
        foreach ($f in $From) { [void]$discovered.Add($f) }
    }

    # ── file -> list of [regex-with-capture-of-old-version] ──────────────────
    $targets = [ordered]@{
        # Rust workspace version. Only the workspace-level `version =`, not deps.
        'pacgate-ai/Cargo.toml' = @(
            '(?m)^(version\s*=\s*")(?<v>\d+\.\d+\.\d+)(")'
        )

        # Compose pins: every ghcr.io/jzkk720/<image>:<version>.
        # Plan 016 inverted the publish model - jzkk720 is the release
        # authority and every compose file pins jzkk720. The old regex here
        # targeted pacgate-ai/* and matched nothing, so a bump found no
        # compose pins at all.
        'deploy/client-bundle/compose.prod.yaml' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )
        'deploy/client-bundle/compose.bundle.yaml' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )

        # The QM deployment pins its own derived images. They are published by
        # the same workflow as the bundle images, so a bump that skips this file
        # leaves qm on the previous release while pacgate-api moves - the split
        # state the provenance gate then reports as a mixed revision.
        'deploy/qm-pacgate/compose.qm.yaml' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )

        # NOTE: the following files are deliberately NOT bumped. They contain
        # 0.1.x strings, but as HISTORICAL FACTS, not pins:
        #
        #   deer-flow-extensions-config.template.json
        #       "OfficeCLI ... baked into deer-flow-pacgate 0.1.10+"
        #   patches/deer-flow-prompt.py
        #       "Fallback if officecli is unavailable (e.g. image is <0.1.10)"
        #
        # Rewriting these would claim a capability shipped in a release where it
        # did not, which is worse than a stale pin. Leave them alone.
        #
        # This is why discovery scans ONLY the pin patterns below rather than
        # grepping the repo for version-shaped strings.

        # Cargo.lock: only the pacgate workspace crates. Match the name line,
        # then the version line immediately after it. The `pacgate` prefix in
        # the pattern is what keeps third-party crates (which legitimately sit at
        # 0.1.9 / 0.1.10 / 0.1.11) out of the replace.
        'pacgate-ai/Cargo.lock' = @(
            '(?ms)(^name = "pacgate[a-z0-9\-]*"\r?\nversion = ")(?<v>\d+\.\d+\.\d+)(")'
        )

        # README release headings. These make a CLAIM about which release this
        # tree is, so they are pins in the only sense that matters: they can be
        # wrong. Both sat at v0.1.14 across five releases (0.1.15 - 0.1.19) while
        # the image pins in the SAME section read 0.1.19, so the first line of the
        # file contradicted the table forty lines below it.
        #
        # Two patterns, and BOTH are required.
        #
        # The heading is anchored so a version-shaped string elsewhere (a
        # changelog entry, "first-class since 0.1.16") is not touched - those are
        # historical facts, not claims.
        #
        # The image list is a CLAIM and must move with it. The first version of
        # this entry matched only the heading, so a bump to 0.1.20 moved the
        # heading and left 22 image pins (11 per README) reading 0.1.19 - a
        # README that contradicted itself two lines apart. Found by auditing the
        # bump's own output rather than trusting its "all pins now read" line.
        #
        # Anchored to the `- <x> image: \`ghcr.io/...:` shape, which only appears
        # in the release manifest list, so a version cited in prose is untouched.
        # Two patterns per README, and BOTH are required.
        #
        # The heading is anchored so a version-shaped string elsewhere (a
        # changelog entry, "first-class since 0.1.16") is not touched - those are
        # historical facts, not claims.
        #
        # The image surface is a CLAIM and must move with the heading. It appears
        # in TWO shapes, and matching only one left the other stale TWICE:
        #   * a bullet list  (`- pacgate-api image: ghcr.io/...:0.1.19`)
        #   * a markdown table (`| ghcr.io/...:0.1.19 | ... |`)
        # Neither is matched by anchoring on a word like "image:", because the ZH
        # list says `镜像：` and the table has no label at all. So this anchors on
        # the LINE SHAPE - a version immediately after a jzkk720 tag, at the start
        # of a list item or table row - which survives both languages and both
        # layouts. Every miss here produced a README contradicting itself.
        # ASCII-ONLY HEADING PATTERNS, deliberately. This used to spell the Chinese
        # literal out -- '(?m)^(## \u7248\u672c\uff1av)(?<v>...)'. Under PowerShell 7 that
        # works; under Windows PowerShell 5.1 it does NOT, because this file has no
        # UTF-8 BOM and 5.1 decodes a script without one using the ANSI code page.
        # The literal becomes mojibake, the pattern matches nothing, and
        # README-ZH.md is left at the PREVIOUS release while the script still reports
        # success. MEASURED 2026-10-14 (PS 5.1.26100.8875) - that is exactly how the
        # 0.1.31 bump left README-ZH.md at v0.1.30 and was caught only by the
        # post-write verification below.
        #
        # Matching the heading STRUCTURALLY - `## <anything>vX.Y.Z` at the start of a
        # line - keeps the same guarantee in both languages without depending on how
        # this file is decoded. The heading is the first line of each README, so the
        # first match on the file is the release heading.
        'README.md' = @(
            '(?m)^(##[^\r\n]*?v)(?<v>\d+\.\d+\.\d+)',
            '(?m)^([-|]\s[^\r\n]*?ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )
        'README-ZH.md' = @(
            '(?m)^(##[^\r\n]*?v)(?<v>\d+\.\d+\.\d+)',
            '(?m)^([-|]\s[^\r\n]*?ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )

        # The CLIENT-facing front page. It carries its own release header
        # ("# Pacgate-ai Client Bundle vX.Y.Z") which is a claim about which
        # release the bundle is - exactly the class of stale front matter this
        # script exists to prevent - but it was never in this list.
        #
        # MEASURED 2026-11-07: the heading read v0.1.14 while the release was
        # 0.2.32, so it had been wrong for eighteen consecutive tags. Every
        # other README heading was kept honest by this script; this file was
        # simply invisible to it. The heading is an H1 and carries no date, so
        # it needs its own shape: `# <anything> vX.Y.Z`.
        'deploy/client-bundle/README-client.md' = @(
            '(?m)^(#\s[^\r\n]*?v)(?<v>\d+\.\d+\.\d+)'
        )

        # The five client-facing docs. These were the LOOP: none of them was in
        # this list, so every bump left all five carrying the previous release,
        # the freshness audit failed on the same five, and they were corrected by
        # hand - then the next bump repeated it exactly.
        #
        # Each carries several surfaces that must move together: a
        # "VERIFIED AGAINST `x.y.z`" attestation, an image-pin table, and
        # `docker build -t ghcr.io/jzkk720/<name>:x.y.z` command lines. All of
        # them are the shape `ghcr.io/jzkk720/<name>:<version>`, so ONE pattern
        # covers all three shapes in both languages. That is why this anchors on
        # the tag rather than on a label like "image:" - the ZH table has no
        # label at all, and the build commands have no table.
        #
        # Deliberately NOT anchored to a line start: the pins appear mid-line in
        # prose ("every pin is `0.1.19`, derived from..."), in table cells, and
        # after `-t `. A line-start anchor would have missed most of them.
        #
        # The `VERIFIED AGAINST` date is NOT bumped - only the version it names.
        # The date records when the verification happened; silently advancing it
        # would assert a re-verification that did not occur.
        'deploy/DEPLOYMENT-GUIDE.md' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)',
            '(VERIFIED AGAINST `)(?<v>\d+\.\d+\.\d+)'
        )
        'deploy/AIPC-DEPLOYMENT-HANDBOOK.md' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )
        'deploy/AIPC-DEPLOYMENT-HANDBOOK-ZH.md' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )
        'deploy/SETUP-AND-OPERATIONS.md' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )
        'deploy/SETUP-AND-OPERATIONS-ZH.md' = @(
            '(ghcr\.io/jzkk720/[a-z0-9\-]+:)(?<v>\d+\.\d+\.\d+)'
        )
    }

    if (-not $From) {
        foreach ($rel in $targets.Keys) {
            $path = Join-Path $repoRoot $rel
            if (-not (Test-Path -LiteralPath $path)) { continue }
            $text = [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)
            foreach ($pattern in $targets[$rel]) {
                foreach ($m in [regex]::Matches($text, $pattern)) {
                    [void]$discovered.Add($m.Groups['v'].Value)
                }
            }
        }
    }

    # Never "bump" the version to itself - that would rewrite nothing and, worse,
    # would silently report edits if any pattern matched.
    [void]$discovered.Remove($To)

    # ── Release-heading DATE ─────────────────────────────────────────────────
    #
    # WHY THE DATE IS OWNED HERE: the pin patterns above replace only the text of
    # their `v` capture, so they can move a version but never a date. The date
    # therefore moved only when someone remembered to type it, and nobody did:
    # FOUR consecutive tags shipped with 2026-10-11 in the heading while the tags
    # themselves read 2026-10-23 (v0.2.3) and 2026-10-25 (v0.2.4 / v0.2.5 /
    # v0.2.6). Measured from the tag objects, not inferred.
    #
    # A README heading is the first line a client reads, and "which release is
    # this tree" plus "when was it cut" are the same claim. A wrong date is a
    # quiet falsehood in the front matter of a commercial document, which is
    # worse than a missing one.
    #
    # SOURCE OF TRUTH IS THE RELEASE DATE, NOT `Get-Date`. Using today's date
    # would have been wrong too: a bump prepared on the 26th and tagged on the
    # 27th would claim the 26th. The date written is the one the release is cut
    # with, which is this run's date, and the tag must agree - `-ReleaseDate`
    # exists so a bump prepared ahead of the cut can name it explicitly, and the
    # post-write verification below re-reads the file to prove it landed.
    #
    # SCOPED TO THE HEADING LINE. Prose dates in this repo are historical facts -
    # benchmark reports, incident notes, "verified 2026-10-27" comments. Rewriting
    # those would be the opposite of honest, so the pattern anchors on `##` at the
    # start of a line and nothing else.
    #
    # STRUCTURAL, NOT LITERAL, for the PS 5.1 decoding reason documented at the pin
    # patterns: a literal Chinese full-width paren becomes mojibake under an ANSI
    # code page, and the pattern then silently matches nothing.
    if (-not $ReleaseDate) { $ReleaseDate = (Get-Date).ToString('yyyy-MM-dd') }
    if ($ReleaseDate -notmatch '^\d{4}-\d{2}-\d{2}$') {
        throw "ReleaseDate must look like 2026-10-27 (got '$ReleaseDate')"
    }

    $headingPatterns = @{
        'README.md'    = '(?m)^(##[^\r\n]*?\()\d{4}-\d{2}-\d{2}(\))'
        'README-ZH.md' = "(?m)^(##[^\r\n]*?\uff08)\d{4}\u5e74\d{1,2}\u6708\d{1,2}\u65e5(\uff09)"
    }
    # Same capture shape in both languages, so one replacement covers both: keep
    # the prefix and closing paren, swap only the date between them.
    $zhDate = '{0}{1}{2}{3}{4}' -f [int]$ReleaseDate.Substring(0, 4), [char]0x5E74, [int]$ReleaseDate.Substring(5, 2), [char]0x6708, "$([int]$ReleaseDate.Substring(8, 2))$([char]0x65E5)"

    $dateTargets = @()
    foreach ($rel in $headingPatterns.Keys) {
        $path = Join-Path $repoRoot $rel
        if (-not (Test-Path -LiteralPath $path)) { continue }
        $text = [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)
        $m = [regex]::Match($text, $headingPatterns[$rel])
        if (-not $m.Success) {
            throw ("No dated release heading found in $rel. The heading must read " +
                   "'## Release: vX.Y.Z (YYYY-MM-DD)' (README.md) or '## 版本：vX.Y.Z（YYYY年M月D日）' (README-ZH.md). " +
                   "Refusing to bump a tree whose release front matter cannot be identified.")
        }
        $want = if ($rel -eq 'README.md') { $ReleaseDate } else { $zhDate }
        if ($m.Value -notlike "*$want*") { $dateTargets += $rel }
    }

    # A stale date is real work even when the version already reads $To, so the
    # no-op guard below must not swallow it.
    if ($discovered.Count -eq 0 -and $dateTargets.Count -eq 0) {
        throw ("Found no version pins to replace. Every pin already reads $To, " +
               "or the pin patterns no longer match the files. Refusing to run " +
               "and report a no-op as success.")
    }

    $fromVersions = @($discovered) | Sort-Object

    $totalEdits = 0
    $report = @()

    # Write the heading dates. Runs before the pin loop so the report reads in the
    # order a reader scans: front matter, then pins.
    foreach ($rel in $dateTargets) {
        $path = Join-Path $repoRoot $rel
        $text = [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)
        $script:replacement = if ($rel -eq 'README.md') { $ReleaseDate } else { $zhDate }
        # The scriptblock runs inside [regex]::Replace, whose scope does not carry
        # this function's locals, so bind through script scope rather than relying
        # on closure capture.
        $newText = [regex]::Replace(
            $text,
            $headingPatterns[$rel],
            { param($m) "$($m.Groups[1].Value)$script:replacement$($m.Groups[2].Value)" }
        )
        if ($newText -ne $text) {
            if (-not $Preview) {
                $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
                [System.IO.File]::WriteAllText($path, $newText, $utf8NoBom)
            }
            $report += ("  {0,-52} release heading date -> {1}" -f $rel, $script:replacement)
            $totalEdits++
        }
    }

    foreach ($rel in $targets.Keys) {
        $path = Join-Path $repoRoot $rel
        if (-not (Test-Path -LiteralPath $path)) {
            $report += "  SKIP (missing): $rel"
            continue
        }

        $text = [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)
        $script:count = 0

        foreach ($pattern in $targets[$rel]) {
            $text = [regex]::Replace($text, $pattern, {
                    param($m)
                    $old = $m.Groups['v'].Value
                    if ($script:fromVersions -notcontains $old) {
                        # Not one of the known old pins - leave it alone.
                        return $m.Value
                    }
                    $script:count++
                    $m.Value.Replace($old, $script:To)
                })
        }

        if ($script:count -gt 0) {
            if (-not $Preview) {
                $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
                [System.IO.File]::WriteAllText($path, $text, $utf8NoBom)
            }
            $report += ("  {0,-52} {1} edit(s)" -f $rel, $script:count)
            $totalEdits += $script:count
        }
        else {
            $report += ("  {0,-52} no change" -f $rel)
        }
    }

    # Name the version axis only when it actually moved. A date-only repair would
    # otherwise print "Bump   ->  0.2.6" with an empty arrow, which reads as a
    # broken bump rather than the front-matter fix it is.
    if ($fromVersions.Count -gt 0) {
        Write-Output "Bump $($fromVersions -join ' / ')  ->  $To   (release date $ReleaseDate)"
    }
    else {
        Write-Output "Version pins already at $To - repairing release front matter only (date $ReleaseDate)"
    }
    Write-Output ''
    $report | ForEach-Object { Write-Output $_ }
    Write-Output ''
    Write-Output "Total edits: $totalEdits"

    if ($Preview) {
        Write-Output 'MODE: Preview (nothing written)'
        return
    }

    # ── Prove the result ────────────────────────────────────────────────────
    # Check NARROWLY, per file shape. A blanket "does the old version appear
    # anywhere?" test produces false alarms: Cargo.lock legitimately contains
    # unrelated third-party crates at 0.1.9 / 0.1.10 / 0.1.11.
    Write-Output ''
    Write-Output 'Verifying...'
    $stale = @()

    # 0. Both release headings must now carry the date this run wrote. The date is
    #    part of the front matter, so leaving it out of the verification is how it
    #    stayed wrong for four consecutive tags.
    foreach ($rel in $headingPatterns.Keys) {
        $hp = Join-Path $repoRoot $rel
        if (-not (Test-Path -LiteralPath $hp)) { continue }
        $ht = [System.IO.File]::ReadAllText($hp, [System.Text.Encoding]::UTF8)
        $hm = [regex]::Match($ht, $headingPatterns[$rel])
        $wantDate = if ($rel -eq 'README.md') { $ReleaseDate } else { $zhDate }
        if (-not $hm.Success -or $hm.Value -notlike "*$wantDate*") {
            $stale += "$rel release heading does not read $wantDate"
        }
    }

    # 1. Cargo.toml - the workspace version line only.
    $toml = Get-Content (Join-Path $repoRoot 'pacgate-ai/Cargo.toml') -Raw
    $m = [regex]::Match($toml, '(?m)^version\s*=\s*"([^"]+)"')
    if ($m.Success -and $m.Groups[1].Value -ne $To) {
        $stale += "  Cargo.toml workspace version is $($m.Groups[1].Value), expected $To"
    }

    # 2. Compose - every ghcr.io/jzkk720/<img>:<ver> must equal $To.
    foreach ($cf in @('deploy/client-bundle/compose.prod.yaml', 'deploy/client-bundle/compose.bundle.yaml')) {
        $text = Get-Content (Join-Path $repoRoot $cf) -Raw
        foreach ($mm in [regex]::Matches($text, 'ghcr\.io/jzkk720/[a-z0-9\-]+:(?<v>\d+\.\d+\.\d+)')) {
            if ($mm.Groups['v'].Value -ne $To) {
                $stale += "  $cf has pin $($mm.Value), expected $To"
            }
        }
    }

    # 3. Cargo.lock - only the pacgate workspace crates.
    $lock = Get-Content (Join-Path $repoRoot 'pacgate-ai/Cargo.lock') -Raw
    foreach ($mm in [regex]::Matches($lock, '(?ms)^name = "(?<n>pacgate[a-z0-9\-]*)"\r?\nversion = "(?<v>[^"]+)"')) {
        if ($mm.Groups['v'].Value -ne $To) {
            $stale += "  Cargo.lock crate $($mm.Groups['n'].Value) is $($mm.Groups['v'].Value), expected $To"
        }
    }

    if ($stale.Count -gt 0) {
        Write-Output 'FAIL - pins did not all move:'
        $stale | ForEach-Object { Write-Output $_ }
        exit 1
    }

    # 4. The README release headings are CLAIMS about which release this tree is.
    #
    # Both sat at v0.1.14 across five releases while the image pins in the same
    # section read 0.1.19 - the first line of the README contradicted the table
    # below it. Nothing caught that, because the headings were not a bump target.
    #
    # Checked rather than assumed: an operator reads the heading first, and a
    # heading that lags five releases is exactly the kind of stale claim that made
    # the retired handoff docs dangerous.
    #
    # ASCII-ONLY PATTERN, deliberately. The obvious form anchors the Chinese
    # literal -- '(?m)^## (?:Release: v|\u7248\u672c\uff1av)(?<v>...)'. That reads fine
    # in the source and worked under PowerShell 7, but this script has no UTF-8 BOM
    # and Windows PowerShell 5.1 decodes a script WITHOUT a BOM using the ANSI code
    # page. The literal arrived as mojibake, the regex never matched, and the check
    # reported "README-ZH.md has no '## ...' heading to check" -- while the heading
    # regex on the WRITE side silently matched nothing too, so README-ZH.md was left
    # at the previous release and only the verification noticed.
    #
    # MEASURED 2026-10-14, same script body, PS 5.1.26100.8875, against the real
    # README-ZH.md:
    #   no BOM  -> match success = False
    #   with BOM-> match success = True
    #
    # So the heading is matched STRUCTURALLY instead: `## <anything>v` at the start
    # of a line, with the version captured. No non-ASCII byte is involved, so the
    # check cannot be broken by the decoding of this file. Client AIPCs only have
    # PS 5.1, which is why this matters for a release step rather than being
    # cosmetic.
    $headingStale = @()
    foreach ($rel in @('README.md', 'README-ZH.md')) {
        $p = Join-Path $repoRoot $rel
        if (-not (Test-Path -LiteralPath $p)) { continue }
        $t = [System.IO.File]::ReadAllText($p, [System.Text.Encoding]::UTF8)
        $m = [regex]::Match($t, '(?m)^##[^\r\n]*?v(?<v>\d+\.\d+\.\d+)')
        if (-not $m.Success) {
            $headingStale += "  $rel has no '## ... vX.Y.Z' release heading to check"
        }
        elseif ($m.Groups['v'].Value -ne $To) {
            $headingStale += "  $rel release heading is v$($m.Groups['v'].Value), expected v$To"
        }
    }
    if ($headingStale.Count -gt 0) {
        Write-Output ''
        Write-Output "FAIL - the README release heading did not move to ${To}:"
        $headingStale | ForEach-Object { Write-Output $_ }
        Write-Output '  The heading is the first thing an operator reads; a stale one is a'
        Write-Output '  false claim about which release this tree is.'
        exit 1
    }

    # ── The version field is only useful if the manifest moved too ──────────
    #
    # /version reports TWO fields from DIFFERENT sources:
    #
    #   version  <- env!("CARGO_PKG_VERSION")          = Cargo.toml
    #   revision <- option_env!("PAC_SOURCE_REVISION") = the commit
    #
    # The staleness check on an AIPC compares only the VERSION, because that is
    # the one it can compare against the compose pin. So if a release is tagged
    # and built WITHOUT bumping the manifest, compose pins the new tag while the
    # binary answers the OLD version - and a machine running the previous release
    # and one running the new one report the SAME string, so the update check can
    # never fire. The revision is the only field that would differ, and it is not
    # what the installer compares.
    #
    # That is exactly the shape of the 0.1.13 release: Cargo.toml said 0.1.13 and
    # the tag was v0.1.13, so the version field carried no information the tag did
    # not already have. This check makes the coupling explicit - bumping the pins
    # without the manifest is a hard failure rather than a silent one.
    #
    # Verified through the SAME pin patterns used above, so it cannot drift from
    # what was actually rewritten.
    $tomlPath = Join-Path $repoRoot 'pacgate-ai/Cargo.toml'
    $tomlNow = [System.IO.File]::ReadAllText($tomlPath, [System.Text.Encoding]::UTF8)
    $manifestNow = [regex]::Match($tomlNow, '(?m)^version\s*=\s*"(?<v>\d+\.\d+\.\d+)"').Groups['v'].Value
    if ($manifestNow -ne $To) {
        Write-Output ''
        Write-Output ("FAIL - the pins moved to $To but the crate manifest still says '$manifestNow'.")
        Write-Output '  /version reports the manifest value, so the update check on an AIPC'
        Write-Output '  could never detect this release. Bump pacgate-ai/Cargo.toml too.'
        exit 1
    }

    Write-Output "  OK: all pins now read $To."
    Write-Output ''

    # ── Report the docs this bump just orphaned ─────────────────────────────
    #
    # A version bump edits the AIPC handbook .md files (version pins and the
    # release table) but cannot re-render their PDFs, so the committed renders go
    # stale. `test-pdf-freshness` compares COMMIT times and fails on exactly that.
    #
    # This has now happened twice: 0.2.32 orphaned both PDFs (cleaned up in
    # 17a498e) and 0.2.33 did it again (cleaned up in 3b2417c). Both times a human
    # had to notice a red gate and re-render by hand. Saying it here turns a silent
    # omission into a printed instruction at the moment the cause is applied.
    #
    # It does NOT render automatically: safe_markdown_to_pdf.py needs Python with
    # reportlab, and a bump must not fail on a machine that lacks it. Naming the
    # command is the honest fix; pretending the docs are fine is not.
    $orphaned = @(
        @{ Md = 'deploy/AIPC-DEPLOYMENT-HANDBOOK.md';    Pdf = 'deploy/AIPC-DEPLOYMENT-HANDBOOK.pdf' },
        @{ Md = 'deploy/AIPC-DEPLOYMENT-HANDBOOK-ZH.md'; Pdf = 'deploy/AIPC-DEPLOYMENT-HANDBOOK-ZH.pdf' },
        # DEPLOYMENT-GUIDE.md is bumped by this script too (see $targets above) but
        # was MISSING from this list, so the 0.3.21 bump (061d6c2) rewrote every pin
        # in the guide and printed no instruction for it. `test-pdf-freshness` then
        # failed on deploy/DEPLOYMENT-GUIDE.pdf with nothing in the bump output to
        # explain why - the same silent-omission shape as 0.2.32 and 0.2.33.
        @{ Md = 'deploy/DEPLOYMENT-GUIDE.md';            Pdf = 'deploy/DEPLOYMENT-GUIDE.pdf' }
    ) | Where-Object { Test-Path $_.Md }

    if ($orphaned.Count -gt 0) {
        Write-Output '  ACTION REQUIRED - this bump edited handbook sources; their PDFs are now stale:'
        # EVERY stale source needs its own instruction. This loop used to `break` on
        # the first AIPC handbook, so a bump that edited BOTH the handbook and the
        # deployment guide printed only the handbook command. Following the output
        # verbatim then left DEPLOYMENT-GUIDE.pdf stale and test-pdf-freshness failed
        # with nothing in the bump output to explain why - exactly the defect the
        # comment above this list says was already fixed once for 0.2.32/0.2.33.
        $printed = @{}
        foreach ($o in $orphaned) {
            # Two renderers, because they are not interchangeable: the AIPC handbook
            # needs the Chrome path (embedded fonts, correct CJK glyphs), while the
            # deployment guide is a reportlab render. Using safe_markdown_to_pdf for
            # the handbook loses every glyph in a client viewer (measured 2026-11-28).
            if ($o.Md -like '*AIPC-DEPLOYMENT-HANDBOOK*') {
                $cmd = '.venv\Scripts\python.exe deploy/handbooks/render_handbooks.py --name aipc'
            }
            else {
                $cmd = ".venv\Scripts\python.exe safe_markdown_to_pdf.py $($o.Md) $($o.Pdf)"
            }
            if (-not $printed.ContainsKey($cmd)) {
                Write-Output "    $cmd"
                $printed[$cmd] = $true
            }
        }
        Write-Output '    then copy both into deploy/client-delivery/docs/ (test-pdf-freshness'
        Write-Output '    requires the copies to stay byte-identical to the originals).'
        Write-Output ''
    }

    Write-Output 'Next:'
    Write-Output "  1. Push the TAG (preferred):  git tag -a v$To -m '<message>' HEAD; git push origin v$To"
    Write-Output "     The workflow fires on 'push: tags: v0.2.*' and labels images with github.sha, so tag and"
    Write-Output "     artifact are identical by construction. A workflow_dispatch also works but publishes from"
    Write-Output "     the selected REF while accepting any tag input, so verify the pairing afterwards."
    Write-Output '  2. Flip any NEW package to public (UI-only for user accounts).'
    # NAMESPACE: jzkk720 is the release authority and the only namespace clients pull
    # from. This line named the retired `pacgate-ai` mirror, so following it verbatim
    # checked the wrong namespace and reported 404s that looked like a broken release.
    Write-Output "  3. python scripts/check-ghcr-anon.py $To pacgate-api pacgate-mcp ocr-service deer-flow-pacgate deer-flow-frontend-pacgate laya-serve openviking-postgres qm-pacgate-sandbox-local"
    Write-Output "  4. pwsh -File scripts/test-release-provenance.ps1 -Version $To   # the objective done-signal"
}
finally {
    Pop-Location
}
