# Checks the chart's join policy value (who may join, open or invite) and the paths of the
# admin routes on the Ingress.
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

# Every path an Ingress of this rendering names, as "pathType path".
function IngressPaths([string] $rendered) {
    $rendered -split "(?m)^---\s*$" | Where-Object { $_ -match "(?m)^kind: Ingress\s*$" } | ForEach-Object {
        [regex]::Matches($_, '(?m)^\s+- path: (\S+)\s+pathType: (\S+)') | ForEach-Object {
            "$($_.Groups[2].Value) $($_.Groups[1].Value)"
        }
    }
}

Check 'admin routes: the auth Ingress routes invitations and agents as Prefix' {
    $auth = Doc (helm template push $chart | Out-String) 'Ingress' 'push-auth'
    $auth -match 'path: /v1/admin/invitations\s+pathType: Prefix' -and
        $auth -match 'path: /v1/admin/agents\s+pathType: Prefix'
}
Check 'admin routes: no Ingress names /v1/admin alone or an operator path' {
    $rendered = helm template push $chart --set worker.email.webhookSecret=whsec_test --set worker.email.webhook.enabled=true | Out-String
    $paths = @(IngressPaths $rendered)
    $operator = @('/v1/admin', '/v1/admin/', '/v1/admin/users', '/v1/admin/templates', '/v1/admin/operator-invitations')
    $named = @($paths | Where-Object {
        $path = ($_ -split ' ', 2)[1]
        ($operator -contains $path) -or $path -like '/v1/admin/users/*' -or $path -like '/v1/admin/templates/*' -or
            $path -like '/v1/admin/operator-invitations/*'
    })
    $paths.Count -gt 0 -and $named.Count -eq 0
}

if ($failures -gt 0) {
    Write-Output "$failures check(s) failed"
    exit 1
}
Write-Output 'all join policy checks passed'
