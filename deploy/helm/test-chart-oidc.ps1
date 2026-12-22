# Checks the chart's further OpenID sign-in providers (auth.signIn.oidc.providers): the
# variable of auth-svc, its egress rules and what is refused at render time.
# Requires Helm.
#
#   pwsh deploy/helm/test-chart-oidc.ps1
$ErrorActionPreference = 'Stop'
$chart = Join-Path $PSScriptRoot 'push-messenger'
$values = Join-Path ([IO.Path]::GetTempPath()) "push-chart-oidc-$PID.json"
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

# A provider as the values write it; `change` sets or adds fields.
function Provider([hashtable] $change = @{}) {
    $provider = [ordered]@{
        id              = 'google'
        issuer          = 'https://accounts.example.com'
        jwksUrl         = 'https://keys.example.com/certs?v=3'
        clientIds       = @('web-app.example.com')
        maxSessionHours = 720
    }
    foreach ($name in $change.Keys) { $provider[$name] = $change[$name] }
    $provider
}

# `helm template` with these providers in a values file, then `more` arguments.
function Render($providers, [string[]] $more = @()) {
    @{ auth = @{ signIn = @{ oidc = @{ providers = $providers } } } } |
        ConvertTo-Json -Depth 10 | Set-Content -Path $values
    helm template push $chart -f $values @more 2>&1 | Out-String
}

# Whether the rendering fails and says `message`.
function Refused($providers, [string] $message, [string[]] $more = @()) {
    $output = Render $providers $more
    $LASTEXITCODE -ne 0 -and $output.Contains($message)
}

function Accepted($providers, [string[]] $more = @()) {
    $null = Render $providers $more
    $LASTEXITCODE -eq 0
}

# The rendered document of this kind and name.
function Doc([string] $rendered, [string] $kind, [string] $name) {
    $rendered -split "(?m)^---\s*$" | Where-Object {
        $_ -match "(?m)^kind: $kind\s*$" -and $_ -match "(?m)^  name: $name\s*$"
    } | Select-Object -First 1
}

# The providers auth-svc is given, read back from PUSH_OIDC_PROVIDERS.
function Setting([string] $rendered) {
    $auth = Doc $rendered 'Deployment' 'push-auth'
    if ($auth -match '(?m)name: PUSH_OIDC_PROVIDERS\s*\r?\n\s+value: (".*")\s*$') {
        $Matches[1] | ConvertFrom-Json | ConvertFrom-Json -NoEnumerate
    }
}

# The NetworkPolicies that hold this CIDR, by name.
function PoliciesWith([string] $rendered, [string] $cidr) {
    @($rendered -split "(?m)^---\s*$" | Where-Object {
            $_ -match "(?m)^kind: NetworkPolicy\s*$" -and $_.Contains("cidr: $cidr")
        } | ForEach-Object { [regex]::Match($_, '(?m)^  name: (\S+)\s*$').Groups[1].Value })
}

$egress = @('--set', 'networkPolicy.egress.enabled=true')
$range = '203.0.113.0/24'

try {
    Check 'no provider: the default renders no variable' {
        $rendered = helm template push $chart | Out-String
        $LASTEXITCODE -eq 0 -and $rendered -notmatch 'PUSH_OIDC_PROVIDERS'
    }
    Check 'no provider: an empty list and no oidc at all render no variable' {
        $empty = Render @()
        $absent = helm template push $chart --set auth.signIn.oidc=null | Out-String
        $LASTEXITCODE -eq 0 -and $empty -notmatch 'PUSH_OIDC' -and $absent -notmatch 'PUSH_OIDC'
    }
    Check 'no provider: oidcCidrs render no rule' {
        $rendered = Render @() ($egress + @('--set', "networkPolicy.egress.oidcCidrs={$range}"))
        $LASTEXITCODE -eq 0 -and @(PoliciesWith $rendered $range).Count -eq 0
    }
    Check 'one provider: the variable holds the names of the server' {
        $list = Setting (Render @((Provider)))
        $one = $list[0]
        $names = ($one.PSObject.Properties.Name | Sort-Object) -join ','
        $list.Count -eq 1 -and
            $names -ceq 'client_ids,id,issuer,jwks_url,max_session_hours' -and
            $one.id -ceq 'google' -and
            $one.issuer -ceq 'https://accounts.example.com' -and
            $one.jwks_url -ceq 'https://keys.example.com/certs?v=3' -and
            $one.client_ids.Count -eq 1 -and $one.client_ids[0] -ceq 'web-app.example.com' -and
            $one.max_session_hours -is [long] -and $one.max_session_hours -eq 720
    }
    # In a variable's value Kubernetes replaces $(NAME) by an earlier variable, and $$ by $.
    Check 'a dollar sign reaches auth-svc as written: Kubernetes expands nothing' {
        $clientId = '$(PUSH_AUTH_SIGNING_KEY)'
        $keys = 'https://keys.example.com/certs?a=$(PUSH_REDIS_URL)&b=$$&c=$'
        $one = (Setting (Render @((Provider @{ clientIds = @($clientId); jwksUrl = $keys }))))[0]
        $one.client_ids[0] -ceq $clientId.Replace('$', '$$') -and
            $one.jwks_url -ceq $keys.Replace('$', '$$')
    }
    Check 'five providers keep their order' {
        $ids = @('one', 'two', 'three', 'four', 'five')
        $list = Setting (Render @($ids | ForEach-Object { Provider @{ id = $_ } }))
        ($list.id -join ',') -ceq ($ids -join ',')
    }
    Check 'egress: one rule, on port 443, for auth alone' {
        $rendered = Render @((Provider)) ($egress + @('--set', "networkPolicy.egress.oidcCidrs={$range}"))
        $auth = Doc $rendered 'NetworkPolicy' 'push-auth'
        $policies = @(PoliciesWith $rendered $range)
        $policies.Count -eq 1 -and $policies[0] -ceq 'push-auth' -and
            [regex]::Matches($auth, "cidr: $([regex]::Escape($range))").Count -eq 1 -and
            $auth -match "port: 443\s+to:\s+- ipBlock:\s+cidr: $([regex]::Escape($range))"
    }
    Check 'egress: a provider without a way out is refused' {
        Refused @((Provider)) 'networkPolicy.egress.oidcCidrs' $egress
    }
    Check 'egress: the ranges of Entra ID are no way out to a provider' {
        $entra = @('--set', 'auth.signIn.providers=entra',
            '--set', 'auth.signIn.entra.clientIds={11111111-1111-1111-1111-111111111111}',
            '--set', 'auth.signIn.entra.tenants={22222222-2222-2222-2222-222222222222}',
            '--set', 'networkPolicy.egress.entraSignInCidrs={198.51.100.0/24}')
        Refused @((Provider)) 'networkPolicy.egress.oidcCidrs' ($egress + $entra)
    }
    Check 'egress: httpsCidrs or extra rules are enough' {
        (Accepted @((Provider)) ($egress + @('--set', "networkPolicy.egress.httpsCidrs={$range}"))) -and
            (Accepted @((Provider)) ($egress + @('--set', 'networkPolicy.egress.extra[0].ports[0].port=443')))
    }
    Check 'egress: a CIDR that is none is refused' {
        Refused @((Provider)) 'networkPolicy.egress.oidcCidrs must hold CIDRs' ($egress + @('--set', 'networkPolicy.egress.oidcCidrs={keys.example.com}'))
    }
    Check 'egress: oidcCidrs that are no list are refused' {
        Refused @((Provider)) 'networkPolicy.egress.oidcCidrs must be a list' ($egress + @('--set', "networkPolicy.egress.oidcCidrs=$range"))
    }

    Check 'ids: the ids of the service are refused' {
        $taken = @('entra', 'entra-app', 'agent-key', 'signup', 'verify', 'login', 'password', 'refresh', 'jwks')
        @($taken | Where-Object { -not (Refused @((Provider @{ id = $_ })) 'provider 1: id is taken') }).Count -eq 0
    }
    Check 'ids: any other form is refused' {
        $bad = @('Google', '1google', 'goo_gle', '', ('a' * 33), 7)
        @($bad | Where-Object { -not (Refused @((Provider @{ id = $_ })) 'provider 1: id must be') }).Count -eq 0
    }
    Check 'ids: 32 characters are the most' {
        Accepted @((Provider @{ id = 'a' * 32 }))
    }
    Check 'ids: an id is used once' {
        Refused @((Provider), (Provider)) 'provider 2: id is used twice'
    }
    Check 'issuer: only a clean https address' {
        $bad = @('http://accounts.example.com', 'https://accounts.example.com/?a=1',
            'https://accounts.example.com/#a', 'https://user@accounts.example.com',
            'https://accounts.example.com/ ', 'https:///accounts.example.com', 'https://',
            "https://accounts.example.com/$('a' * 228)")
        @($bad | Where-Object { -not (Refused @((Provider @{ issuer = $_ })) 'provider 1: issuer must be') }).Count -eq 0
    }
    Check 'issuer: 256 characters and a path are fine' {
        (Accepted @((Provider @{ issuer = "https://accounts.example.com/$('a' * 227)" }))) -and
            (Accepted @((Provider @{ issuer = 'https://id.example.com:8443/tenant/v2.0' })))
    }
    Check 'jwksUrl: only a clean https address' {
        $bad = @('http://keys.example.com/certs', 'https://keys.example.com/certs#a',
            'https://user:secret@keys.example.com/certs', 'https://keys.example.com/a b', 7)
        @($bad | Where-Object { -not (Refused @((Provider @{ jwksUrl = $_ })) 'provider 1: jwksUrl must be') }).Count -eq 0
    }
    Check 'clientIds: at least one, each a text without spaces' {
        $bad = @(@(), @(''), @('web app'), @(7), 'web-app')
        @($bad | Where-Object { -not (Refused @((Provider @{ clientIds = $_ })) 'provider 1: clientIds must be') }).Count -eq 0
    }
    Check 'maxSessionHours: a whole number from 1 to 720' {
        $bad = @(0, 721, -1, 1.5, '24')
        @($bad | Where-Object { -not (Refused @((Provider @{ maxSessionHours = $_ })) 'provider 1: maxSessionHours must be') }).Count -eq 0 -and
            (Accepted @((Provider @{ maxSessionHours = 1 })))
    }
    Check 'fields: an unknown field is refused by its name' {
        Refused @((Provider), (Provider @{ id = 'other'; jwks_url = 'https://keys.example.com' })) 'provider 2: unknown field "jwks_url"'
    }
    Check 'fields: a missing field is refused by its name' {
        $names = @('id', 'issuer', 'jwksUrl', 'clientIds', 'maxSessionHours')
        @($names | Where-Object {
                $provider = Provider
                $provider.Remove($_)
                -not (Refused @($provider) "provider 1: $_ is missing")
            }).Count -eq 0
    }
    Check 'list: five providers are the most' {
        $six = 1..6 | ForEach-Object { Provider @{ id = "p$_" } }
        Refused @($six) 'auth.signIn.oidc.providers must hold at most 5 providers'
    }
    Check 'list: anything but a list of maps is refused' {
        (Refused 'google' 'auth.signIn.oidc.providers must be a list') -and
            (Refused (Provider) 'auth.signIn.oidc.providers must be a list') -and
            (Refused @('google') 'provider 1 must be a map')
    }
    Check 'list: an unknown key beside it is refused by its name' {
        Refused @() 'auth.signIn.oidc: unknown field "provider"' @('--set', 'auth.signIn.oidc.provider=x')
    }

    Check 'invite: refused with the password provider beside providers' {
        Refused @((Provider)) 'auth.joinPolicy invite' @('--set', 'auth.joinPolicy=invite')
    }
    Check 'invite: fine with another way to sign in that is not password' {
        Accepted @((Provider)) @('--set', 'auth.joinPolicy=invite', '--set', 'auth.signIn.providers=agent-key')
    }
} finally {
    Remove-Item $values -ErrorAction SilentlyContinue
}

if ($failures -gt 0) {
    Write-Output "$failures check(s) failed"
    exit 1
}
Write-Output 'all OpenID provider checks passed'
