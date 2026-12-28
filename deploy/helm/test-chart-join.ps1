# Checks the chart's join policy value (who may join, open or invite), the browser sessions
# and the paths of the admin routes on the Ingress.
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

Check 'browser sessions: the default renders nothing' {
    $auth = Doc (helm template push $chart | Out-String) 'Deployment' 'push-auth'
    $auth -and $auth -notmatch 'PUSH_AUTH_BROWSER_SESSION'
}
Check 'browser sessions: enabled renders both times' {
    $rendered = helm template push $chart --set auth.browserSessions.enabled=true | Out-String
    $auth = Doc $rendered 'Deployment' 'push-auth'
    $auth -match '(?s)name: PUSH_AUTH_BROWSER_SESSIONS\s+value: "true"' -and
        $auth -match '(?s)name: PUSH_AUTH_BROWSER_SESSION_IDLE_HOURS\s+value: "720"' -and
        $auth -match '(?s)name: PUSH_AUTH_BROWSER_SESSION_LONGEST_HOURS\s+value: "8760"'
}
Check 'browser sessions: the limits themselves are accepted' {
    $ends = @('idleHours=1,auth.browserSessions.longestHours=1', 'idleHours=2160,auth.browserSessions.longestHours=2160')
    $refused = @($ends | Where-Object {
        helm template push $chart --set auth.browserSessions.enabled=true --set "auth.browserSessions.$_" 2>&1 | Out-Null
        $LASTEXITCODE -ne 0
    })
    $refused.Count -eq 0
}
foreach ($bad in @(
        @('enabled=sometimes', 'enabled must be a boolean'),
        @('idleHours=0', 'idleHours must be from 1 to 2160'),
        @('idleHours=2161', 'idleHours must be from 1 to 2160'),
        @('idleHours=1.5', 'idleHours must be a whole number'),
        @('longestHours=719', 'longestHours must be from idleHours to 8760'),
        @('longestHours=8761', 'longestHours must be from idleHours to 8760'))) {
    Check "browser sessions: $($bad[0]) fails with the message" {
        $output = helm template push $chart --set "auth.browserSessions.$($bad[0])" 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and ($output -replace '\s+', ' ') -match "auth.browserSessions.$($bad[1])"
    }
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
Write-Output 'all join policy and browser session checks passed'
