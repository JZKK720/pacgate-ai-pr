# Mutation test for the qm bootstrap + port-coupling checks.
#
# Same reasoning as test-workflow-mutations.ps1: a check that cannot fail reports
# as coverage. The port-coupling assertions were added because R1 of
# deploy/qm-pacgate/INTEGRATION-MAP.md was an unvalidated assumption - qm reaches
# the main stack only over hardcoded HOST ports, and nothing checked the two files
# agreed. If those assertions cannot go red, R1 is still unvalidated and we have
# only added a green line.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

. (Join-Path $PSScriptRoot 'lib/mutation-harness.ps1')

$prod = 'deploy/client-bundle/compose.prod.yaml'
$qmCfg = 'deploy/qm-pacgate/qm.config.jsonc'
# The qm compose is where the host-port coupling lives from 0.1.18 onward: the `sandbox`
# config block was retired, so the sandbox tool env moved to FLY_RESIDENT_ENV_* variables.
# Mutations below target whichever surface currently carries the coupling.
$qmCompose = 'deploy/qm-pacgate/compose.qm.yaml'
$setup = 'deploy/client-bundle/setup-qm.ps1'
$test = './scripts/audit-qm-bootstrap.ps1'

Write-Host '=== Mutation test: qm bootstrap + port coupling ==='
Write-Output ''

$mutations = @(
    # --- port coupling (R1) -------------------------------------------------
    @{ N = 'the main stack stops publishing a port qm reaches'
       File = $prod
       Rx   = '(?m)^\s*-\s*"8089:80"\s*$'
       To   = '      - "8088:80"'
       Want = 'the main stack publishes host port 8089, which qm reaches via host.docker.internal' }

    @{ N = 'qm reaches a host port the main stack does not publish'
       File = $qmCompose
       From = 'http://host.docker.internal:8089/pacgate'
       To   = 'http://host.docker.internal:9999/pacgate'
       Want = 'the main stack publishes host port 9999, which qm reaches via host.docker.internal' }

    @{ N = 'a qm host-port coupling is removed by retyping the URL'
       File = $qmCompose
       From = 'http://host.docker.internal:1933'
       To   = 'http://host.docker.internal:11434/api'
       Want = 'qm still reaches every documented host port' }

    @{ N = 'qm ports collide with a published main-stack port'
       File = $qmCfg
       From = '"basePort": 8180,'
       To   = '"basePort": 8089,'
       Want = 'qm ports do not collide with main-stack published ports' }

    @{ N = 'the basePort declaration is removed'
       File = $qmCfg
       Rx   = '"basePort"\s*:\s*\d+,?\r?\n'
       To   = ''
       Want = 'qm basePort parsed from qm.config.jsonc' }

    # --- bootstrap completeness ---------------------------------------------
    @{ N = 'a required variable is dropped from the generated .env'
       File = $setup
       Rx   = '(?m)^POSTGRES_PASSWORD=[^\r\n]*\r?\n'
       To   = ''
       Want = 'missing required variable: POSTGRES_PASSWORD' }

    # --- staging ------------------------------------------------------------
    @{ N = 'the staging copy is removed'
       File = $setup
       Rx   = 'Copy-Item[^\r\n]*'
       To   = '# removed'
       Want = 'contains a Copy-Item that stages it' }

    @{ N = 'the staging copy starts clobbering .env'
       File = $setup
       Rx   = "exclude\s*=\s*@\(\s*'\.env',\s*"
       To   = 'exclude = @('
       Want = 'excludes .env, so a re-run cannot destroy generated secrets' }

    @{ N = 'the sandbox wrapper pin is hardcoded instead of derived from compose'
       File = $setup
       From = 'Get-QmSandboxImage -ComposePath (Join-Path $QmDir ''compose.qm.yaml'')'
       To   = "'ghcr.io/jzkk720/qm-pacgate-sandbox-local:0.3.4'"
       Want = 'setup-qm.ps1 derives the sandbox wrapper pin from staged compose' }

    @{ N = 'an empty docker CLI bind directory is accepted as installed'
       File = $setup
       From = '(Test-Path -LiteralPath $dockerCliPath -PathType Leaf)'
       To   = '(Test-Path -LiteralPath $dockerCliPath)'
       Want = 'setup-qm.ps1 replaces an empty docker CLI bind directory with the staged binary' }
)

$ok = Invoke-MutationSuite -Mutations $mutations -SuiteScript $test -GuardPaths @($prod, $qmCfg, $setup)

if (-not $ok) { exit 1 }
exit 0

