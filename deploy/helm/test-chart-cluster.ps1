# Runs the chart's manifests through a real API server's validation, which helm template
# (test-chart.ps1) never reaches: kubectl apply --dry-run=server of every scenario below,
# then a real helm upgrade --install (twice: install, upgrade) of internal TURN in a namespace
# enforcing the restricted Pod Security Standard, waiting for coturn to be Ready and running
# one TURN allocation against it. A second install runs secrets.overlap: coturn must then
# authenticate allocations made with either of its two shared secrets, and no other. A third
# runs calls.turn.internal.secretSource database: an allocation held over TCP (through
# kubectl port-forward, deploy/helm/turn-tcp.ps1) survives a full rotation of the consumer's
# Secret while coturn keeps its pod and never restarts. CI runs
# it on kind for each Kubernetes version AKS supports (.github/workflows/ci.yml, chart-cluster).
# Requires Helm and kubectl; use a disposable cluster, such as kind:
#
#   kind create cluster --name push-chart
#   pwsh deploy/helm/test-chart-cluster.ps1 -Context kind-push-chart
#
# -CoturnImage runs another coturn image (<repository>:<tag>@sha256:<digest>, pullable by the
# cluster), e.g. one built from deploy/docker/coturn.Dockerfile and pushed to a local
# registry, as CI does. -CopyBinary $false installs it without the copy init container
# (calls.turn.internal.copyBinary false: the image's own /opt/coturn/bin/turnserver); the
# upgrade then switches to the init container path, so both run.
param(
    [Parameter(Mandatory)] [string] $Context,
    [string] $Namespace = 'push-chart-test',
    [string] $CoturnImage = 'ghcr.io/yury-opolev/push-coturn:4.19.2-alpine-20261222-59ff5c1@sha256:d78a6e8f43c4d993d734689fb1d882bfbec899c387e2bce0ae2c6e1a47ee89ac',
    [bool] $CopyBinary = $true
)
$ErrorActionPreference = 'Stop'
$chart = Join-Path $PSScriptRoot 'push-messenger'
. (Join-Path $PSScriptRoot 'turn-tcp.ps1')
$failures = 0

function Check([string] $name, [scriptblock] $test) {
    if (& $test) {
        Write-Output "ok   $name"
    } else {
        Write-Output "FAIL $name"
        $script:failures++
    }
}

# kubectl apply --dry-run=server of $manifest: the API server validates every object
# (schemas and field rules) without creating it. Returns the output; sets $LASTEXITCODE.
function ServerDryRun([string] $manifest) {
    $manifest | kubectl --context $Context --namespace $Namespace apply --dry-run=server -f - 2>&1 | Out-String
}

$version = kubectl --context $Context version -o json | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw "kubectl cannot reach context $Context" }
Write-Output "API server $($version.serverVersion.gitVersion)"
# Enforces the restricted Pod Security Standard: coturn's pod is refused unless it complies.
kubectl --context $Context create namespace $Namespace --dry-run=client -o yaml |
    kubectl --context $Context apply -f - | Out-Null
kubectl --context $Context label namespace $Namespace --overwrite `
    pod-security.kubernetes.io/enforce=restricted pod-security.kubernetes.io/enforce-version=latest | Out-Null
$coturnImage = $CoturnImage
Write-Output "coturn image $coturnImage, copyBinary $($CopyBinary.ToString().ToLower())"

# coturn's Deployment is rolled out and Ready (helm --wait would also wait for the
# application images, which CI does not build here).
function CoturnReady {
    $result = kubectl --context $Context --namespace $Namespace rollout status deploy/push-coturn --timeout=180s 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Host $result
        kubectl --context $Context --namespace $Namespace describe pods -l app.kubernetes.io/name=coturn 2>&1 | Write-Host
        kubectl --context $Context --namespace $Namespace logs deploy/push-coturn -c coturn --tail 20 2>&1 | Write-Host
        return $false
    }
    $true
}

# One TURN allocation (and refresh) against the coturn Service with TURN REST credentials
# minted from the chart's shared secret: username "<expiry>:<user>", password
# base64(HMAC-SHA1(secret, username)). turnutils_uclient runs from coturn's own image in a
# restricted pod; -n 0 sends no data, so the peer is never contacted. Returns the exit code
# and the log. $secret defaults to the chart's generated one.
function TurnAllocation([string] $password, [string] $secret) {
    if (-not $secret) {
        $encoded = kubectl --context $Context --namespace $Namespace get secret push-secrets -o jsonpath='{.data.turn-shared-secret}'
        $secret = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($encoded))
    }
    # A user of its own per allocation: coturn's user-quota (calls.turn.internal.quotas.user)
    # counts the allocations still alive, and a UDP allocation lives until its lifetime ends.
    $username = "$([DateTimeOffset]::UtcNow.AddMinutes(10).ToUnixTimeSeconds()):chart-cluster-$(Get-Random)"
    if (-not $password) {
        $hmac = [Security.Cryptography.HMACSHA1]::new([Text.Encoding]::UTF8.GetBytes($secret))
        $password = [Convert]::ToBase64String($hmac.ComputeHash([Text.Encoding]::UTF8.GetBytes($username)))
    }
    $pod = @{
        spec = @{
            securityContext = @{ runAsNonRoot = $true; runAsUser = 65534; runAsGroup = 65534
                seccompProfile = @{ type = 'RuntimeDefault' } }
            containers = @(@{
                name = 'uclient'; image = $coturnImage
                command = @('turnutils_uclient', '-v', '-u', $username, '-w', $password, '-n', '0', '-m', '1',
                    '-e', '1.1.1.1', 'push-coturn')
                securityContext = @{ allowPrivilegeEscalation = $false; readOnlyRootFilesystem = $true
                    capabilities = @{ drop = @('ALL') } }
            })
        }
    } | ConvertTo-Json -Depth 10 -Compress
    kubectl --context $Context --namespace $Namespace delete pod turn-allocation --ignore-not-found --wait | Out-Null
    kubectl --context $Context --namespace $Namespace run turn-allocation --restart=Never `
        --image=$coturnImage --overrides=$pod | Out-Null
    $deadline = (Get-Date).AddSeconds(120)
    do {
        Start-Sleep -Seconds 2
        $phase = kubectl --context $Context --namespace $Namespace get pod turn-allocation -o jsonpath='{.status.phase}'
    } while ($phase -notin 'Succeeded', 'Failed' -and (Get-Date) -lt $deadline)
    $exit = kubectl --context $Context --namespace $Namespace get pod turn-allocation `
        -o jsonpath='{.status.containerStatuses[0].state.terminated.exitCode}'
    $log = kubectl --context $Context --namespace $Namespace logs turn-allocation 2>&1 | Out-String
    kubectl --context $Context --namespace $Namespace delete pod turn-allocation --ignore-not-found --wait=false | Out-Null
    @{ exit = "$exit"; log = $log }
}

# A successful allocation and refresh with credentials minted from $secret (default: the
# chart's). The Service's UDP forwarding can lag the pod's readiness by a few seconds
# ("recv: Connection refused"): a bounded retry.
function TurnAllocationSucceeds([string] $secret) {
    for ($attempt = 1; $attempt -le 10; $attempt++) {
        $allocation = TurnAllocation '' $secret
        $passed = $allocation.exit -eq '0' -and $allocation.log -match 'Received relay addr: 203\.0\.113\.10:' -and
            $allocation.log -match 'refresh response received: \s*\S*\s*INFO success'
        if ($passed) { return $true }
        Write-Host "allocation attempt $attempt failed (exit code $($allocation.exit))"
        Start-Sleep -Seconds 3
    }
    Write-Host $allocation.log
    $false
}

function RandomSecret {
    $bytes = [byte[]]::new(24)
    [Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
    [BitConverter]::ToString($bytes).Replace('-', '').ToLowerInvariant()
}

$coturnPeers = '[{"namespaceSelector":{"kubernetes.io/metadata.name":"monitoring"},"podSelector":{"app":"prometheus"}}]'
$turn = @('--set', "calls.turn.internal.image=$coturnImage",
    '--set', 'calls.enabled=true', '--set', 'calls.turn.internal.publicHost=turn.example.com',
    '--set', 'calls.turn.internal.externalIp=203.0.113.10')
$scenarios = [ordered]@{
    'default values (calls off)' = @()
    'internal TURN, default denied-peers.txt, dual-stack cluster CIDRs' = $turn + @(
        '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/16,10.96.0.0/12,fd00:10:244::/56,fd00:10:96::/112}')
    'internal TURN, IPv4 single-stack cluster CIDRs' = $turn + @(
        '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/16,10.96.0.0/12}')
    'internal TURN, IPv6 single-stack: IPv6 publicHost and cluster CIDRs, ClusterIP' = @(
        '--set', 'calls.enabled=true', '--set', 'calls.turn.internal.publicHost=2001:db8::10',
        '--set', 'calls.turn.internal.service.type=ClusterIP',
        '--set', 'calls.turn.internal.deniedPeerCidrs={fd00:10:244::/56,fd00:10:96::/112}')
    'internal TURN, non-canonical deniedPeerCidrs overrides, TLS, metrics peers' = $turn + @(
        '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/14,FD00:10:244:0:0:0:0:0/56,fd00:0010:0096::/112,2001:db8:0:0:1::/80}',
        '--set', 'calls.turn.internal.tlsSecret=turn-tls', '--set-json', "calls.turn.internal.metricsPeers=$coturnPeers")
    'internal TURN, secrets.overlap with a consumer-managed Secret' = $turn + @(
        '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/16,10.96.0.0/12}',
        '--set', 'secrets.existingSecret=push-overlap-keys', '--set', 'secrets.overlap=true')
    'internal TURN, secretSource database with secrets.overlap' = $turn + @(
        '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/16,10.96.0.0/12}',
        '--set', 'secrets.existingSecret=push-rotation-keys', '--set', 'secrets.overlap=true',
        '--set', 'calls.turn.internal.secretSource=database', '--set', 'secrets.reloadIntervalSeconds=5')
    'internal TURN, secrets.reload and secretSource database with a mounted Secret volume' = $turn + @(
        '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/16,10.96.0.0/12}',
        '--set-json', 'secrets.volume={"secret":{"secretName":"push-rotation-keys"}}',
        '--set', 'secrets.overlap=true', '--set', 'secrets.reload=true',
        '--set', 'calls.turn.internal.secretSource=database')
}

# The control: the API server refuses what the coturn NetworkPolicy held before the fix,
# so a passing dry run means something.
Check 'the API server refuses an IPv4-mapped ipBlock except (control)' {
    $refused = ServerDryRun @'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: ipv4-mapped-control
spec:
  podSelector: {}
  policyTypes: [Egress]
  egress:
    - to:
        - ipBlock:
            cidr: "::/0"
            except: ["::ffff:0:0/96"]
'@
    $passed = $LASTEXITCODE -ne 0 -and $refused -match 'IPv4-mapped'
    if (-not $passed) { Write-Host $refused }
    $passed
}

foreach ($scenario in $scenarios.GetEnumerator()) {
    Check "dry-run=server: $($scenario.Key)" {
        $manifest = helm template push $chart --namespace $Namespace @($scenario.Value) 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) { Write-Host $manifest; return $false }
        $result = ServerDryRun $manifest
        # The API server warns about non-canonical CIDRs ("should be in RFC 5952 canonical format").
        $passed = $LASTEXITCODE -eq 0 -and $result -match 'networkpolicy\.networking\.k8s\.io/push-message-svc' -and
            $result -notmatch '(?i)warning:.*CIDR'
        if ($scenario.Value.Count) {
            $passed = $passed -and $result -match 'networkpolicy\.networking\.k8s\.io/push-coturn created \(server dry run\)'
        }
        if (-not $passed) { Write-Host $result }
        $passed
    }
}

# A real install and upgrade, as the DEV deployment runs it; hooks (the migration Job) and
# the application pods need the application images, so neither runs or is waited for here:
# coturn's own rollout is, and one TURN allocation runs against it.
$release = @('push', $chart, '--kube-context', $Context, '--namespace', $Namespace, '--no-hooks')
$installed = $scenarios['internal TURN, default denied-peers.txt, dual-stack cluster CIDRs'] +
    @('--set', "calls.turn.internal.copyBinary=$($CopyBinary.ToString().ToLower())")
try {
    Check 'coturn passes the restricted Pod Security Standard (server dry run, no PodSecurity warning)' {
        $manifest = helm template push $chart --namespace $Namespace @installed --show-only templates/coturn.yaml 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) { Write-Host $manifest; return $false }
        $result = ServerDryRun $manifest
        $passed = $LASTEXITCODE -eq 0 -and $result -match 'deployment\.apps/push-coturn created \(server dry run\)' -and
            $result -notmatch 'PodSecurity'
        if (-not $passed) { Write-Host $result }
        $passed
    }
    Check 'helm upgrade --install creates the internal TURN release' {
        $result = helm upgrade --install @release @installed 2>&1 | Out-String
        $passed = $LASTEXITCODE -eq 0
        if (-not $passed) { Write-Host $result }
        $passed -and (kubectl --context $Context --namespace $Namespace get networkpolicy push-coturn -o name) -eq
            'networkpolicy.networking.k8s.io/push-coturn'
    }
    Check 'the coturn pod becomes Ready in the restricted namespace' { CoturnReady }
    Check "the coturn pod runs the chosen image with the expected init containers (copyBinary $($CopyBinary.ToString().ToLower()))" {
        $spec = kubectl --context $Context --namespace $Namespace get pods -l app.kubernetes.io/name=coturn `
            -o jsonpath='{.items[0].spec.initContainers[*].name}|{.items[0].spec.containers[0].image}'
        $expected = "$(if ($CopyBinary) { 'config turnserver' } else { 'config' })|$coturnImage"
        if ($spec -ne $expected) { Write-Host "got '$spec', expected '$expected'" }
        $spec -eq $expected
    }
    Check 'a TURN allocation and refresh against the coturn Service succeed with REST credentials' {
        TurnAllocationSucceeds
    }
    Check 'coturn refuses an allocation with a wrong password (control)' {
        $allocation = TurnAllocation 'not-the-hmac'
        $passed = $allocation.exit -ne '0' -and $allocation.log -match 'Cannot complete Allocation'
        if (-not $passed) { Write-Host "exit code $($allocation.exit)"; Write-Host $allocation.log }
        $passed
    }
    Check 'helm upgrade updates it with other deniedPeerCidrs (and the copy init container)' {
        $result = helm upgrade --install @release @turn --set calls.turn.internal.copyBinary=true `
            --set 'calls.turn.internal.deniedPeerCidrs={10.240.0.0/12,fd00:10:240::/48}' 2>&1 | Out-String
        $passed = $LASTEXITCODE -eq 0
        if (-not $passed) { Write-Host $result }
        $except = kubectl --context $Context --namespace $Namespace get networkpolicy push-coturn `
            -o jsonpath='{.spec.egress[0].to[1].ipBlock.except}'
        # No IPv4-mapped entry (::ffff:<IPv4>); the IPv4-translated ::ffff:0:0:0/96 is another range.
        $mapped = '::ffff:([0-9a-f]{1,4}:[0-9a-f]{1,4}|[0-9.]+)/'
        $listed = $except -match 'fd00:10:240::/48' -and $except -match '"::ffff:0:0:0/96"' -and $except -notmatch $mapped
        if (-not $listed) { Write-Host "the policy's IPv6 exceptions: $except" }
        $passed -and $listed
    }
    Check 'the upgraded coturn pod becomes Ready' { CoturnReady }
} finally {
    helm uninstall push --kube-context $Context --namespace $Namespace --wait 2>&1 | Out-Null
}

# Two-slot rotation: the consumer's Secret holds a standby next to each primary, and coturn
# is given both TURN secrets (static-auth-secret twice). Allocations made with either
# credential must be accepted, one made with any other secret refused. The standby is
# removed last: coturn must then not roll out, since the chart never invents one.
$overlapSecret = 'push-overlap-keys'
$primaryTurn = RandomSecret
$secondaryTurn = RandomSecret
$applicationKeys = 'auth-signing-key', 'auth-link-key', 'accounts-token', 'directory-token', 'messaging-token', 'attachment-link-key'
function ApplyOverlapSecret([bool] $withStandby) {
    $arguments = @("--from-literal=turn-shared-secret=$primaryTurn")
    foreach ($key in $applicationKeys) { $arguments += "--from-literal=$key=$(RandomSecret)" }
    if ($withStandby) {
        $arguments += "--from-literal=turn-shared-secret-secondary=$secondaryTurn"
        foreach ($key in $applicationKeys) { $arguments += "--from-literal=$key-secondary=$(RandomSecret)" }
    }
    kubectl --context $Context --namespace $Namespace create secret generic $overlapSecret @arguments `
        --dry-run=client -o yaml | kubectl --context $Context --namespace $Namespace apply -f - | Out-Null
}
$overlapInstalled = $scenarios['internal TURN, secrets.overlap with a consumer-managed Secret'] +
    @('--set', "calls.turn.internal.copyBinary=$($CopyBinary.ToString().ToLower())")
try {
    ApplyOverlapSecret $true
    Check 'helm upgrade --install creates the internal TURN release with secrets.overlap' {
        $result = helm upgrade --install @release @overlapInstalled 2>&1 | Out-String
        $passed = $LASTEXITCODE -eq 0
        if (-not $passed) { Write-Host $result }
        $passed
    }
    Check 'the overlap coturn pod becomes Ready with both secrets configured' { CoturnReady }
    Check 'overlap: an allocation with a credential from the primary TURN secret succeeds' {
        TurnAllocationSucceeds $primaryTurn
    }
    Check 'overlap: an allocation with a credential from the secondary TURN secret succeeds' {
        TurnAllocationSucceeds $secondaryTurn
    }
    Check 'overlap: coturn refuses a credential from a secret it was not given (control)' {
        $allocation = TurnAllocation '' (RandomSecret)
        $passed = $allocation.exit -ne '0' -and $allocation.log -match 'Cannot complete Allocation'
        if (-not $passed) { Write-Host "exit code $($allocation.exit)"; Write-Host $allocation.log }
        $passed
    }
    Check 'overlap: without the secondary key coturn does not roll out' {
        ApplyOverlapSecret $false
        kubectl --context $Context --namespace $Namespace rollout restart deploy/push-coturn | Out-Null
        kubectl --context $Context --namespace $Namespace rollout status deploy/push-coturn --timeout=60s 2>&1 | Out-Null
        $LASTEXITCODE -ne 0
    }
} finally {
    helm uninstall push --kube-context $Context --namespace $Namespace --wait 2>&1 | Out-Null
    kubectl --context $Context --namespace $Namespace delete secret $overlapSecret --ignore-not-found | Out-Null
}

# Seamless rotation (calls.turn.internal.secretSource database): coturn keeps its TURN REST
# secrets in its SQLite userdb, which the turn-secrets-sync sidecar keeps equal to the
# mounted primary and secondary. A full rotation of the consumer's Secret (new secondary
# first, then the flip, then the old secret retired) must neither restart coturn nor end an
# allocation held open over TCP through kubectl port-forward.
$rotationSecret = 'push-rotation-keys'
$rotationKeys = @{}
foreach ($key in $applicationKeys) { $rotationKeys[$key] = RandomSecret; $rotationKeys["$key-secondary"] = RandomSecret }
$s0, $s1, $s2, $s3 = (RandomSecret), (RandomSecret), (RandomSecret), (RandomSecret)
function ApplyRotationSecret([string] $primary, [string] $secondary) {
    $arguments = @("--from-literal=turn-shared-secret=$primary", "--from-literal=turn-shared-secret-secondary=$secondary")
    foreach ($entry in $rotationKeys.GetEnumerator()) { $arguments += "--from-literal=$($entry.Key)=$($entry.Value)" }
    kubectl --context $Context --namespace $Namespace create secret generic $rotationSecret @arguments `
        --dry-run=client -o yaml | kubectl --context $Context --namespace $Namespace apply -f - | Out-Null
}
# The coturn pod's UID and the restart counts of all its containers.
function CoturnIdentity {
    $pods = @((kubectl --context $Context --namespace $Namespace get pods -l app.kubernetes.io/name=coturn -o json |
        ConvertFrom-Json).items)
    $restarts = 0
    foreach ($status in @($pods[0].status.containerStatuses) + @($pods[0].status.initContainerStatuses)) {
        if ($status) { $restarts += $status.restartCount }
    }
    "pods=$($pods.Count) uid=$($pods[0].metadata.uid) restarts=$restarts"
}
$forwardPort = 13478
# A new allocation over TCP through the port-forward with a credential minted from $secret.
function TcpAllocates([string] $secret) {
    $credential = New-TurnRestCredential $secret "chart-cluster-$(Get-Random)"
    $session = $null
    try {
        $session = New-TurnSession '127.0.0.1' $forwardPort $credential.username $credential.password
        (Invoke-TurnAllocate $session).ok
    } catch {
        $false
    } finally {
        Close-TurnSession $session
    }
}
# A refresh of the held allocation; a closed connection is a failed refresh.
function SafeRefresh {
    try { Invoke-TurnRefresh $script:held } catch { @{ ok = $false; code = "error: $($_.Exception.Message)" } }
}
# Waits up to 240 s (the kubelet's Secret propagation plus one sync interval) for
# TcpAllocates $secret to become $expected, refreshing the held allocation meanwhile.
function WaitForSync([string] $secret, [bool] $expected) {
    $deadline = (Get-Date).AddSeconds(240)
    do {
        if ((TcpAllocates $secret) -eq $expected) { return $true }
        $refresh = SafeRefresh
        if (-not $refresh.ok) { Write-Host "the held allocation's refresh failed (code $($refresh.code))" }
        Start-Sleep -Seconds 3
    } while ((Get-Date) -lt $deadline)
    $false
}
$rotationInstalled = $scenarios['internal TURN, secretSource database with secrets.overlap'] +
    @('--set', "calls.turn.internal.copyBinary=$($CopyBinary.ToString().ToLower())")
$forward = $null
$script:held = $null
try {
    ApplyRotationSecret $s1 $s0
    Check 'helm upgrade --install creates the internal TURN release with secretSource database' {
        $result = helm upgrade --install @release @rotationInstalled 2>&1 | Out-String
        $passed = $LASTEXITCODE -eq 0
        if (-not $passed) { Write-Host $result }
        $passed
    }
    Check 'database: the coturn pod (with its seed and sync containers) becomes Ready' { CoturnReady }
    Check 'database: the seeded secrets authenticate allocations from the primary and the secondary' {
        (TurnAllocationSucceeds $s1) -and (TurnAllocationSucceeds $s0)
    }
    $identity = CoturnIdentity
    Write-Output "coturn before the rotation: $identity"
    $forward = Start-Process kubectl -PassThru -NoNewWindow -ArgumentList @('--context', $Context,
        '--namespace', $Namespace, 'port-forward', 'deploy/push-coturn', "${forwardPort}:3478")
    Check 'database: an allocation with an S1 credential is held open over TCP' {
        $deadline = (Get-Date).AddSeconds(30)
        $credential = New-TurnRestCredential $s1
        do {
            Start-Sleep -Seconds 1
            try {
                $script:held = New-TurnSession '127.0.0.1' $forwardPort $credential.username $credential.password
            } catch {
                $script:held = $null
            }
        } while (-not $script:held -and (Get-Date) -lt $deadline)
        $script:held -and (Invoke-TurnAllocate $script:held).ok
    }
    ApplyRotationSecret $s2 $s1
    Check 'rotation {S2, S1}: the sidecar syncs, and a new S2 allocation over TCP succeeds' { WaitForSync $s2 $true }
    Check 'rotation {S2, S1}: an S2 allocation and refresh through the Service succeed' { TurnAllocationSucceeds $s2 }
    Check 'rotation {S2, S1}: the S1 allocation held since before the rotation still refreshes' {
        $refresh = SafeRefresh
        if (-not $refresh.ok) { Write-Host "refresh code $($refresh.code)" }
        $refresh.ok
    }
    ApplyRotationSecret $s2 $s3
    Check 'rotation {S2, S3}: once synced, a new S1 allocation over TCP is refused' { WaitForSync $s1 $false }
    Check 'rotation {S2, S3}: a new S1 allocation through the Service is refused' {
        $allocation = TurnAllocation '' $s1
        $passed = $allocation.exit -ne '0' -and $allocation.log -match 'Cannot complete Allocation'
        if (-not $passed) { Write-Host "exit code $($allocation.exit)"; Write-Host $allocation.log }
        $passed
    }
    Check 'rotation {S2, S3}: S2 still works and S3 is accepted' {
        (TurnAllocationSucceeds $s2) -and (TcpAllocates $s3)
    }
    Check 'rotation: coturn kept its pod and restarted nothing' {
        $after = CoturnIdentity
        if ($after -ne $identity) { Write-Host "before: $identity; after: $after" }
        $after -eq $identity
    }
    Check 'rotation: the seed and sync containers never logged a secret' {
        $logs = (kubectl --context $Context --namespace $Namespace logs deploy/push-coturn -c turn-secrets-seed 2>&1 | Out-String) +
            (kubectl --context $Context --namespace $Namespace logs deploy/push-coturn -c turn-secrets-sync 2>&1 | Out-String)
        $leaked = @($s0, $s1, $s2, $s3) | Where-Object { $logs.Contains($_) }
        $passed = $logs -match 'turn secrets synced' -and -not $leaked
        if (-not $passed) { Write-Host "synced line present: $($logs -match 'turn secrets synced'); leaked: $($leaked.Count)" }
        $passed
    }
} finally {
    Close-TurnSession $script:held
    if ($forward -and -not $forward.HasExited) { Stop-Process -Id $forward.Id }
    helm uninstall push --kube-context $Context --namespace $Namespace --wait 2>&1 | Out-Null
    kubectl --context $Context --namespace $Namespace delete secret $rotationSecret --ignore-not-found | Out-Null
}

if ($failures) {
    Write-Output "$failures check(s) failed"
    exit 1
}
Write-Output 'all cluster checks passed'
