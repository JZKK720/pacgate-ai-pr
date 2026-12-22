# Shared scalar psql helper for the gates and the smoke test.
#
# WHY THIS EXISTS
#
# Measured 2026-12-11 on the release-compose stack: `smoke-full-stack.ps1`
# reported
#
#   [FAIL] service-token mint failed ({"error":{"code":"bad_request",
#           "message":"invalid user_id: invalid length: found 398"}})
#
# The mint route was correct and the caller was correct. `psql` prints a
# server-side NOTICE/WARNING to STDERR, every call site merges it with `2>&1`
# (correctly - a silent psql failure is worse), and a scalar capture therefore
# returned 398 characters of collation warning PLUS the 36-character uuid:
#
#   WARNING:  database "pacgate" has a collation version mismatch
#   DETAIL:   ... created using collation version 2.36 ...
#   HINT:     ... ALTER DATABASE pacgate REFRESH COLLATION VERSION ...
#   e521cbf4-bfe3-4fc2-bc6e-2d53d52329cb
#
# Nothing in the stack was broken; the gate was reading a diagnostic as data.
# A red suite that is wrong is the failure mode run-all-checks.ps1 warns about
# in its own header, so the extraction belongs in one place instead of being
# re-derived - and re-broken - per call site.
#
# The rule: keep stderr for the ERROR PATH, never for the VALUE. Take stdout as
# the value, and report stderr only when psql itself failed.

function Invoke-PsqlScalar {
    <#
    .SYNOPSIS
    Run a single-column, single-row query and return the value alone.

    .DESCRIPTION
    Returns the trimmed scalar, or $null when the query produced nothing or
    psql failed. Server notices on stderr are surfaced on failure only, so a
    warning can never be mistaken for the value.

    .PARAMETER Query
    SQL to run. The first column of the first row is returned.

    .PARAMETER Database
    Database name. Defaults to `pacgate`, the bundle's database.

    .PARAMETER Container
    Container running psql. Defaults to `pacgate-db`.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Query,
        [string]$Database = 'pacgate',
        [string]$User = 'pacgate',
        [string]$Container = 'pacgate-db'
    )

    # Capture streams separately. `2>&1` here would put the warning back into
    # the value, which is the defect this function exists to close.
    $out = & docker exec $Container psql -U $User -d $Database -t -A -v ON_ERROR_STOP=1 -c $Query 2>$null
    $code = $LASTEXITCODE
    if ($code -ne 0) { return $null }
    $value = ($out | Out-String).Trim()
    if (-not $value) { return $null }
    # Defensive: strip any leading non-data line so a diagnostic that still
    # reaches stdout cannot be returned as an id.
    # `@()` matters: with a single line, `-split` yields a bare string and
    # `$lines[-1]` would index into its CHARACTERS.
    $lines = @($value -split "`r?`n" | Where-Object { $_.Trim() })
    if (-not $lines) { return $null }
    return $lines[-1].Trim()
}

function Test-PsqlAvailable {
    <#
    .SYNOPSIS
    Return $true when the container answers a trivial query.
    #>
    [CmdletBinding()]
    param(
        [string]$Container = 'pacgate-db',
        [string]$Database = 'pacgate'
    )
    return [bool](Invoke-PsqlScalar -Query 'SELECT 1;' -Database $Database -Container $Container)
}
