# Checks the chart's join policy value: who may join, open or invite.
# Requires Helm.
#
#   pwsh deploy/helm/test-chart-join.ps1
$ErrorActionPreference = 'Stop'
$chart = Join-Path $PSScriptRoot 'push-messenger'
$failures = 0

function Check([string] $name, [scriptblock] $test) {
    if (& $test) {
        Write-Output "ok   $name"
    } else {
        Write-Output "FAIL $name"
        $script:failures++
    }
}

# The rendered document of this kind and name.
function Doc([string] $rendered, [string] $kind, [string] $name) {
    $rendered -split "(?m)^---\s*$" | Where-Object {
        $_ -match "(?m)^kind: $kind\s*$" -and $_ -match "(?m)^  name: $name\s*$"
    } | Select-Object -First 1
}

Check 'join policy: the default renders open' {
    $auth = Doc (helm template push $chart | Out-String) 'Deployment' 'push-auth'
    $auth -match '(?s)name: PUSH_AUTH_JOIN_POLICY\s+value: "open"'
}
Check 'join policy: invite renders invite' {
    $rendered = helm template push $chart --set auth.joinPolicy=invite | Out-String
    $auth = Doc $rendered 'Deployment' 'push-auth'
    $auth -match '(?s)name: PUSH_AUTH_JOIN_POLICY\s+value: "invite"'
}
Check 'join policy: any other value fails with the message' {
    $output = helm template push $chart --set auth.joinPolicy=sometimes 2>&1 | Out-String
    $LASTEXITCODE -ne 0 -and $output -match 'auth.joinPolicy must be open or invite'
}

if ($failures -gt 0) {
    Write-Output "$failures check(s) failed"
    exit 1
}
Write-Output 'all join policy checks passed'
