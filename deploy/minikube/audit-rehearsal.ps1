#requires -Version 7.0
<#
.SYNOPSIS
Runs the audit trail acceptance on an existing local minikube profile.
.DESCRIPTION
Requires a running Docker-driver profile and its ready ingress-nginx addon. Creates a
unique disposable namespace and Helm release with the bundled PostgreSQL, a file archive
(development only, unlocked), push-audit and a webhook forwarding sink that points at an
in-namespace TLS echo pod. Sends messages with the smoke image, waits for the drain,
checks the hot store, asks push-admin for the status and an export, and checks the signed
webhook copy. Then it deletes only that namespace. It does not provision a cluster.

With -AzureArchiveUrl it runs on any cluster that you select with -Cluster (a kube context),
for example AKS, not on minikube. The pods use Azure workload identity (-AzureClientId, the
identity of push-audit), the images come from -Registry at -ImageTag, and the Azure CLI must be
signed in with rights on the container. It skips the local ingress, the dev mailbox and the
smoke scenario, which need minikube, so send a few messages yourself before it waits for the
drain. It uses the archive with its lock, and tries to delete and overwrite the locked start
probe, which the container must refuse. Run the checklist it prints by hand for what a script
cannot prove.
.EXAMPLE
deploy\minikube\audit-rehearsal.ps1 -Cluster push -Build
.EXAMPLE
deploy\minikube\audit-rehearsal.ps1 -Cluster aks-staging -AzureArchiveUrl https://account.blob.core.windows.net/audit-trail/push -AzureClientId 00000000-0000-0000-0000-000000000000 -Registry myregistry.azurecr.io/push-messenger -ImageTag 1.2.3
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidatePattern('^[a-z][a-z0-9-]*$')]
    [string] $Cluster,
    # Otherwise use push-messenger/<component>:dev already built in this profile.
    [switch] $Build,
    [ValidatePattern('^https://[a-z0-9]+\.blob\.core\.windows\.net/[a-z0-9-]+(/.*)?$')]
    [string] $AzureArchiveUrl,
    [ValidatePattern('^[0-9a-fA-F-]{36}$')]
    [string] $AzureClientId,
    # With -AzureArchiveUrl: where the images are, as <registry>/<path>/<component>:<ImageTag>.
    [ValidatePattern('^[a-z0-9.-]+(:[0-9]+)?(/[a-z0-9._-]+)*$')]
    [string] $Registry,
    [ValidatePattern('^[A-Za-z0-9_][A-Za-z0-9._-]{0,127}$')]
    [string] $ImageTag
)

$ErrorActionPreference = 'Stop'
if ($AzureArchiveUrl -and -not ($AzureClientId -and $Registry -and $ImageTag)) {
    throw '-AzureArchiveUrl needs -AzureClientId, -Registry and -ImageTag.'
}
if (-not $AzureArchiveUrl -and ($Registry -or $ImageTag -or $AzureClientId)) {
    throw '-AzureClientId, -Registry and -ImageTag are for -AzureArchiveUrl only.'
}
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$chart = Join-Path $root 'deploy\helm\push-messenger'
$id = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$namespace = "push-audit-$id"
$release = 'audit-check'
$tag = if ($AzureArchiveUrl) { $ImageTag } elseif ($Build) { "audit-check-$id" } else { 'dev' }
$components = 'auth', 'message-svc', 'gateway', 'worker', 'smoke', 'audit'
$imageKeys = @{ auth = 'auth'; 'message-svc' = 'messageSvc'; gateway = 'gateway'; worker = 'worker'; smoke = 'smoke'; audit = 'audit' }
$created = $false

function Invoke-Step([string] $What, [scriptblock] $Command) {
    Write-Host "==> $What"
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit code $LASTEXITCODE)" }
}

function New-RandomText([int] $Length) {
    -join (1..$Length | ForEach-Object { 'abcdefghijklmnopqrstuvwxyz0123456789'[(Get-Random -Maximum 36)] })
}

function Wait-Until([string] $What, [scriptblock] $Condition, [int] $Seconds = 240) {
    Write-Host "==> wait for $What"
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (& $Condition) { return }
        Start-Sleep -Seconds 5
    }
    throw "Timed out waiting for $What."
}

function Invoke-Sql([string] $Database, [string] $Query) {
    $output = kubectl --context $Cluster -n $namespace exec "$release-postgres-0" -- `
        psql -X -v ON_ERROR_STOP=1 -U push -d $Database -Atc $Query
    if ($LASTEXITCODE -ne 0) { throw "SQL failed in $Database." }
    "$output".Trim()
}

function New-EchoCertificate {
    $rsa = [Security.Cryptography.RSA]::Create(2048)
    $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new(
        'CN=audit-echo', $rsa, [Security.Cryptography.HashAlgorithmName]::SHA256,
        [Security.Cryptography.RSASignaturePadding]::Pkcs1)
    $names = [Security.Cryptography.X509Certificates.SubjectAlternativeNameBuilder]::new()
    $names.AddDnsName('audit-echo')
    $request.CertificateExtensions.Add($names.Build())
    $request.CertificateExtensions.Add(
        [Security.Cryptography.X509Certificates.X509BasicConstraintsExtension]::new($true, $false, 0, $true))
    $certificate = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddMinutes(-5), [DateTimeOffset]::UtcNow.AddDays(1))
    @{ Certificate = $certificate.ExportCertificatePem(); Key = $rsa.ExportPkcs8PrivateKeyPem() }
}

function Invoke-Manifest($Manifest) {
    $Manifest | ConvertTo-Json -Depth 12 -Compress | kubectl --context $Cluster create -f -
    if ($LASTEXITCODE -ne 0) { throw 'Cannot create a manifest.' }
}

function Invoke-Admin([string[]] $Arguments, [string] $Token) {
    $pod = "admin-$(New-RandomText 6)"
    $image = if ($AzureArchiveUrl) { "$Registry/audit:$tag" } else { "push-messenger/audit:$tag" }
    $pull = if ($AzureArchiveUrl) { 'IfNotPresent' } else { 'Never' }
    $output = kubectl --context $Cluster -n $namespace run $pod --rm -i --restart=Never `
        --image $image --image-pull-policy=$pull `
        --labels 'push.io/audit-admin-client=true' `
        --env "PUSH_ADMIN_URL=http://$release-audit-admin:8090" --env "PUSH_ADMIN_TOKEN=$Token" `
        --command -- /usr/local/bin/push-admin @Arguments
    if ($LASTEXITCODE -ne 0) { throw "push-admin $($Arguments -join ' ') failed (exit code $LASTEXITCODE)." }
    $output
}

if (-not $AzureArchiveUrl) {
    $profiles = minikube profile list -o json 2>$null | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect local minikube profiles.' }
    $profile = @($profiles.valid | Where-Object { $_.Name -eq $Cluster })
    if ($profile.Count -ne 1 -or $profile[0].Config.Driver -ne 'docker') {
        throw "Profile '$Cluster' must be an existing local Docker-driver minikube profile."
    }
    $state = minikube status -p $Cluster --format '{{.Host}}/{{.Kubelet}}/{{.APIServer}}' 2>$null
    if ($LASTEXITCODE -ne 0 -or $state -ne 'Running/Running/Running') {
        throw "Profile '$Cluster' is not running. Start an isolated local Docker-driver minikube profile and its ingress addon first; no deployed acceptance was run."
    }
    Invoke-Step 'verify existing local ingress controller' {
        kubectl --context $Cluster -n ingress-nginx rollout status deployment/ingress-nginx-controller --timeout=30s
    }
    $dockerVariables = 'DOCKER_TLS_VERIFY', 'DOCKER_HOST', 'DOCKER_CERT_PATH', 'MINIKUBE_ACTIVE_DOCKERD'
    $saved = @{}
    foreach ($name in $dockerVariables) { $saved[$name] = [Environment]::GetEnvironmentVariable($name) }
    try {
        $dockerEnv = minikube -p $Cluster docker-env --shell powershell
        if ($LASTEXITCODE -ne 0) { throw 'The profile must support Docker-driver image builds.' }
        $dockerEnv | Out-String | Invoke-Expression
        foreach ($component in $components) {
            if ($Build) {
                Invoke-Step "build $component into the local profile" {
                    docker build -f (Join-Path $root 'deploy\docker\Dockerfile') --target $component `
                        -t "push-messenger/${component}:$tag" $root
                }
            } else {
                docker image inspect "push-messenger/${component}:$tag" --format '{{.Id}}' | Out-Null
                if ($LASTEXITCODE -ne 0) { throw "Missing $component image; rerun with -Build." }
            }
        }
    } finally {
        foreach ($name in $dockerVariables) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    }
}

try {
    Invoke-Step 'create disposable namespace' { kubectl --context $Cluster create namespace $namespace }
    $created = $true
    $adminToken = New-RandomText 48
    $forwardSecret = New-RandomText 48
    $echo = New-EchoCertificate
    $key = [byte[]]::new(32)
    [Security.Cryptography.RandomNumberGenerator]::Fill($key)
    $script = @'
import http.server, ssl
class Echo(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        print("ECHO", self.headers.get("X-Push-Audit-Timestamp"), self.headers.get("X-Push-Audit-Signature"), len(body), flush=True)
        self.send_response(204); self.end_headers()
    def log_message(self, *args): pass
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("/tls/tls.crt", "/tls/tls.key")
server = http.server.HTTPServer(("0.0.0.0", 8443), Echo)
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
'@
    try {
        Invoke-Step 'create the trail key, the echo certificate and the echo script' {
            Invoke-Manifest @{ apiVersion = 'v1'; kind = 'Secret'; metadata = @{ name = 'audit-trail-key'; namespace = $namespace }
                type = 'Opaque'; data = @{ 'audit-trail-key' = [Convert]::ToBase64String($key) } }
            Invoke-Manifest @{ apiVersion = 'v1'; kind = 'Secret'; metadata = @{ name = 'audit-echo-tls'; namespace = $namespace }
                type = 'Opaque'; stringData = @{ 'tls.crt' = $echo.Certificate; 'tls.key' = $echo.Key } }
            Invoke-Manifest @{ apiVersion = 'v1'; kind = 'ConfigMap'; metadata = @{ name = 'audit-echo-ca'; namespace = $namespace }
                data = @{ 'ca.crt' = $echo.Certificate } }
            Invoke-Manifest @{ apiVersion = 'v1'; kind = 'ConfigMap'; metadata = @{ name = 'audit-echo-script'; namespace = $namespace }
                data = @{ 'echo.py' = $script } }
        }
    } finally {
        [Array]::Clear($key, 0, $key.Length)
        $echo = $null
    }
    $pod = @{ apiVersion = 'v1'; kind = 'Pod'
        metadata = @{ name = 'audit-echo'; namespace = $namespace; labels = @{ app = 'audit-echo' } }
        spec = @{ automountServiceAccountToken = $false
            containers = @(@{ name = 'echo'; image = 'python:3.12-alpine'; command = @('python', '/script/echo.py')
                ports = @(@{ containerPort = 8443 })
                volumeMounts = @(@{ name = 'tls'; mountPath = '/tls' }, @{ name = 'script'; mountPath = '/script' }) })
            volumes = @(@{ name = 'tls'; secret = @{ secretName = 'audit-echo-tls' } },
                @{ name = 'script'; configMap = @{ name = 'audit-echo-script' } }) } }
    $service = @{ apiVersion = 'v1'; kind = 'Service'; metadata = @{ name = 'audit-echo'; namespace = $namespace }
        spec = @{ selector = @{ app = 'audit-echo' }; ports = @(@{ port = 8443; targetPort = 8443 }) } }
    Invoke-Step 'start the TLS echo pod' {
        Invoke-Manifest $pod
        Invoke-Manifest $service
        kubectl --context $Cluster -n $namespace wait --for=condition=Ready pod/audit-echo --timeout=180s
    }

    $archive = if ($AzureArchiveUrl) { @('--set', "auditService.archiveUrl=$AzureArchiveUrl",
            '--set', "azure.workloadIdentity.clientIds.audit=$AzureClientId") }
        else { @('--set', 'auditService.archiveUrl=file:///var/lib/push-audit/archive',
            '--set', 'auditService.unlockedArchive=true') }
    # The dev mailbox, the minikube ingress and the smoke scenario are for minikube only.
    $environment = if ($AzureArchiveUrl) {
        @('--set', 'ingress.enabled=false', '--set', 'ingress.scheme=http', '--set', "ingress.host=audit-$id.local")
    } else {
        @('-f', (Join-Path $chart 'values-minikube.yaml'), '--set', "ingress.host=audit-$id.local")
    }
    $images = foreach ($component in $components) {
        $key = $imageKeys[$component]
        if ($AzureArchiveUrl) { '--set'; "images.$key.repository=$Registry/$component" }
        '--set'; "images.$key.tag=$tag"
    }
    $exportSink = '[{"type":"webhook","endpoint":"https://audit-echo:8443/audit","secretKey":"audit-forward-secret"}]'
    # No --wait: push-audit needs the two keys added to the chart's Secret just below.
    Invoke-Step 'install with the bundled PostgreSQL, push-audit and a webhook sink' {
        helm upgrade --install $release $chart --kube-context $Cluster --namespace $namespace `
            @environment `
            --set-json "audit={`"enabled`":true,`"attachments`":`"hash`",`"retention`":{`"days`":365,`"deletedAccountDays`":365},`"sink`":{`"primary`":{`"type`":`"immutableBlob`",`"provider`":`"azure`",`"container`":`"audit-trail`",`"keyRef`":`"audit-trail-key`"},`"export`":$exportSink}}" `
            --set auditService.enabled=true --set auditService.preview=true `
            --set-json 'auditService.volume={"emptyDir":{}}' `
            --set "auditService.stagingUrl=file:///var/lib/push-audit/staging" `
            --set auditService.key.secretName=audit-trail-key `
            --set auditService.admin.enabled=true --set auditService.admin.tokenSecretKey=audit-admin-token `
            --set auditService.forward.caConfigMap=audit-echo-ca `
            @archive @images
    }
    $patch = @{ stringData = @{ 'audit-admin-token' = $adminToken; 'audit-forward-secret' = $forwardSecret } } | ConvertTo-Json -Compress
    Invoke-Step 'add the operator token and the signing secret to the chart Secret' {
        kubectl --context $Cluster -n $namespace patch secret "$release-secrets" --type merge -p $patch
    }
    foreach ($deployment in 'message-svc', 'audit') {
        Invoke-Step "wait for $deployment" {
            kubectl --context $Cluster -n $namespace rollout status "deployment/$release-$deployment" --timeout=600s
        }
    }
    if ($AzureArchiveUrl) {
        Read-Host 'Send a few messages in a recorded conversation now, then press Enter' | Out-Null
    } else {
        Invoke-Step 'run the deployed smoke scenario, which sends messages' {
            helm test $release --kube-context $Cluster --namespace $namespace --logs --timeout 6m
        }
    }

    Wait-Until 'the outbox to drain' { (Invoke-Sql 'push_messaging' 'SELECT count(*) FROM messaging.audit_outbox') -eq '0' }
    Wait-Until 'records in the hot store' { [int](Invoke-Sql 'push_audit' 'SELECT count(*) FROM audit.record') -gt 0 }
    $roles = Invoke-Sql 'postgres' "SELECT count(*) FROM pg_roles WHERE rolname LIKE 'push_audit%' AND rolsuper"
    if ($roles -ne '0') { throw 'A push-audit role is a superuser.' }
    Write-Host 'PASS: the drain filled the hot store and no push-audit role is a superuser.'

    $status = Invoke-Admin @('audit', 'status') $adminToken
    if (-not ($status -join "`n")) { throw 'push-admin audit status printed nothing.' }
    $conversation = Invoke-Sql 'push_messaging' 'SELECT conversation_id FROM messaging.conversation LIMIT 1'
    $filter = if ($conversation) { @('--conversation', $conversation) } else { @() }
    $today = [DateTime]::UtcNow.ToString('yyyy-MM-dd')
    Invoke-Admin (@('audit', 'export', '--from', $today, '--to', $today) + $filter +
        @('--out', '/var/push-audit-exports/rehearsal')) $adminToken | Out-Host
    Write-Host 'PASS: push-admin status and the export.'

    $logs = kubectl --context $Cluster -n $namespace logs audit-echo
    if ($LASTEXITCODE -ne 0 -or "$logs" -notmatch 'ECHO \d+ v1=[0-9a-f]{64} \d+') {
        throw 'The echo pod received no signed webhook batch.'
    }
    Write-Host 'PASS: the webhook sink delivered a signed batch over TLS with the extra authority.'

    if ($AzureArchiveUrl) {
        $uri = [Uri]$AzureArchiveUrl
        $account = $uri.Host.Split('.')[0]
        $container, $prefix = $uri.AbsolutePath.Trim('/').Split('/', 2)
        $probe = az storage blob list --auth-mode login --account-name $account -c $container `
            --prefix "$prefix/lock-probe/".TrimStart('/') --query '[0].name' -o tsv
        if ($LASTEXITCODE -ne 0 -or -not $probe) { throw 'Cannot find the lock probe blob.' }
        az storage blob delete --auth-mode login --account-name $account -c $container -n $probe 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) { throw 'The container allowed a delete of a locked blob.' }
        $empty = New-TemporaryFile
        try {
            az storage blob upload --auth-mode login --account-name $account -c $container -n $probe -f $empty --overwrite 2>&1 | Out-Null
            $overwrote = $LASTEXITCODE -eq 0
        } finally { Remove-Item $empty -Force }
        if ($overwrote) {
            Write-Warning 'The overwrite made a new version. Check that the first version is still locked and unchanged.'
        }
        Write-Host 'PASS: the container refused to delete a locked blob.'
    }

    Write-Host @'

Checklist for a real Azure account. A script cannot prove these.
  [ ] The container has version-level immutability and a locked time-based policy of at least
      the longer of retention.days and retention.deletedAccountDays. A locked policy can only
      be extended.
  [ ] The identity of push-audit has Storage Blob Data Contributor on the container, and
      Storage Blob Data Owner if it must extend a policy, or set or clear a legal hold.
  [ ] The output of `push-audit lifecycle-policy` is applied to the account and the tier ages respect
      the early deletion periods (cool 30, cold 90, archive 180 days).
  [ ] An export that needs an archive-tier day reports "rehydrating" and works after the copy
      back (standard priority: up to 15 hours).
  [ ] The tables hot store, if used, works with Storage Table Data Contributor.
  [ ] Alerts from docs/audit-trail.md ("The metrics listener") fire in a test.
'@
} finally {
    if ($created) {
        Invoke-Step 'delete disposable namespace, including kept Secrets and PVCs' {
            kubectl --context $Cluster delete namespace $namespace --wait=true --timeout=180s
        }
    }
}
