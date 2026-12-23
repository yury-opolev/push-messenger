# The web push key in the chart's own Secret, which `helm template` (test-web-push.py) cannot
# look up: the operator adds it by hand, helm refuses web push before that, and neither an
# upgrade nor a rollback takes it away. CI runs it on kind beside test-chart-cluster.ps1.
# Requires Helm and kubectl; use a disposable cluster, such as kind. No pod has to start.
#
#   kind create cluster --name push-chart
#   pwsh deploy/helm/test-web-push-cluster.ps1 -Context kind-push-chart
param(
    [Parameter(Mandatory)] [string] $Context,
    [string] $Namespace = 'push-web-push-test'
)
$ErrorActionPreference = 'Stop'
$chart = Join-Path $PSScriptRoot 'push-messenger'
$at = @('--namespace', $Namespace)
$directory = Join-Path ([IO.Path]::GetTempPath()) "push-web-push-$PID"
$failures = 0

function Check([string] $name, [scriptblock] $test) {
    if (& $test) {
        Write-Output "ok   $name"
    } else {
        Write-Output "FAIL $name"
        $script:failures++
    }
}

function Kube { kubectl --context $Context @at @args }

# `helm` with these arguments; whether it worked. Its output stays in $script:said.
function InvokeHelm([string[]] $arguments) {
    $script:said = helm --kube-context $Context @at @arguments 2>&1 | Out-String
    $LASTEXITCODE -eq 0
}

$calls = @('--set', 'calls.enabled=true', '--set', 'calls.turn.mode=stun-only',
    '--set', 'calls.turn.stunUrls={stun:stun.example.com}')
$on = $calls + @('--set', 'webPush.enabled=true', '--set', 'webPush.subject=https://push.example.com')

# The migration Job is a hook and needs the images, so hooks are left out.
function Upgrade([string[]] $values) { InvokeHelm (@('upgrade', '--install', 'push', $chart, '--no-hooks') + $values) }

# Refused, with a text that names the key, its Secret and the way to make it.
function RefusedWithoutKey([string[]] $values) {
    $refused = -not (Upgrade $values)
    $refused -and $said.Contains('the Secret push-secrets has no web-push-private-key') -and
        $said.Contains('openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256')
}

# What the Secret holds under $key, still in base64.
function Kept([string] $key) { Kube get secret push-secrets -o "jsonpath={.data['$key']}" }

# The key and a password that the chart made are as they were.
function BothAreKept {
    $same = (Kept 'web-push-private-key') -ceq $script:key -and (Kept 'redis-password') -ceq $script:password
    if (-not $same) { Write-Host 'the Secret changed' }
    $same
}

# Makes a key and puts it in the Secret by the command of docs/web-push.md. Answers it in base64.
function AddNewKey {
    $file = Join-Path $directory 'web-push-private-key'
    $pair = [Security.Cryptography.ECDsa]::Create([Security.Cryptography.ECCurve+NamedCurves]::nistP256)
    [IO.File]::WriteAllText($file, $pair.ExportPkcs8PrivateKeyPem() + "`n")
    Kube create secret generic push-secrets "--from-file=web-push-private-key=$file" --dry-run=client -o yaml |
        kubectl --context $Context @at apply --server-side -f - | Out-Null
    [Convert]::ToBase64String([IO.File]::ReadAllBytes($file))
}

Kube create namespace $Namespace | Out-Null
New-Item -ItemType Directory $directory | Out-Null
try {
    # The namespace has this account from its controller a moment after it is made.
    $deadline = (Get-Date).AddSeconds(60)
    while (-not (Kube get serviceaccount default --ignore-not-found -o name) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Seconds 1
    }

    Check 'a first install with web push is refused: there is no Secret yet' { RefusedWithoutKey $on }
    Check 'the release installs with web push off' { Upgrade $calls }
    Check 'web push is refused while the key is missing' { RefusedWithoutKey $on }

    # As docs/web-push.md says it.
    $key = AddNewKey
    $password = Kept 'redis-password'
    Check 'the command of the guide adds the key and leaves the other values' { $password -and (BothAreKept) }

    Check 'an upgrade with web push off keeps the key' { (Upgrade $calls) -and (BothAreKept) }
    Check 'web push turns on, and message-svc reads the key from this Secret' {
        $path = '{.spec.template.spec.containers[0].env[?(@.name=="PUSH_WEB_PUSH_PRIVATE_KEY")].valueFrom.secretKeyRef.name}'
        (Upgrade $on) -and (BothAreKept) -and
            (Kube get deployment push-message-svc -o "jsonpath=$path") -eq 'push-secrets'
    }
    Check 'the key is not in the manifest that helm stores' {
        (InvokeHelm @('get', 'manifest', 'push')) -and -not $said.Contains($key) -and
            $said.Contains('redis-password') -and -not $said.Contains('web-push-private-key:')
    }
    Check 'the next upgrade keeps the key' { (Upgrade $on) -and (BothAreKept) }
    Check 'a rollback to before the key keeps it' { (InvokeHelm @('rollback', 'push', '1', '--no-hooks')) -and (BothAreKept) }
    Check 'turning web push on again works' { (Upgrade $on) -and (BothAreKept) }
    $key = AddNewKey
    Check 'a rollback does not bring a replaced key back' {
        (InvokeHelm @('rollback', 'push', '--no-hooks')) -and (BothAreKept)
    }
    Check 'an uninstall and a new install keep the key' {
        (InvokeHelm @('uninstall', 'push', '--no-hooks')) -and (Upgrade $on) -and (BothAreKept)
    }
} finally {
    Remove-Item -Recurse -Force $directory
    $null = InvokeHelm @('uninstall', 'push', '--no-hooks')
    Kube delete namespace $Namespace --wait=false | Out-Null
}

if ($failures -gt 0) {
    Write-Output "$failures check(s) failed"
    exit 1
}
Write-Output 'all web push key checks passed'
