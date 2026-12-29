# Checks the chart's settings of refused contact requests (contacts.refusedMax,
# contacts.refusedPeriodHours and contacts.pauseHours): the variables of message-svc and what is
# refused at render time. Requires Helm.
#
#   pwsh deploy/helm/test-chart-contacts.ps1
$ErrorActionPreference = 'Stop'
$chart = Join-Path $PSScriptRoot 'push-messenger'
$failures = 0

function Check([string] $name, [scriptblock] $test) {
    # A check that cannot even read the rendering has failed too.
    $passed = try { & $test } catch { $false }
    if ($passed) {
        Write-Output "ok   $name"
    } else {
        Write-Output "FAIL $name"
        $script:failures++
    }
}

# The variables with their values, in the order of the rendering.
function Settings([string[]] $arguments) {
    $rendered = helm template push $chart @arguments | Out-String
    $found = [regex]::Matches($rendered, 'name: PUSH_CONTACT_(\w+)\s+value: "(\d+)"')
    ($found | ForEach-Object { "$($_.Groups[1].Value)=$($_.Groups[2].Value)" }) -join ' '
}

Check 'five refusals in a day pause for two days unless set' {
    (Settings @()) -eq 'REFUSED_MAX=5 REFUSED_PERIOD_HOURS=24 PAUSE_HOURS=48'
}
Check 'the settings render as set, 0 (off) included' {
    (Settings @('--set', 'contacts.refusedMax=0', '--set', 'contacts.refusedPeriodHours=1',
        '--set', 'contacts.pauseHours=8760')) -eq
        'REFUSED_MAX=0 REFUSED_PERIOD_HOURS=1 PAUSE_HOURS=8760'
}
foreach ($case in @(
    @('refusedMax', '-1', '0 to 1000'), @('refusedMax', '1001', '0 to 1000'),
    @('refusedMax', 'many', '0 to 1000'), @('refusedPeriodHours', '0', '1 to 720'),
    @('refusedPeriodHours', '1.5', '1 to 720'), @('pauseHours', '0', '1 to 8760'),
    @('pauseHours', '8761', '1 to 8760'), @('pauseHours', 'null', '1 to 8760')
)) {
    $setting, $value, $range = $case
    Check "contacts.$setting=$value is refused" {
        $errorText = helm template push $chart --set "contacts.$setting=$value" 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and
            $errorText.Contains("contacts.$setting must be an integer from $range")
    }
}

if ($failures -gt 0) {
    Write-Output "$failures checks failed"
    exit 1
}
Write-Output 'all checks of refused contact requests passed'
