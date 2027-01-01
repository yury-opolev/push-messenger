# Checks the chart's limits of the gateway (gateway.limits) and the least speed of an upload that
# both services get: the variables and what is refused at render time. Requires Helm.
#
#   pwsh deploy/helm/test-chart-gateway-limits.ps1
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
function Settings([string] $variable, [string[]] $set) {
    $arguments = @($set | ForEach-Object { '--set'; $_ })
    $rendered = helm template push $chart @arguments | Out-String
    $found = [regex]::Matches($rendered, "name: PUSH_$variable(\w*)\s+value: `"(\d+)`"")
    ($found | ForEach-Object { "$($_.Groups[1].Value)=$($_.Groups[2].Value)" }) -join ' '
}

Check 'the defaults render' {
    (Settings 'LIMIT_' @()) -eq
        'READS_PER_MINUTE=3000 CHANGES_PER_MINUTE=300 UNIDENTIFIED=1000 UNIDENTIFIED_PER_ADDRESS=200'
}
Check 'the limits render as set' {
    (Settings 'LIMIT_' @('gateway.limits.readsPerMinute=100000', 'gateway.limits.changesPerMinute=10',
        'gateway.limits.unidentifiedConnections=10', 'gateway.limits.unidentifiedConnectionsPerAddress=9')) -eq
        'READS_PER_MINUTE=100000 CHANGES_PER_MINUTE=10 UNIDENTIFIED=10 UNIDENTIFIED_PER_ADDRESS=9'
}
Check 'the gateway and message-svc get the same least speed of an upload' {
    (Settings 'ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND' @('attachments.uploadMinBytesPerSecond=4096')) -eq
        '=4096 =4096'
}
foreach ($case in @(
    @('readsPerMinute', '59', '60 to 100000'), @('readsPerMinute', '1.5', '60 to 100000'),
    @('changesPerMinute', '9', '10 to 10000'), @('changesPerMinute', 'many', '10 to 10000'),
    @('unidentifiedConnections', '9', '10 to 100000'),
    @('unidentifiedConnectionsPerAddress', '0', '1 to 99999')
)) {
    $setting, $value, $range = $case
    Check "gateway.limits.$setting=$value is refused" {
        $errorText = helm template push $chart --set "gateway.limits.$setting=$value" 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and
            $errorText.Contains("gateway.limits.$setting must be an integer from $range")
    }
}
Check 'one address never takes every place' {
    $errorText = helm template push $chart --set 'gateway.limits.unidentifiedConnections=200' 2>&1 | Out-String
    $LASTEXITCODE -ne 0 -and $errorText.Contains('unidentifiedConnectionsPerAddress must be below')
}

if ($failures -gt 0) {
    Write-Output "$failures checks failed"
    exit 1
}
Write-Output 'all checks of the limits of the gateway passed'
