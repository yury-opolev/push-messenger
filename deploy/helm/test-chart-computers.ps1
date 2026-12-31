# Checks the chart's values for computers: what they render, their limits and the route on the
# Ingress. Requires Helm.
#
#   pwsh deploy/helm/test-chart-computers.ps1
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

# The auth Deployment with computers on and these further values.
function Auth([string[]] $set) {
    $values = @('auth.computers.enabled=true') + $set | ForEach-Object { '--set'; $_ }
    Doc (helm template push $chart @values | Out-String) 'Deployment' 'push-auth'
}

function Has([string] $document, [string] $name, [string] $value) {
    $document -match "(?s)name: $name\s+value: `"$([regex]::Escape($value))`""
}

Check 'the default renders nothing' {
    $auth = Doc (helm template push $chart | Out-String) 'Deployment' 'push-auth'
    $auth -and $auth -notmatch 'PUSH_COMPUTER'
}
Check 'enabled renders the switch and every number' {
    $auth = Auth @()
    (Has $auth 'PUSH_COMPUTERS' '1') -and (Has $auth 'PUSH_COMPUTERS_PER_USER' '10') -and
        (Has $auth 'PUSH_COMPUTER_UNUSED_DAYS' '90') -and
        (Has $auth 'PUSH_COMPUTER_OPEN_SESSIONS' '50') -and
        (Has $auth 'PUSH_COMPUTER_NEW_SESSIONS_PER_HOUR' '30') -and
        (Has $auth 'PUSH_COMPUTER_SESSION_ARCHIVE_DAYS' '7') -and
        (Has $auth 'PUSH_COMPUTER_TYPED_CODES' '1') -and
        (Has $auth 'PUSH_COMPUTER_OWNER_SIGN_IN_DAYS' '30') -and $auth -notmatch 'PUSH_COMPUTER_WEB_URL'
}
Check 'the web app and the audience are rendered when they are set' {
    $auth = Auth @('auth.computers.webUrl=https://chat.example.com', 'auth.signIn.agentKey.audience=push')
    (Has $auth 'PUSH_COMPUTER_WEB_URL' 'https://chat.example.com') -and
        (Has $auth 'PUSH_AUTH_AGENT_KEY_AUDIENCE' 'push')
}
Check 'typed codes can be off with a web app' {
    $auth = Auth @('auth.computers.webUrl=https://chat.example.com', 'auth.computers.typedCodes=false')
    Has $auth 'PUSH_COMPUTER_TYPED_CODES' '0'
}
Check 'the limits themselves are accepted' {
    $low = Auth @('auth.computers.perPerson=1', 'auth.computers.unusedDays=1', 'auth.computers.ownerSignInDays=0')
    $high = Auth @('auth.computers.perPerson=100', 'auth.computers.unusedDays=3650', 'auth.computers.ownerSignInDays=3650')
    (Has $low 'PUSH_COMPUTER_OWNER_SIGN_IN_DAYS' '0') -and (Has $high 'PUSH_COMPUTER_UNUSED_DAYS' '3650')
}
Check 'the auth Ingress routes computers as Prefix' {
    $ingress = Doc (helm template push $chart | Out-String) 'Ingress' 'push-auth'
    $ingress -match 'path: /v1/computers\s+pathType: Prefix'
}
foreach ($bad in @(
        @('enabled=sometimes', 'enabled must be a boolean'),
        @('perPerson=0', 'perPerson must be from 1 to 100'),
        @('perPerson=101', 'perPerson must be from 1 to 100'),
        @('unusedDays=0', 'unusedDays must be from 1 to 3650'),
        @('unusedDays=3651', 'unusedDays must be from 1 to 3650'),
        @('unusedDays=1.5', 'unusedDays must be a whole number'),
        @('ownerSignInDays=-1', 'ownerSignInDays must be from 0 to 3650'),
        @('ownerSignInDays=3651', 'ownerSignInDays must be from 0 to 3650'),
        @('openSessions=0', 'openSessions must be from 1 to 1000'),
        @('newSessionsPerHour=1001', 'newSessionsPerHour must be from 1 to 1000'),
        @('sessionArchiveDays=0', 'sessionArchiveDays must be from 1 to 3650'),
        @('typedCodes=sometimes', 'typedCodes must be a boolean'),
        @('typedCodes=false', 'typedCodes=false needs auth.computers.webUrl'),
        @('webUrl=http://chat.example.com', 'webUrl must be empty or an https:// address'),
        @('webUrl=https://chat.example.com/?a', 'webUrl must be empty or an https:// address'))) {
    Check "$($bad[0]) fails with the message" {
        $output = helm template push $chart --set "auth.computers.$($bad[0])" 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and ($output -replace '\s+', ' ') -match "auth.computers.$($bad[1])"
    }
}
Check 'an audience that auth-svc would refuse fails without agent-key too' {
    $output = helm template push $chart --set auth.computers.enabled=true --set 'auth.signIn.agentKey.audience=push api' 2>&1 | Out-String
    $LASTEXITCODE -ne 0 -and ($output -replace '\s+', ' ') -match 'auth.signIn.agentKey.audience must be 1 to 256 visible ASCII'
}

if ($failures -gt 0) {
    Write-Output "$failures check(s) failed"
    exit 1
}
Write-Output 'all computer checks passed'
