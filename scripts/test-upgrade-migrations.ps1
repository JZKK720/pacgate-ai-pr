#Requires -Version 5.1
<#
Prove that an existing client database gains the new lineage and entity-link
data without replacing schema objects on every API restart.

The fixture is deliberately populated before migration 010 runs. A schema-only
test would pass while an upgraded client kept returning its old document version.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Continue'
$repoRoot = Split-Path -Parent $PSScriptRoot
$containerName = 'pacgate-upgrade-migration-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$image = 'pgvector/pgvector:pg16'
$script:Passed = 0
$script:Failed = 0

function Add-Pass([string]$Message) {
    $script:Passed++
    Write-Host ("  [PASS] {0}" -f $Message) -ForegroundColor Green
}

function Add-Fail([string]$Message) {
    $script:Failed++
    Write-Host ("  [FAIL] {0}" -f $Message) -ForegroundColor Red
}

function Assert-Equal([object]$Expected, [object]$Actual, [string]$Message) {
    if ([string]$Expected -eq [string]$Actual) {
        Add-Pass "$Message ($Actual)"
    }
    else {
        Add-Fail "$Message (expected $Expected, got $Actual)"
    }
}

function Invoke-Psql([string]$Sql) {
    $output = $Sql | docker exec -i $containerName psql -U pacgate -d pacgate -t -A -v ON_ERROR_STOP=1 2>&1
    $code = $LASTEXITCODE
    if ($code -ne 0) {
        throw "psql failed (exit $code): $($output -join ' ')"
    }
    return (($output | ForEach-Object { [string]$_ }) -join "`n").Trim()
}

function Apply-Migration([string]$RelativePath) {
    $path = Join-Path $repoRoot $RelativePath
    if (-not (Test-Path -LiteralPath $path)) {
        throw "migration is missing: $RelativePath"
    }
    docker cp $path "$containerName`:/tmp/pacgate-migration.sql" *> $null
    if ($LASTEXITCODE -ne 0) {
        throw "could not copy migration into scratch container: $RelativePath"
    }
    $output = docker exec $containerName psql `
        -U pacgate -d pacgate -v ON_ERROR_STOP=1 `
        -f /tmp/pacgate-migration.sql 2>&1
    $code = $LASTEXITCODE
    if ($code -ne 0) {
        throw "migration failed ($RelativePath, exit $code): $($output -join ' ')"
    }
}

$docker = Get-Command docker -ErrorAction SilentlyContinue
if (-not $docker) {
    Write-Host 'CANNOT CHECK: docker is not installed.' -ForegroundColor Yellow
    exit 2
}

docker info *> $null
if ($LASTEXITCODE -ne 0) {
    Write-Host 'CANNOT CHECK: Docker daemon is not reachable.' -ForegroundColor Yellow
    exit 2
}

docker image inspect $image *> $null
if ($LASTEXITCODE -ne 0) {
    docker pull $image *> $null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "CANNOT CHECK: could not pull $image." -ForegroundColor Yellow
        exit 2
    }
}

Write-Host '=== existing-client upgrade migration gate ===' -ForegroundColor Cyan

try {
    docker run -d --name $containerName `
        -e POSTGRES_USER=pacgate `
        -e POSTGRES_PASSWORD=pacgate `
        -e POSTGRES_DB=pacgate `
        $image | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "failed to start scratch Postgres"
    }

    $ready = $false
    for ($i = 0; $i -lt 60; $i++) {
        docker exec $containerName pg_isready -U pacgate -d pacgate *> $null
        if ($LASTEXITCODE -eq 0) {
            # The image's entrypoint briefly starts a temporary server while it
            # initializes pg_hba.conf, then shuts it down and starts the final
            # server. Require consecutive successful queries after that first
            # readiness signal so migration 001 never lands in the handoff.
            $stable = 0
            for ($stableAttempt = 0; $stableAttempt -lt 6; $stableAttempt++) {
                docker exec $containerName psql -U pacgate -d pacgate -t -A `
                    -c 'SELECT 1' *> $null
                if ($LASTEXITCODE -eq 0) {
                    $stable++
                    if ($stable -ge 3) {
                        $ready = $true
                        break
                    }
                }
                else {
                    $stable = 0
                }
                Start-Sleep -Seconds 1
            }
            if ($ready) { break }
        }
        Start-Sleep -Seconds 1
    }
    if (-not $ready) {
        throw "scratch Postgres did not become ready"
    }

    Apply-Migration 'pacgate-ai\migrations\001_initial_schema.sql'
    Apply-Migration 'pacgate-ai\migrations\002_rag_schema.sql'
    Apply-Migration 'pacgate-ai\migrations\005_sanitization_state.sql'
    Apply-Migration 'pacgate-ai\migrations\009_cjk_fulltext.sql'

    $fixtureSql = @'
INSERT INTO tenants (id, name, slug)
VALUES ('10000000-0000-0000-0000-000000000001', 'Migration Test Firm', 'migration-test');

INSERT INTO users (id, tenant_id, email, role)
VALUES ('20000000-0000-0000-0000-000000000001',
        '10000000-0000-0000-0000-000000000001',
        'migration@example.invalid',
        'admin');

INSERT INTO matters (id, tenant_id, name, created_by)
VALUES ('30000000-0000-0000-0000-000000000001',
        '10000000-0000-0000-0000-000000000001',
        'Migration matter',
        '20000000-0000-0000-0000-000000000001');

INSERT INTO documents
    (id, matter_id, tenant_id, name, format, version, storage_path, owner_id)
VALUES
    ('40000000-0000-0000-0000-000000000001',
     '30000000-0000-0000-0000-000000000001',
     '10000000-0000-0000-0000-000000000001',
     'contract.txt', 'txt', 1, 'v1/contract.txt',
     '20000000-0000-0000-0000-000000000001'),
    ('40000000-0000-0000-0000-000000000002',
     '30000000-0000-0000-0000-000000000001',
     '10000000-0000-0000-0000-000000000001',
     'contract.txt', 'txt', 2, 'v2/contract.txt',
     '20000000-0000-0000-0000-000000000001');

INSERT INTO kb_chunks
    (id, tenant_id, matter_id, document_id, chunk_index, content, sanitization_state)
VALUES
    ('50000000-0000-0000-0000-000000000001',
     '10000000-0000-0000-0000-000000000001',
     '30000000-0000-0000-0000-000000000001',
     '40000000-0000-0000-0000-000000000002',
     0,
     'The buyer [CN_ID_0123456789ABCDEF] signed the revised clause.',
     'sanitized'),
    ('50000000-0000-0000-0000-000000000002',
     '10000000-0000-0000-0000-000000000001',
     '30000000-0000-0000-0000-000000000001',
     '40000000-0000-0000-0000-000000000002',
     1,
     'This ordinary sentence creates no entity link.',
     'sanitized');
'@
    $null = Invoke-Psql $fixtureSql

    $attributeBefore = Invoke-Psql @"
SELECT attnum
FROM pg_attribute
WHERE attrelid = 'kb_chunks'::regclass
  AND attname = 'content_tsv'
  AND NOT attisdropped;
"@

    Apply-Migration 'pacgate-ai\migrations\009_cjk_fulltext.sql'

    $attributeAfter = Invoke-Psql @"
SELECT attnum
FROM pg_attribute
WHERE attrelid = 'kb_chunks'::regclass
  AND attname = 'content_tsv'
  AND NOT attisdropped;
"@
    Assert-Equal $attributeBefore $attributeAfter 'migration 009 preserves content_tsv on rerun'

    Apply-Migration 'pacgate-ai\migrations\010_document_lineage.sql'

    $lineageCount = Invoke-Psql @"
SELECT count(*) FROM document_lineage
WHERE tenant_id = '10000000-0000-0000-0000-000000000001'
  AND matter_id = '30000000-0000-0000-0000-000000000001';
"@
    $entityLinkCount = Invoke-Psql @"
SELECT count(*) FROM entity_links
WHERE tenant_id = '10000000-0000-0000-0000-000000000001'
  AND matter_id = '30000000-0000-0000-0000-000000000001';
"@
    Assert-Equal 1 $lineageCount 'migration 010 backfills historical lineage'
    Assert-Equal 1 $entityLinkCount 'migration 010 backfills historical entity links'

    Apply-Migration 'pacgate-ai\migrations\010_document_lineage.sql'

    $lineageAfterRerun = Invoke-Psql @"
SELECT count(*) FROM document_lineage
WHERE tenant_id = '10000000-0000-0000-0000-000000000001'
  AND matter_id = '30000000-0000-0000-0000-000000000001';
"@
    $entityLinksAfterRerun = Invoke-Psql @"
SELECT count(*) FROM entity_links
WHERE tenant_id = '10000000-0000-0000-0000-000000000001'
  AND matter_id = '30000000-0000-0000-0000-000000000001';
"@
    Assert-Equal $lineageCount $lineageAfterRerun 'migration 010 keeps lineage counts stable on rerun'
    Assert-Equal $entityLinkCount $entityLinksAfterRerun 'migration 010 keeps entity-link counts stable on rerun'
}
catch {
    Add-Fail $_.Exception.Message
}
finally {
    docker rm -f $containerName *> $null
}

if ($script:Failed -eq 0) {
    Write-Host ("RESULT: {0} passed, 0 failed" -f $script:Passed) -ForegroundColor Green
    exit 0
}

Write-Host ("RESULT: {0} passed, {1} failed" -f $script:Passed, $script:Failed) -ForegroundColor Red
exit 1
