#requires -Version 7.0
<#
.SYNOPSIS
Runs encrypted local-object-store image acceptance on an existing local minikube profile.
.DESCRIPTION
Requires a running Docker-driver profile and its ready ingress-nginx addon. Creates a
unique disposable namespace, dedicated KEK Secret and Helm release; runs the deployed
SDK/signed-link image scenario, checks ciphertext headers and empty PostgreSQL byte
tables, then deletes only that namespace. Does not provision a cluster or cloud resources.
.EXAMPLE
deploy\minikube\attachment-rehearsal.ps1 -Cluster push -Build
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidatePattern('^[a-z][a-z0-9-]*$')]
    [string] $Cluster,
    # Otherwise use push-messenger/<component>:dev already built in this profile.
    [switch] $Build
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$chart = Join-Path $root 'deploy\helm\push-messenger'
$id = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$namespace = "push-attachments-$id"
$release = 'attachment-check'
$tag = if ($Build) { "attachment-check-$id" } else { 'dev' }
$created = $false

function Invoke-Step([string] $What, [scriptblock] $Command) {
    Write-Host "==> $What"
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit code $LASTEXITCODE)" }
}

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
foreach ($name in $dockerVariables) {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
}
try {
    $dockerEnv = minikube -p $Cluster docker-env --shell powershell
    if ($LASTEXITCODE -ne 0) { throw 'The profile must support Docker-driver image builds.' }
    $dockerEnv | Out-String | Invoke-Expression
    foreach ($component in 'auth', 'message-svc', 'gateway', 'worker', 'smoke') {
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
    foreach ($name in $dockerVariables) {
        [Environment]::SetEnvironmentVariable($name, $saved[$name])
    }
}

try {
    Invoke-Step 'create disposable namespace' {
        kubectl --context $Cluster create namespace $namespace
    }
    $created = $true
    $key = [byte[]]::new(32)
    [Security.Cryptography.RandomNumberGenerator]::Fill($key)
    try {
        $secret = @{
            apiVersion = 'v1'; kind = 'Secret'
            metadata = @{ name = 'push-attachment-keys'; namespace = $namespace }
            type = 'Opaque'; data = @{ 'attachment-kek' = [Convert]::ToBase64String($key) }
        }
        Invoke-Step 'create dedicated attachment KEK without writing a key file' {
            $secret | ConvertTo-Json -Depth 5 -Compress | kubectl --context $Cluster create -f -
        }
    } finally {
        [Array]::Clear($key, 0, $key.Length)
        $secret = $null
    }
    Invoke-Step 'install encrypted local-object-store release' {
        helm upgrade --install $release $chart --kube-context $Cluster --namespace $namespace `
            -f (Join-Path $chart 'values-minikube.yaml') `
            -f (Join-Path $chart 'values-attachments-local.yaml') `
            --set "ingress.host=attachments-$id.local" `
            --set "images.auth.tag=$tag" --set "images.messageSvc.tag=$tag" `
            --set "images.gateway.tag=$tag" --set "images.worker.tag=$tag" `
            --set "images.smoke.tag=$tag" --wait --timeout 10m
    }
    Invoke-Step 'run deployed SDK image, thumbnail, digest and signed-link checks' {
        helm test $release --kube-context $Cluster --namespace $namespace --logs --timeout 6m
    }
    $query = 'SELECT (SELECT count(*) FROM messaging.attachment_blob_records), (SELECT count(*) FROM messaging.attachment_data), (SELECT count(*) FROM messaging.attachment_blob_chunks)'
    $counts = kubectl --context $Cluster -n $namespace exec "$release-postgres-0" -- `
        psql -X -v ON_ERROR_STOP=1 -U push -d push_messaging -Atc $query
    if ($LASTEXITCODE -ne 0 -or "$counts".Trim() -notmatch '^[1-9][0-9]*\|0\|0$') {
        throw 'Expected live object metadata and no PostgreSQL attachment bytes/chunks.'
    }
    $uid = kubectl --context $Cluster -n $namespace get pod `
        -l "app.kubernetes.io/instance=$release,app.kubernetes.io/name=message-svc" `
        -o 'jsonpath={.items[0].metadata.uid}'
    if ($LASTEXITCODE -ne 0 -or $uid -notmatch '^[a-f0-9-]{36}$') { throw 'Cannot identify the message-svc pod.' }
    $path = "/var/lib/kubelet/pods/$uid/volumes/kubernetes.io~empty-dir/attachment-bytes"
    $headers = minikube -p $Cluster ssh -- "sudo find '$path' -type f -exec od -An -tx1 -N8 {} \;"
    if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect local object ciphertext in the disposable pod volume.' }
    $lines = @($headers | ForEach-Object { ($_ -replace '\s+', ' ').Trim() } | Where-Object { $_ })
    if (-not $lines.Count -or @($lines | Where-Object { $_ -ne '50 55 53 48 42 4c 42 00' }).Count) {
        throw 'Expected only PUSHBLB ciphertext headers, not plaintext PNG objects.'
    }
    Write-Host 'PASS: deployed encrypted local-object-store images, signed downloads, ciphertext and metadata-only PostgreSQL.'
} finally {
    if ($created) {
        Invoke-Step 'delete disposable namespace, including kept Secrets and PVCs' {
            kubectl --context $Cluster delete namespace $namespace --wait=true --timeout=180s
        }
    }
}
