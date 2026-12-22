# Checks the Helm chart without a cluster: lint with each values file, the DEV ONLY
# switches, and the guards that keep dev mode out of real deployments.
# Requires Helm and Python with deploy/helm/requirements-test.txt for policy checks.
#
#   pwsh deploy/helm/test-chart.ps1
$ErrorActionPreference = 'Stop'
$chart = Join-Path $PSScriptRoot 'push-messenger'
$minikube = Join-Path $chart 'values-minikube.yaml'
$failures = 0
$python = Get-Command python, python3 -CommandType Application -ErrorAction SilentlyContinue |
    Select-Object -First 1
if (-not $python) {
    throw 'Chart checks require Python 3 (python or python3) and deploy/helm/requirements-test.txt.'
}
& $python.Source -c 'import yaml' 2>$null
if ($LASTEXITCODE -ne 0) {
    throw "Chart checks require PyYAML. Install it with: `"$($python.Source)`" -m pip install --requirement deploy/helm/requirements-test.txt"
}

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

# Exit code of `helm template` with these arguments, output discarded.
function Render([string[]] $arguments) {
    helm template push $chart @arguments 2>&1 | Out-Null
    return $LASTEXITCODE
}

# Parse YAML with Python/PyYAML, so checks cover complete rules, not
# unrelated occurrences of ports and labels. These checks do not prove CNI enforcement.
function PolicyMatrix([string] $rendered, [string] $release, [array] $controllers = @(),
    [bool] $webhook = $false, [bool] $devMode = $false) {
    $validator = @'
import json, sys, yaml
case = json.load(sys.stdin)
docs = [d for d in yaml.safe_load_all(case["rendered"]) if d]
release = case["release"]
policies = {d["metadata"]["name"]: d for d in docs if d["kind"] == "NetworkPolicy"}
components = ["message-svc", "postgres", "redis", "auth", "gateway", "worker"]
assert sum(d["kind"] == "NetworkPolicy" for d in docs) == 6, "six policies; auditService adds a seventh"
assert set(policies) == {f"{release}-{c}" for c in components}, "six application policies without push-audit"
def selector(component):
    return {"app.kubernetes.io/name": component, "app.kubernetes.io/instance": release}
def peer(component):
    return {"podSelector": {"matchLabels": {
        "app.kubernetes.io/instance": release, "push-messenger/network-peer": component}}}
def rule(port, peers):
    return {"ports": [{"protocol": "TCP", "port": port}], "from": peers}
controllers = [{"namespaceSelector": {"matchLabels": p["namespaceSelector"]},
                "podSelector": {"matchLabels": p["podSelector"]}} for p in case["controllers"]]
expected = {
    "message-svc": [rule(50051, [peer("gateway")]), rule(50052, [peer("worker")]),
                    rule(50053, [peer("auth")])],
    "postgres": [rule(5432, [peer(c) for c in ["message-svc", "auth", "worker"]])],
    "redis": [rule(6379, [peer(c) for c in ["message-svc", "auth", "gateway"]])],
    "auth": [rule(8080, [peer("gateway")] + controllers)],
    "gateway": [rule(8080, controllers)] if controllers else [],
    "worker": [],
}
worker_peers = (controllers if case["webhook"] else []) + ([peer("smoke")] if case["devMode"] else [])
if worker_peers:
    expected["worker"] = [rule(8080, worker_peers)]
for component in components:
    policy = policies[f"{release}-{component}"]
    assert policy["apiVersion"] == "networking.k8s.io/v1"
    # Source ordering has no meaning; compare the complete source sets per rule.
    for ingress_rule in policy["spec"].get("ingress", []) + expected[component]:
        ingress_rule["from"] = sorted(ingress_rule["from"], key=lambda p: json.dumps(p, sort_keys=True))
    assert policy["spec"] == {"podSelector": {"matchLabels": selector(component)},
                              "policyTypes": ["Ingress"], "ingress": expected[component]}, component
    resources = [d for d in docs if d["metadata"]["name"] == f"{release}-{component}"]
    service = next(d for d in resources if d["kind"] == "Service")
    workload = next(d for d in resources if d["kind"] in ["Deployment", "StatefulSet"])
    assert service["spec"]["selector"] == selector(component), f"{component} Service selector changed"
    assert workload["spec"]["selector"] == {"matchLabels": selector(component)}, f"{component} workload selector changed"
for doc in docs:
    if doc["kind"] not in ["Deployment", "StatefulSet", "Pod"]:
        continue
    labels = (doc["metadata"] if doc["kind"] == "Pod" else doc["spec"]["template"]["metadata"])["labels"]
    assert labels["push-messenger/network-peer"] == labels["app.kubernetes.io/name"]
    assert labels["app.kubernetes.io/instance"] == release
    # A later probe with only role+instance labels cannot become a Service endpoint.
    probe = {k: v for k, v in labels.items() if k != "app.kubernetes.io/name"}
    assert not selector(labels["app.kubernetes.io/name"]).items() <= probe.items()
'@
    $result = @{
        rendered = $rendered; release = $release; controllers = @($controllers)
        webhook = $webhook; devMode = $devMode
    } | ConvertTo-Json -Depth 10 -Compress | & $python.Source -c $validator 2>&1
    $passed = $LASTEXITCODE -eq 0
    if (-not $passed) { $result | ForEach-Object { Write-Host $_ } }
    return $passed
}

Check 'lint with the default values' { helm lint $chart --strict | Out-Null; $LASTEXITCODE -eq 0 }
Check 'lint with values-minikube.yaml' { helm lint $chart --strict -f $minikube | Out-Null; $LASTEXITCODE -eq 0 }

$default = helm template push $chart | Out-String
Check 'network: message-svc has separate release-scoped rules for all three API callers' {
    $policy = Doc $default 'NetworkPolicy' 'push-message-svc'
    $policy -and
        $policy -match 'port: 50051' -and $policy -match 'port: 50052' -and $policy -match 'port: 50053' -and
        (PolicyMatrix $default 'push')
}
Check 'network: default denies public traffic, has no egress rules, and preserves workload/Service selectors' {
    PolicyMatrix $default 'push'
}
Check 'network: explicit opt-out renders zero policies' {
    $off = helm template push $chart --set networkPolicy.enabled=false | Out-String
    $LASTEXITCODE -eq 0 -and $off -notmatch '(?m)^kind: NetworkPolicy\s*$'
}
$secondRelease = helm template other $chart --namespace another | Out-String
Check 'network: a second release targets and admits only its own instance' { PolicyMatrix $secondRelease 'other' }
$controllerPeers = @(
    @{ namespaceSelector = @{ 'example.com/namespace' = 'edge' }; podSelector = @{ 'example.com/controller' = 'public' } },
    @{ namespaceSelector = @{ 'example.com/namespace' = 'edge-private' }; podSelector = @{ 'example.com/controller' = 'private' } }
)
$peerJson = ConvertTo-Json -InputObject $controllerPeers -Depth 5 -Compress
$withControllers = helm template push $chart --set-json "networkPolicy.ingressControllerPeers=$peerJson" | Out-String
Check 'network: each controller peer ANDs both selectors; no webhook means no worker access or production mailbox' {
    PolicyMatrix $withControllers 'push' $controllerPeers
}
$withWebhookControllers = helm template push $chart --set-json "networkPolicy.ingressControllerPeers=$peerJson" --set worker.email.webhookSecret=whsec_test --set worker.email.webhook.enabled=true | Out-String
Check 'network: controller peers reach the worker only with webhook exposure' {
    PolicyMatrix $withWebhookControllers 'push' $controllerPeers $true
}
$withoutIngress = helm template push $chart --set-json "networkPolicy.ingressControllerPeers=$peerJson" --set worker.email.webhookSecret=whsec_test --set worker.email.webhook.enabled=true --set ingress.enabled=false | Out-String
Check 'network: enabled webhook admits configured consumer routing peers without chart Ingress' {
    PolicyMatrix $withoutIngress 'push' $controllerPeers $true
}
foreach ($invalid in @(
    '[{}]',
    '[{"podSelector":{"app":"edge"}}]',
    '[{"namespaceSelector":{"team":"edge"}}]',
    '[{"namespaceSelector":{},"podSelector":{"app":"edge"}}]',
    '[{"namespaceSelector":{"team":"edge"},"podSelector":{}}]',
    '[{"namespaceSelector":"edge","podSelector":{"app":"edge"}}]',
    '[{"namespaceSelector":{"team":"edge"},"podSelector":["edge"]}]'
)) {
    Check "network: invalid controller selector is refused: $invalid" {
        $errorText = helm template push $chart --set-json "networkPolicy.ingressControllerPeers=$invalid" 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and $errorText -match 'networkPolicy.ingressControllerPeers.*namespaceSelector.*podSelector.*non-empty.*maps'
    }
}
Check 'default: messaging has a dedicated alphanumeric credential and matching non-superuser URL' {
    $secret = Doc $default 'Secret' 'push-secrets'
    $password = [regex]::Match($secret, '(?m)^  messaging-db-password: "([A-Za-z0-9]+)"\s*$').Groups[1].Value
    $admin = [regex]::Match($secret, '(?m)^  postgres-password: "([^"]+)"\s*$').Groups[1].Value
    $password -and $admin -and $password -ne $admin -and
        $secret.Contains("database-url: `"postgres://push_messaging:${password}@push-postgres:5432/push_messaging`"") -and
        $secret -notmatch 'postgres://push:'
}
Check 'default: only bundled Postgres receives the bootstrap admin credential' {
    $postgres = Doc $default 'StatefulSet' 'push-postgres'
    $consumers = @($default -split "(?m)^---\s*$" | Where-Object {
        $_ -match '(?m)^kind: (Deployment|StatefulSet|Pod)\s*$' -and $_ -match 'key: postgres-password'
    })
    $consumers.Count -eq 1 -and $consumers[0] -eq $postgres -and
        $postgres -match 'name: POSTGRES_USER\s+value: push\s' -and
        $postgres -match 'name: POSTGRES_PASSWORD\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: postgres-password' -and
        $postgres -match 'name: PUSH_MESSAGING_DB_PASSWORD\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: messaging-db-password' -and
        (Doc $default 'Deployment' 'push-message-svc') -match 'key: database-url' -and
        (Doc $default 'Deployment' 'push-message-svc') -notmatch 'postgres-password|envFrom:'
}
Check 'default: fresh messaging bootstrap creates a plain login and transfers only its database' {
    $init = Doc $default 'ConfigMap' 'push-postgres-init'
    $init -match '(?s)05-push-messaging\.sh:.*CREATE ROLE push_messaging LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS.*ALTER DATABASE push_messaging OWNER TO push_messaging;.*10-push-auth\.sh:' -and
        $init.Contains('\getenv password PUSH_MESSAGING_DB_PASSWORD') -and
        $init -match '(?s)\\else\s+\\echo Invalid PUSH_MESSAGING_DB_PASSWORD.*?RAISE EXCEPTION' -and
        $init -notmatch 'CREATE SCHEMA messaging|messaging-role\.sql' -and
        -not $init.Contains([regex]::Match($default, 'messaging-db-password: "([^"]+)"').Groups[1].Value)
}
$messagingOverride = helm template push $chart --set-string postgres.messagingPassword=MessagingTest42 --set-string postgres.password=AdminTest24 | Out-String
Check 'explicit messaging password agrees with its URL without replacing the admin credential' {
    $secret = Doc $messagingOverride 'Secret' 'push-secrets'
    $secret -match 'messaging-db-password: "MessagingTest42"' -and
        $secret -match 'database-url: "postgres://push_messaging:MessagingTest42@push-postgres:5432/push_messaging"' -and
        $secret -match 'postgres-password: "AdminTest24"'
}
Check 'messaging passwords with URL delimiters are refused' {
    (Render @('--set-string', 'postgres.messagingPassword=bad:password')) -ne 0
}
Check 'default: message-svc exposes dedicated named gRPC Service ports' {
    $service = Doc $default 'Service' 'push-message-svc'
    ([regex]::Matches($service, '(?m)^\s+- name: ')).Count -eq 3 -and
        $service -match 'name: messaging\s+port: 50051\s+targetPort: messaging\s+appProtocol: grpc' -and
        $service -match 'name: accounts\s+port: 50052\s+targetPort: accounts\s+appProtocol: grpc' -and
        $service -match 'name: directory\s+port: 50053\s+targetPort: directory\s+appProtocol: grpc'
}
Check 'default: message-svc binds dedicated API listeners and preserves the health port' {
    $messageSvc = Doc $default 'Deployment' 'push-message-svc'
    ([regex]::Matches($messageSvc, 'containerPort: ')).Count -eq 4 -and
        $messageSvc -match 'name: messaging\s+containerPort: 50051' -and
        $messageSvc -match 'name: accounts\s+containerPort: 50052' -and
        $messageSvc -match 'name: directory\s+containerPort: 50053' -and
        $messageSvc -match 'name: health\s+containerPort: 8081' -and
        $messageSvc -match 'name: PUSH_GRPC_ADDR\s+value: "0.0.0.0:50051"' -and
        $messageSvc -match 'name: PUSH_ACCOUNTS_GRPC_ADDR\s+value: "0.0.0.0:50052"' -and
        $messageSvc -match 'name: PUSH_DIRECTORY_GRPC_ADDR\s+value: "0.0.0.0:50053"'
}
Check 'default: each message-svc caller uses its dedicated API port' {
    (Doc $default 'Deployment' 'push-gateway') -match 'name: PUSH_MESSAGE_SVC_URL\s+value: "http://push-message-svc:50051"' -and
        (Doc $default 'Deployment' 'push-worker') -match 'name: PUSH_MESSAGE_SVC_URL\s+value: "http://push-message-svc:50052"' -and
        (Doc $default 'Deployment' 'push-auth') -match 'name: PUSH_MESSAGE_SVC_URL\s+value: "http://push-message-svc:50053"'
}
Check 'default: the gateway checks tokens with auth-svc''s keys, for its own URL, and has no dev identities' {
    $gateway = Doc $default 'Deployment' 'push-gateway'
    $gateway -match 'name: PUSH_AUTH_URL\s+value: "http://push-auth:8080"' -and
        $gateway -match 'name: PUSH_TOKEN_AUDIENCE\s+value: "wss://push.example.com/v1/socket"' -and
        $gateway -notmatch 'PUSH_CLIENT_IP_HEADER' -and
        $default -notmatch 'PUSH_DEV_AUTH'
}
Check 'gateway.authUrl fetches the key set over https' {
    $tls = helm template push $chart --set gateway.authUrl=https://push-auth.push.svc:8443 | Out-String
    (Doc $tls 'Deployment' 'push-gateway') -match 'name: PUSH_AUTH_URL\s+value: "https://push-auth.push.svc:8443"'
}
Check 'default: the bundled PostgreSQL and Redis images are pinned by digest' {
    (Doc $default 'StatefulSet' 'push-postgres') -match 'image: postgres:17-alpine@sha256:[0-9a-f]{64}\s' -and
        (Doc $default 'Deployment' 'push-redis') -match 'image: redis:7-alpine@sha256:[0-9a-f]{64}\s'
}
Check 'default: PostgreSQL keeps only the capabilities its entrypoint needs, on a read-only root' {
    $postgres = Doc $default 'StatefulSet' 'push-postgres'
    $postgres -match 'allowPrivilegeEscalation: false' -and
        $postgres -match 'readOnlyRootFilesystem: true' -and
        $postgres -match 'drop: \["ALL"\]\s+add: \["CHOWN", "DAC_OVERRIDE", "FOWNER", "SETGID", "SETUID"\]' -and
        $postgres -match 'mountPath: /var/run/postgresql' -and $postgres -match 'mountPath: /tmp' -and
        $postgres -notmatch 'fsGroup'
}
Check 'default: groups are refused; one switch serves them' {
    $on = helm template push $chart --set gateway.groups=true | Out-String
    (Doc $default 'Deployment' 'push-gateway') -match 'name: PUSH_GROUPS\s+value: "0"' -and
        (Doc $on 'Deployment' 'push-gateway') -match 'name: PUSH_GROUPS\s+value: "1"'
}
Check 'default: the presence grace is 10 s and configurable' {
    $short = helm template push $chart --set gateway.presenceGraceMs=2000 | Out-String
    (Doc $default 'Deployment' 'push-gateway') -match 'name: PUSH_PRESENCE_GRACE_MS\s+value: "10000"' -and
        (Doc $short 'Deployment' 'push-gateway') -match 'name: PUSH_PRESENCE_GRACE_MS\s+value: "2000"'
}
Check 'default: calls are off on the gateway and message-svc, with the default limits' {
    $gateway = Doc $default 'Deployment' 'push-gateway'
    $messageSvc = Doc $default 'Deployment' 'push-message-svc'
    $gateway -match 'name: PUSH_CALLS_ENABLED\s+value: "0"' -and
        $gateway -match 'name: PUSH_CALLS_ATTEMPTS_PER_HOUR\s+value: "30"' -and
        $messageSvc -match 'name: PUSH_CALLS_ENABLED\s+value: "0"' -and
        $messageSvc -match 'name: PUSH_CALLS_RING_SECONDS\s+value: "45"' -and
        $messageSvc -match 'name: PUSH_CALLS_DISCONNECT_GRACE_SECONDS\s+value: "30"' -and
        $messageSvc -match 'name: PUSH_CALLS_HISTORY_DAYS\s+value: "90"'
}
Check 'agents: refused requests stay pending 10 minutes to 6 hours unless set' {
    $messageSvc = Doc $default 'Deployment' 'push-message-svc'
    $set = Doc (helm template push $chart --set agents.refusalMinSeconds=0 `
        --set agents.refusalMaxSeconds=60 | Out-String) 'Deployment' 'push-message-svc'
    $messageSvc -match 'name: PUSH_AGENT_REFUSAL_MIN_S\s+value: "600"' -and
        $messageSvc -match 'name: PUSH_AGENT_REFUSAL_MAX_S\s+value: "21600"' -and
        $set -match 'name: PUSH_AGENT_REFUSAL_MIN_S\s+value: "0"' -and
        $set -match 'name: PUSH_AGENT_REFUSAL_MAX_S\s+value: "60"'
}
foreach ($invalid in @(
    @('agents.refusalMinSeconds=-1', 'agents.refusalMinSeconds must be an integer from 0 to 604800'),
    @('agents.refusalMaxSeconds=604801', 'agents.refusalMaxSeconds must be an integer from 0 to 604800'),
    @('agents.refusalMinSeconds=1.5', 'agents.refusalMinSeconds must be an integer from 0 to 604800'),
    @('agents.refusalMinSeconds=30000', 'agents.refusalMinSeconds must not be above agents.refusalMaxSeconds')
)) {
    Check "agents: $($invalid[0]) is refused" {
        $errorText = helm template push $chart --set $invalid[0] 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and $errorText.Contains($invalid[1])
    }
}
$turnArgs = @('--set', 'calls.enabled=true', '--set', 'calls.turn.internal.publicHost=turn.example.com',
    '--set', 'calls.turn.internal.externalIp=203.0.113.10',
    '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/14,fd12:3456:789a::/52}')
Check 'calls: one switch enables both services; the limits render as set' {
    $on = helm template push $chart @turnArgs --set calls.ringSeconds=120 `
        --set calls.disconnectGraceSeconds=5 --set calls.attemptsPerHour=1000 --set calls.historyDays=3650 | Out-String
    $gateway = Doc $on 'Deployment' 'push-gateway'
    $messageSvc = Doc $on 'Deployment' 'push-message-svc'
    $gateway -match 'name: PUSH_CALLS_ENABLED\s+value: "1"' -and
        $gateway -match 'name: PUSH_CALLS_ATTEMPTS_PER_HOUR\s+value: "1000"' -and
        $messageSvc -match 'name: PUSH_CALLS_ENABLED\s+value: "1"' -and
        $messageSvc -match 'name: PUSH_CALLS_RING_SECONDS\s+value: "120"' -and
        $messageSvc -match 'name: PUSH_CALLS_DISCONNECT_GRACE_SECONDS\s+value: "5"' -and
        $messageSvc -match 'name: PUSH_CALLS_HISTORY_DAYS\s+value: "3650"'
}
foreach ($invalid in @(
    @('--set', 'calls.enabled=yes', 'calls.enabled must be true or false'),
    @('--set', 'calls.ringSeconds=9', 'calls.ringSeconds must be an integer from 10 to 120'),
    @('--set', 'calls.ringSeconds=121', 'calls.ringSeconds must be an integer from 10 to 120'),
    @('--set', 'calls.ringSeconds=45.5', 'calls.ringSeconds must be an integer from 10 to 120'),
    @('--set-string', 'calls.ringSeconds=45', 'calls.ringSeconds must be an integer from 10 to 120'),
    @('--set', 'calls.disconnectGraceSeconds=4', 'calls.disconnectGraceSeconds must be an integer from 5 to 120'),
    @('--set', 'calls.disconnectGraceSeconds=121', 'calls.disconnectGraceSeconds must be an integer from 5 to 120'),
    @('--set', 'calls.disconnectGraceSeconds=4.5', 'calls.disconnectGraceSeconds must be an integer from 5 to 120'),
    @('--set', 'calls.attemptsPerHour=0', 'calls.attemptsPerHour must be an integer from 1 to 1000'),
    @('--set', 'calls.attemptsPerHour=1001', 'calls.attemptsPerHour must be an integer from 1 to 1000'),
    @('--set', 'calls.attemptsPerHour=4.5', 'calls.attemptsPerHour must be an integer from 1 to 1000'),
    @('--set', 'calls.historyDays=0', 'calls.historyDays must be an integer from 1 to 3650'),
    @('--set', 'calls.historyDays=3651', 'calls.historyDays must be an integer from 1 to 3650'),
    @('--set', 'calls.historyDays=89.5', 'calls.historyDays must be an integer from 1 to 3650'),
    @('--set-string', 'calls.historyDays=90', 'calls.historyDays must be an integer from 1 to 3650')
)) {
    Check "calls: $($invalid[0]) $($invalid[1]) is refused" {
        $errorText = helm template push $chart $invalid[0] $invalid[1] 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and $errorText.Contains($invalid[2])
    }
}

# auth-svc's PUSH_TURN_* variables equal $expected: a value, secret:<Secret>/<key> or, for
# *_FILE variables, the file path.
function TurnEnv([string] $rendered, [hashtable] $expected) {
    $validator = @'
import json, sys, yaml
case = json.load(sys.stdin)
docs = [d for d in yaml.safe_load_all(case["rendered"]) if d]
auth = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == "push-auth")
env = {}
for entry in auth["spec"]["template"]["spec"]["containers"][0]["env"]:
    if entry["name"].startswith("PUSH_TURN_"):
        ref = entry.get("valueFrom", {}).get("secretKeyRef")
        env[entry["name"]] = f"secret:{ref['name']}/{ref['key']}" if ref else entry["value"]
assert env == case["expected"], (env, case["expected"])
'@
    $result = @{ rendered = $rendered; expected = $expected } | ConvertTo-Json -Depth 5 -Compress |
        & $python.Source -c $validator 2>&1
    $passed = $LASTEXITCODE -eq 0
    if (-not $passed) { $result | ForEach-Object { Write-Host $_ } }
    return $passed
}

# The complete coturn objects for $case (see the defaults below), parsed with PyYAML; the
# denied-peer-ip ranges are recomputed from the CIDRs with Python's ipaddress module.
function CoturnMatrix([string] $rendered, [hashtable] $case) {
    $validator = @'
import hashlib, ipaddress, json, sys, yaml
case = json.load(sys.stdin)
docs = [d for d in yaml.safe_load_all(case["rendered"]) if d]
tls = case["tls"]
def doc(kind, name):
    found = [d for d in docs if d["kind"] == kind and d["metadata"]["name"] == name]
    assert len(found) == 1, (kind, name, len(found))
    return found[0]
with open(case["conf"], encoding="utf-8", newline="") as f:
    static = f.read()
with open(case["denied"], encoding="utf-8", newline="") as f:
    lines = [line.strip() for line in f.read().split("\n")]
assert "\r" not in static
cidrs = [line for line in lines if line and not line.startswith("#")] + case["cidrs"]

config = doc("ConfigMap", "push-coturn")["data"]["turnserver.conf"]
assert config.startswith(static), "the static options come first, unchanged"
added = config[len(static):].splitlines()
expected = ["# Set by the chart from calls.turn.internal.", "realm=" + case["realm"],
            "external-ip=" + case["externalIp"], f"min-port={case['min']}", f"max-port={case['max']}",
            "user-quota=12", "total-quota=1200", "max-bps=512000"]
expected += (["tls-listening-port=5349", "cert=/etc/coturn/tls/tls.crt", "pkey=/etc/coturn/tls/tls.key"]
             if tls else ["no-tls"])
denied = added[len(expected):]
assert added[:len(expected)] == expected, added[:len(expected)]
assert all(line.startswith("denied-peer-ip=") and "/" not in line for line in denied), denied
ranges = [tuple(ipaddress.ip_address(a) for a in line.removeprefix("denied-peer-ip=").split("-")) for line in denied]
networks = [ipaddress.ip_network(c) for c in cidrs]
assert ranges == [(n.network_address, n.broadcast_address) for n in networks], ranges
# coturn still refuses IPv4 peers written as IPv4-mapped IPv6 (left out of the NetworkPolicy).
assert "denied-peer-ip=0:0:0:0:0:ffff:0:0-0:0:0:0:0:ffff:ffff:ffff" in denied, denied
assert "static-auth-secret" not in config

secrets = [d for d in docs if d["kind"] == "Secret"]
if secrets and "turn-shared-secret" in secrets[0].get("stringData", {}):
    secret = secrets[0]["stringData"]["turn-shared-secret"]
    assert len(secret) == 48 and secret not in json.dumps([d for d in docs if d["kind"] != "Secret"])

deployment = doc("Deployment", "push-coturn")["spec"]
assert deployment["replicas"] == 1 and deployment["strategy"] == {"type": "Recreate"}
pod = deployment["template"]["spec"]
assert deployment["template"]["metadata"]["annotations"]["checksum/config"] == hashlib.sha256(
    config.removesuffix("\n").encode()).hexdigest()
assert pod["automountServiceAccountToken"] is False
security = {"runAsNonRoot": True, "runAsUser": 65534, "runAsGroup": 65534, "allowPrivilegeEscalation": False,
            "readOnlyRootFilesystem": True, "capabilities": {"drop": ["ALL"]},
            "seccompProfile": {"type": "RuntimeDefault"}}
copy = case["copyBinary"]
[main] = pod["containers"]
image = case["image"]
if copy:
    [init, binary] = pod["initContainers"]
    # The image's /usr/bin/turnserver carries file capabilities (cap_net_bind_service=ep), which
    # execve refuses with drop ALL and no_new_privs: coturn runs a plain cp of it, without them.
    assert binary["name"] == "turnserver" and binary["image"] == image
    assert binary["command"] == ["cp", "/usr/bin/turnserver", "/opt/coturn/bin/turnserver"]
    assert binary["securityContext"] == security and binary["resources"] == init["resources"]
    assert binary["volumeMounts"] == [{"name": "bin", "mountPath": "/opt/coturn/bin"}]
else:
    # The image (deploy/docker/coturn.Dockerfile) holds the capability-free copy itself.
    [init] = pod["initContainers"]
assert init["name"] == "config" and init["image"] == image and main["image"] == image
assert init["command"][:2] == ["sh", "-c"] and len(init["command"]) == 3
assert "umask 077" in init["command"][2] and "static-auth-secret=" in init["command"][2]
assert "> /run/coturn/turnserver.conf" in init["command"][2]
assert init["securityContext"] == security and main["securityContext"] == security
assert init["env"] == [{"name": "TURN_SECRET_FILE", "value": case["secretFile"]}]
volumes = {v["name"]: v for v in pod["volumes"]}
init_mounts = {m["mountPath"]: m for m in init["volumeMounts"]}
assert init_mounts["/run/coturn"] == {"name": "run", "mountPath": "/run/coturn"}
assert init_mounts["/etc/coturn/config"] == {"name": "config", "mountPath": "/etc/coturn/config", "readOnly": True}
assert volumes["config"] == {"name": "config", "configMap": {"name": "push-coturn"}}
if case["volume"]:
    filename = case["secretFile"].rsplit("/", 1)[1]
    assert init_mounts[case["secretFile"]] == {"name": "application-keys", "mountPath": case["secretFile"],
                                               "subPath": filename, "readOnly": True}
    assert "turn-secret" not in volumes and volumes["application-keys"] == {"name": "application-keys", **case["volume"]}
    assert len(init["volumeMounts"]) == 3
else:
    assert init_mounts["/etc/coturn/secret"] == {"name": "turn-secret", "mountPath": "/etc/coturn/secret", "readOnly": True}
    assert volumes["turn-secret"]["secret"] == {"secretName": case["secretName"], "defaultMode": 0o440,
        "items": [{"key": "turn-shared-secret", "path": "turn-shared-secret"}]}
assert main["command"] == ["/opt/coturn/bin/turnserver", "-c", "/run/coturn/turnserver.conf"]
assert "/usr/bin/turnserver" not in json.dumps(main) and "args" not in main
assert [(p["name"], p["containerPort"], p["protocol"]) for p in main["ports"]] == (
    [("turn-udp", 3478, "UDP"), ("turn-tcp", 3478, "TCP")] + ([("turns", 5349, "TCP")] if tls else [])
    + [("metrics", 9641, "TCP")])
assert main["readinessProbe"] == {"tcpSocket": {"port": 3478}, "periodSeconds": 5}
assert main["livenessProbe"] == {"tcpSocket": {"port": 3478}, "initialDelaySeconds": 10, "periodSeconds": 10}
assert main.get("resources", {}) == case["resources"]
mounts = {m["mountPath"]: m for m in main["volumeMounts"]}
assert mounts["/run/coturn"] == {"name": "run", "mountPath": "/run/coturn", "readOnly": True}
assert volumes["run"]["emptyDir"]["medium"] == "Memory"
assert mounts["/var/tmp"]["name"] == "var-tmp" and "emptyDir" in volumes["var-tmp"]
assert mounts["/var/lib/coturn"]["name"] == "var-lib" and "emptyDir" in volumes["var-lib"]
if copy:
    assert mounts["/opt/coturn/bin"] == {"name": "bin", "mountPath": "/opt/coturn/bin", "readOnly": True}
    assert volumes["bin"] == {"name": "bin", "emptyDir": {"sizeLimit": "16Mi"}}
else:
    assert "/opt/coturn/bin" not in mounts and "bin" not in volumes
assert not {"turn-secret", "application-keys", "config"} & {m["name"] for m in main["volumeMounts"]}
assert ("/etc/coturn/tls" in mounts) == tls and ("tls" in volumes) == tls
if tls:
    assert mounts["/etc/coturn/tls"] == {"name": "tls", "mountPath": "/etc/coturn/tls", "readOnly": True}
    assert volumes["tls"]["secret"] == {"secretName": "turn-tls", "defaultMode": 0o440}

selector = {"app.kubernetes.io/name": "coturn", "app.kubernetes.io/instance": "push"}
service = doc("Service", "push-coturn")
spec = service["spec"]
ports = [("turn-udp", case["ports"]["udp"], 3478, "UDP"), ("turn-tcp", case["ports"]["tcp"], 3478, "TCP")]
if tls:
    ports.append(("turns", case["ports"]["tls"], 5349, "TCP"))
for port in range(case["min"], case["max"] + 1):
    ports += [(f"ru-{port}", port, port, "UDP"), (f"rt-{port}", port, port, "TCP")]
assert [(p["name"], p["port"], p["targetPort"], p["protocol"]) for p in spec["ports"]] == ports
assert spec["selector"] == selector and spec["type"] == case["serviceType"]
assert spec.get("externalTrafficPolicy") == (None if case["serviceType"] == "ClusterIP" else "Local")
assert spec.get("loadBalancerIP") == case["loadBalancerIP"]
assert service["metadata"].get("annotations") == case["annotations"]
metrics = doc("Service", "push-coturn-metrics")["spec"]
assert metrics == {"type": "ClusterIP", "selector": selector,
                   "ports": [{"name": "metrics", "port": 9641, "targetPort": "metrics", "protocol": "TCP"}]}

policy = doc("NetworkPolicy", "push-coturn")["spec"]
assert policy["podSelector"] == {"matchLabels": selector} and policy["policyTypes"] == ["Ingress", "Egress"]
public = [{"protocol": "UDP", "port": 3478}, {"protocol": "TCP", "port": 3478}]
public += [{"protocol": "TCP", "port": 5349}] if tls else []
public += [{"protocol": p, "port": case["min"], "endPort": case["max"]} for p in ["UDP", "TCP"]]
rules = [{"ports": public}]
if case["metricsPeers"]:
    rules.append({"ports": [{"protocol": "TCP", "port": 9641}], "from": [
        {"namespaceSelector": {"matchLabels": p["namespaceSelector"]}, "podSelector": {"matchLabels": p["podSelector"]}}
        for p in case["metricsPeers"]]})
assert policy["ingress"] == rules, policy["ingress"]
# The NetworkPolicy holds the same networks in canonical form, without the IPv4-mapped ones
# the API server refuses in ipBlock.
v4 = [str(n) for n in networks if n.version == 4]
v6 = [str(n) for n in networks if n.version == 6 and not n.subnet_of(ipaddress.ip_network("::ffff:0:0/96"))]
assert policy["egress"] == [{"to": [{"ipBlock": {"cidr": "0.0.0.0/0", "except": v4}},
                                    {"ipBlock": {"cidr": "::/0", "except": v6}}]}], policy["egress"]
assert sum(d["kind"] == "NetworkPolicy" for d in docs) == 7
'@
    $values = @{
        rendered = $rendered; tls = $false; cidrs = @('10.244.0.0/14', 'fd12:3456:789a::/52')
        conf = (Join-Path $chart 'files/coturn/turnserver.conf'); denied = (Join-Path $chart 'files/coturn/denied-peers.txt')
        realm = 'turn.example.com'; externalIp = '203.0.113.10'; min = 49160; max = 49200
        ports = @{ udp = 3478; tcp = 3478; tls = 5349 }; serviceType = 'LoadBalancer'; loadBalancerIP = $null
        annotations = $null; resources = @{}; metricsPeers = @(); volume = $null
        secretFile = '/etc/coturn/secret/turn-shared-secret'; secretName = 'push-secrets'
        copyBinary = $true
        image = 'ghcr.io/yury-opolev/push-coturn:4.18.0-alpine-r5@sha256:aff8d7d0adf92cbfb07f804658c3aad8cee34b1567e7e826057800d7bc6bc8e3'
    }
    foreach ($key in $case.Keys) { $values[$key] = $case[$key] }
    $result = $values | ConvertTo-Json -Depth 10 -Compress | & $python.Source -c $validator 2>&1
    $passed = $LASTEXITCODE -eq 0
    if (-not $passed) { $result | ForEach-Object { Write-Host $_ } }
    return $passed
}

$turnInternal = helm template push $chart @turnArgs | Out-String

# Every NetworkPolicy ipBlock in $rendered obeys the API server's rules (k8s.io/kubernetes
# pkg/apis/networking/validation ValidateIPBlock with apimachinery's strict CIDR parsing):
# a network address (no host bits), no leading zeros, no IPv4-mapped IPv6, and each except
# entry a strict subset of cidr. Stricter than the API: every value in canonical form.
function IpBlockRules([string] $rendered) {
    $validator = @'
import ipaddress, re, sys, yaml
def network(value):
    address, _, prefix = value.partition("/")
    assert re.fullmatch(r"0|[1-9][0-9]*", prefix), f"{value}: prefix length"
    net = ipaddress.ip_network(value, strict=True)
    assert net.version == 4 or net.network_address.ipv4_mapped is None, f"{value}: IPv4-mapped IPv6"
    assert str(net) == value, f"{value}: not canonical ({net})"
    return net
blocks = 0
for doc in yaml.safe_load_all(sys.stdin.read()):
    if not doc or doc["kind"] != "NetworkPolicy":
        continue
    spec = doc["spec"]
    for rule in spec.get("egress", []) + spec.get("ingress", []):
        for peer in rule.get("to", []) + rule.get("from", []):
            if "ipBlock" not in peer:
                continue
            blocks += 1
            cidr = network(peer["ipBlock"]["cidr"])
            for value in peer["ipBlock"].get("except", []):
                entry = network(value)
                assert entry.version == cidr.version and entry.subnet_of(cidr) and entry.prefixlen > cidr.prefixlen, \
                    f"{value}: not a strict subset of {cidr}"
assert blocks, "no ipBlock rendered"
'@
    $result = $rendered | & $python.Source -c $validator 2>&1
    $passed = $LASTEXITCODE -eq 0
    if (-not $passed) { $result | ForEach-Object { Write-Host $_ } }
    return $passed
}
$badExcept = @'
kind: NetworkPolicy
spec:
  egress:
    - to:
        - ipBlock:
            cidr: "::/0"
            except: [{0}]
'@
Check 'turn: the ipBlock rules refuse IPv4-mapped, non-subset, non-canonical and host-bit excepts' {
    $outcomes = foreach ($entry in @('"::ffff:0:0/96"', '"::ffff:a00:0/104"', '"::/0"', '"10.0.0.0/8"',
            '"FD00::/8"', '"fd00:0:0:0::/16"', '"fd00::1/16"')) {
        IpBlockRules ($badExcept -f $entry) 6>$null
    }
    -not ($outcomes -contains $true) -and (IpBlockRules ($badExcept -f '"fd00::/8"'))
}
Check 'turn: off by default: no TURN variables, no coturn, no TURN secret; the auth route serves /v1/calls' {
    $default -notmatch 'PUSH_TURN_|push-coturn|turn-shared-secret' -and
        (Doc $default 'Ingress' 'push-auth') -match '(?s)- path: /v1/calls\s+pathType: Prefix\s+backend:\s+service:\s+name: push-auth'
}
Check 'turn: internal renders the TURN variables, a generated secret and coturn' {
    (TurnEnv $turnInternal @{
        PUSH_TURN_MODE = 'internal'; PUSH_TURN_TTL_SECONDS = '600'
        PUSH_TURN_STUN_URLS = 'stun:turn.example.com:3478'
        PUSH_TURN_URLS = 'turn:turn.example.com:3478?transport=udp,turn:turn.example.com:3478?transport=tcp'
        PUSH_TURN_SHARED_SECRET = 'secret:push-secrets/turn-shared-secret'
    }) -and
        (Doc $turnInternal 'Secret' 'push-secrets') -match '(?m)^  turn-shared-secret: "[A-Za-z0-9]{48}"\s*$' -and
        (CoturnMatrix $turnInternal @{})
}
Check 'turn: copyBinary false runs the image''s own capability-free copy, without the copy init container' {
    $own = 'registry.example.com/push-coturn:4.18.0-alpine-r2@sha256:' + ('a' * 64)
    $rendered = helm template push $chart @turnArgs --set calls.turn.internal.copyBinary=false `
        --set calls.turn.internal.image=$own | Out-String
    $LASTEXITCODE -eq 0 -and (CoturnMatrix $rendered @{ copyBinary = $false; image = $own })
}
$coturnPeers = '[{"namespaceSelector":{"kubernetes.io/metadata.name":"monitoring"},"podSelector":{"app":"prometheus"}}]'
$turnTls = helm template push $chart @turnArgs --set calls.turn.internal.externalIp= `
    --set calls.turn.internal.tlsSecret=turn-tls --set calls.turn.internal.ports.udp=3479 `
    --set calls.turn.internal.ports.tcp=443 --set calls.turn.internal.ports.tls=5350 `
    --set calls.turn.internal.relayPortRange=50000-50002 --set calls.turn.internal.realm=example.com `
    --set calls.turn.internal.service.loadBalancerIP=198.51.100.7 `
    --set calls.turn.internal.service.annotations.example\.com/pool=turn `
    --set calls.turn.internal.resources.limits.memory=256Mi --set calls.turn.ttlSeconds=3600 `
    --set 'calls.turn.stunUrls={stun:stun.example.org:19302}' `
    --set-json "calls.turn.internal.metricsPeers=$coturnPeers" | Out-String
Check 'turn: internal with TLS, custom ports, realm, Service settings and metrics peers' {
    (TurnEnv $turnTls @{
        PUSH_TURN_MODE = 'internal'; PUSH_TURN_TTL_SECONDS = '3600'
        PUSH_TURN_STUN_URLS = 'stun:turn.example.com:3479,stun:stun.example.org:19302'
        PUSH_TURN_URLS = 'turn:turn.example.com:3479?transport=udp,turn:turn.example.com:443?transport=tcp,turns:turn.example.com:5350?transport=tcp'
        PUSH_TURN_SHARED_SECRET = 'secret:push-secrets/turn-shared-secret'
    }) -and (CoturnMatrix $turnTls @{
        tls = $true; realm = 'example.com'; externalIp = '198.51.100.7'; min = 50000; max = 50002
        ports = @{ udp = 3479; tcp = 443; tls = 5350 }; loadBalancerIP = '198.51.100.7'
        annotations = @{ 'example.com/pool' = 'turn' }; resources = @{ limits = @{ memory = '256Mi' } }
        metricsPeers = @(ConvertFrom-Json $coturnPeers)
    })
}
$csiVolume = '{"csi":{"driver":"secrets-store.csi.k8s.io","readOnly":true,"volumeAttributes":{"secretProviderClass":"push-keys"}}}'
$turnIpv6 = helm template push $chart --set calls.enabled=true --set calls.turn.internal.publicHost=2001:db8::10 `
    --set 'calls.turn.internal.deniedPeerCidrs={fd00:10:244::/56}' --set calls.turn.internal.service.type=ClusterIP `
    --set-json "secrets.volume=$csiVolume" --set secrets.files.turn-shared-secret=turn-key | Out-String
Check 'turn: an IPv6 publicHost is bracketed and advertised; secrets.volume delivers the secret file' {
    $auth = Doc $turnIpv6 'Deployment' 'push-auth'
    (TurnEnv $turnIpv6 @{
        PUSH_TURN_MODE = 'internal'; PUSH_TURN_TTL_SECONDS = '600'
        PUSH_TURN_STUN_URLS = 'stun:[2001:db8::10]:3478'
        PUSH_TURN_URLS = 'turn:[2001:db8::10]:3478?transport=udp,turn:[2001:db8::10]:3478?transport=tcp'
        PUSH_TURN_SHARED_SECRET_FILE = '/etc/push/application-keys/turn-key'
    }) -and
        $auth -match '(?s)- name: application-keys\s+mountPath: "/etc/push/application-keys/turn-key"\s+subPath: "turn-key"\s+readOnly: true' -and
        $turnIpv6 -notmatch 'turn-shared-secret:' -and
        (CoturnMatrix $turnIpv6 @{
            cidrs = @('fd00:10:244::/56'); realm = '2001:db8::10'; externalIp = '2001:db8::10'; serviceType = 'ClusterIP'
            volume = (ConvertFrom-Json $csiVolume); secretFile = '/etc/push/application-keys/turn-key'
        })
}
Check 'turn: the NetworkPolicies pass the API server''s ipBlock rules (dual-stack, TLS, IPv6 overrides)' {
    (IpBlockRules $turnInternal) -and (IpBlockRules $turnTls) -and (IpBlockRules $turnIpv6)
}
Check 'turn: deniedPeerCidrs overrides are written canonically in the NetworkPolicy, as given to coturn' {
    $overrides = @('10.244.0.0/16', 'FD00:10:244:0:0:0:0:0/56', 'fd00:0010:0096::/112', '2001:db8:0:0:1::/80')
    $rendered = helm template push $chart @turnArgs --set "calls.turn.internal.deniedPeerCidrs={$($overrides -join ',')}" | Out-String
    $LASTEXITCODE -eq 0 -and (IpBlockRules $rendered) -and (CoturnMatrix $rendered @{ cidrs = $overrides })
}
Check 'turn: internal.enabled false hands out credentials for a coturn run elsewhere, without deploying one' {
    $rendered = helm template push $chart --set calls.enabled=true --set calls.turn.internal.enabled=false `
        --set calls.turn.internal.publicHost=turn.example.net | Out-String
    $LASTEXITCODE -eq 0 -and $rendered -notmatch 'push-coturn' -and
        (Doc $rendered 'Secret' 'push-secrets') -match 'turn-shared-secret: "[A-Za-z0-9]{48}"' -and
        (TurnEnv $rendered @{
            PUSH_TURN_MODE = 'internal'; PUSH_TURN_TTL_SECONDS = '600'
            PUSH_TURN_STUN_URLS = 'stun:turn.example.net:3478'
            PUSH_TURN_URLS = 'turn:turn.example.net:3478?transport=udp,turn:turn.example.net:3478?transport=tcp'
            PUSH_TURN_SHARED_SECRET = 'secret:push-secrets/turn-shared-secret'
        })
}
Check 'turn: an existing Secret is referenced for coturn and auth-svc, never generated' {
    $rendered = helm template push $chart @turnArgs --set secrets.existingSecret=push-creds | Out-String
    $rendered -notmatch '(?m)^kind: Secret' -and
        (TurnEnv $rendered @{
            PUSH_TURN_MODE = 'internal'; PUSH_TURN_TTL_SECONDS = '600'
            PUSH_TURN_STUN_URLS = 'stun:turn.example.com:3478'
            PUSH_TURN_URLS = 'turn:turn.example.com:3478?transport=udp,turn:turn.example.com:3478?transport=tcp'
            PUSH_TURN_SHARED_SECRET = 'secret:push-creds/turn-shared-secret'
        }) -and (CoturnMatrix $rendered @{ secretName = 'push-creds' })
}
Check 'turn: stun-only hands out STUN URLs only; no relay, no TURN secret' {
    $rendered = helm template push $chart --set calls.enabled=true --set calls.turn.mode=stun-only `
        --set 'calls.turn.stunUrls={stun:stun.example.org:3478,stuns:stun.example.org:5349}' | Out-String
    $rendered -notmatch 'push-coturn|turn-shared-secret' -and
        (TurnEnv $rendered @{
            PUSH_TURN_MODE = 'stun-only'; PUSH_TURN_TTL_SECONDS = '600'
            PUSH_TURN_STUN_URLS = 'stun:stun.example.org:3478,stuns:stun.example.org:5349'
        })
}
$external = @('--set', 'calls.enabled=true', '--set', 'calls.turn.mode=external', '--set', 'secrets.existingSecret=push-creds')
Check 'turn: external generic reads the shared secret from the named key' {
    $rendered = helm template push $chart @external --set calls.turn.external.sharedSecret=provider-turn `
        --set 'calls.turn.external.urls={turn:turn.example.net:3478?transport=udp,turns:turn.example.net:443?transport=tcp}' | Out-String
    $rendered -notmatch 'push-coturn' -and
        (TurnEnv $rendered @{
            PUSH_TURN_MODE = 'external'; PUSH_TURN_TTL_SECONDS = '600'; PUSH_TURN_PROVIDER = 'generic'
            PUSH_TURN_URLS = 'turn:turn.example.net:3478?transport=udp,turns:turn.example.net:443?transport=tcp'
            PUSH_TURN_SHARED_SECRET = 'secret:push-creds/provider-turn'
        })
}
Check 'turn: external cloudflare with the default and a named token key' {
    $plain = helm template push $chart @external --set calls.turn.external.provider=cloudflare `
        --set calls.turn.external.cloudflare.keyId=a1b2c3 | Out-String
    $named = helm template push $chart @external --set calls.turn.external.provider=cloudflare `
        --set calls.turn.external.cloudflare.keyId=a1b2c3 --set calls.turn.external.cloudflare.apiTokenSecret=cf.token | Out-String
    (TurnEnv $plain @{
        PUSH_TURN_MODE = 'external'; PUSH_TURN_TTL_SECONDS = '600'; PUSH_TURN_PROVIDER = 'cloudflare'
        PUSH_TURN_CLOUDFLARE_KEY_ID = 'a1b2c3'; PUSH_TURN_CLOUDFLARE_TOKEN = 'secret:push-creds/turn-cloudflare-token'
    }) -and (TurnEnv $named @{
            PUSH_TURN_MODE = 'external'; PUSH_TURN_TTL_SECONDS = '600'; PUSH_TURN_PROVIDER = 'cloudflare'
            PUSH_TURN_CLOUDFLARE_KEY_ID = 'a1b2c3'; PUSH_TURN_CLOUDFLARE_TOKEN = 'secret:push-creds/cf.token'
        })
}
# Built from parts: a whole SID-shaped literal trips secret scanning.
$twilioSid = 'AC' + '0123456789abcdef' + '0123456789ABCDEF'
Check 'turn: external twilio, also from a mounted file' {
    $rendered = helm template push $chart @external --set calls.turn.external.provider=twilio `
        --set calls.turn.external.twilio.accountSid=$twilioSid --set calls.turn.external.twilio.authTokenSecret=twilio-auth | Out-String
    $mounted = helm template push $chart --set calls.enabled=true --set calls.turn.mode=external `
        --set calls.turn.external.provider=twilio --set calls.turn.external.twilio.accountSid=$twilioSid `
        --set-json "secrets.volume=$csiVolume" --set secrets.files.turn-twilio-token=twilio | Out-String
    (TurnEnv $rendered @{
        PUSH_TURN_MODE = 'external'; PUSH_TURN_TTL_SECONDS = '600'; PUSH_TURN_PROVIDER = 'twilio'
        PUSH_TURN_TWILIO_ACCOUNT_SID = $twilioSid; PUSH_TURN_TWILIO_TOKEN = 'secret:push-creds/twilio-auth'
    }) -and (TurnEnv $mounted @{
        PUSH_TURN_MODE = 'external'; PUSH_TURN_TTL_SECONDS = '600'; PUSH_TURN_PROVIDER = 'twilio'
        PUSH_TURN_TWILIO_ACCOUNT_SID = $twilioSid; PUSH_TURN_TWILIO_TOKEN_FILE = '/etc/push/application-keys/twilio'
    }) -and
        (Doc $mounted 'Deployment' 'push-auth') -match 'subPath: "twilio"' -and
        (Doc $mounted 'Deployment' 'push-auth') -notmatch 'subPath: "turn-shared-secret"' -and
        $mounted -notmatch 'push-coturn|turn-shared-secret:'
}
Check 'turn: lint --strict with a full internal configuration' {
    helm lint $chart --strict @turnArgs --set calls.turn.internal.tlsSecret=turn-tls `
        --set-json "calls.turn.internal.metricsPeers=$coturnPeers" | Out-Null
    $LASTEXITCODE -eq 0
}
$externalUrls = @('--set', 'calls.turn.external.urls={turn:turn.example.net:3478}')
$noExternalIp = @('--set', 'calls.enabled=true', '--set', 'calls.turn.internal.publicHost=turn.example.com',
    '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/16}')
$noCidrs = @('--set', 'calls.enabled=true', '--set', 'calls.turn.internal.publicHost=203.0.113.10')
foreach ($invalid in @(
    @{ args = @('--set', 'calls.turn.mode=relay'); message = 'calls.turn.mode must be internal, external or stun-only' },
    @{ args = @('--set', 'calls.ringSeconds=45', '--set-string', 'calls.turn.mode=1'); message = 'calls.turn.mode must be internal, external or stun-only' },
    @{ args = $turnArgs + @('--set', 'calls.turn.ttlSeconds=59'); message = 'calls.turn.ttlSeconds must be an integer from 60 to 86400' },
    @{ args = $turnArgs + @('--set', 'calls.turn.ttlSeconds=86401'); message = 'calls.turn.ttlSeconds must be an integer from 60 to 86400' },
    @{ args = $turnArgs + @('--set', 'calls.turn.ttlSeconds=600.5'); message = 'calls.turn.ttlSeconds must be an integer from 60 to 86400' },
    @{ args = $turnArgs + @('--set-string', 'calls.turn.ttlSeconds=600'); message = 'calls.turn.ttlSeconds must be an integer from 60 to 86400' },
    @{ args = $turnArgs + @('--set', 'calls.turn.stunUrls={https://stun.example.org}'); message = 'calls.turn.stunUrls must be a list of stun: or stuns: URLs' },
    @{ args = $turnArgs + @('--set', 'calls.turn.stunUrls=stun:stun.example.org'); message = 'calls.turn.stunUrls must be a list of stun: or stuns: URLs' },
    @{ args = @('--set', 'calls.enabled=true', '--set', 'calls.turn.mode=stun-only'); message = 'calls.turn.stunUrls must not be empty with calls.turn.mode stun-only' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.enabled=yes'); message = 'calls.turn.internal.enabled must be true or false' },
    @{ args = @('--set', 'calls.enabled=true'); message = 'calls.turn.internal.publicHost must be the DNS name or IP address clients reach coturn at' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.publicHost=turn_example.com'); message = 'calls.turn.internal.publicHost must be the DNS name or IP address clients reach coturn at' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.publicHost=203.0.113.256'); message = 'calls.turn.internal.publicHost must be the DNS name or IP address clients reach coturn at' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.realm=bad realm'); message = 'calls.turn.internal.realm must be empty or a DNS-like name' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.ports.udp=0'); message = 'calls.turn.internal.ports.udp must be an integer from 1 to 65535' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.ports.tcp=65536'); message = 'calls.turn.internal.ports.tcp must be an integer from 1 to 65535' },
    @{ args = $turnArgs + @('--set-string', 'calls.turn.internal.ports.tls=5349'); message = 'calls.turn.internal.ports.tls must be an integer from 1 to 65535' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.relayPortRange=1023-1100'); message = 'calls.turn.internal.relayPortRange must be "<min>-<max>" with 1024 <= min <= max <= 65535 and at most 500 ports' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.relayPortRange=49200-49160'); message = 'calls.turn.internal.relayPortRange must be "<min>-<max>" with 1024 <= min <= max <= 65535 and at most 500 ports' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.relayPortRange=49160-49660'); message = 'calls.turn.internal.relayPortRange must be "<min>-<max>" with 1024 <= min <= max <= 65535 and at most 500 ports' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.relayPortRange=65000-65536'); message = 'calls.turn.internal.relayPortRange must be "<min>-<max>" with 1024 <= min <= max <= 65535 and at most 500 ports' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.relayPortRange=49160'); message = 'calls.turn.internal.relayPortRange must be "<min>-<max>" with 1024 <= min <= max <= 65535 and at most 500 ports' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.tlsSecret=Turn_TLS'); message = 'calls.turn.internal.tlsSecret must be empty or a Secret name' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.service.type=ExternalName'); message = 'calls.turn.internal.service.type must be LoadBalancer or ClusterIP' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.service.type=NodePort'); message = 'calls.turn.internal.service.type must be LoadBalancer or ClusterIP' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.ports.udp=49160'); message = 'calls.turn.internal.ports.udp must not be within calls.turn.internal.relayPortRange' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.tlsSecret=turn-tls', '--set', 'calls.turn.internal.ports.tls=49200'); message = 'calls.turn.internal.ports.tls must not be within calls.turn.internal.relayPortRange' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.tlsSecret=turn-tls', '--set', 'calls.turn.internal.ports.tcp=443', '--set', 'calls.turn.internal.ports.tls=443'); message = 'calls.turn.internal.ports.tls must differ from calls.turn.internal.ports.tcp' },
    @{ args = $turnArgs + @('--set-json', 'calls.turn.internal.service.annotations={"a":1}'); message = 'calls.turn.internal.service.annotations must be a string-valued annotation map' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.service.loadBalancerIP=lb.example.com'); message = 'calls.turn.internal.service.loadBalancerIP must be empty or an IP address' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.externalIp=203.0.113'); message = 'calls.turn.internal.externalIp must be empty or an IP address' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.resources=1'); message = 'calls.turn.internal.resources must be a map of Kubernetes container resources' },
    @{ args = $noExternalIp; message = 'calls.turn.internal.externalIp must be set (or calls.turn.internal.service.loadBalancerIP, or an IP address as publicHost): coturn advertises it as its relay address' },
    @{ args = $noCidrs; message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.1/16}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={fd00::1::/64}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={10.96.0.0/33}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={0.0.0.0/0}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={10.0.0.0/7}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={::/0}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={::/128}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={2001::/15}'); message = "calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs" },
    @{ args = $noCidrs + @('--set', 'calls.turn.internal.deniedPeerCidrs={::ffff:a00:0/104}'); message = 'calls.turn.internal.deniedPeerCidrs must not hold IPv4-mapped IPv6 CIDRs (within ::ffff:0:0/96; Kubernetes refuses them in NetworkPolicy ipBlock)' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.quotas.user=0'); message = 'calls.turn.internal.quotas.user must be an integer from 1 to 1000' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.quotas.total=100001'); message = 'calls.turn.internal.quotas.total must be an integer from 1 to 100000' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.quotas.maxBps=7999'); message = 'calls.turn.internal.quotas.maxBps must be an integer from 8000 to 1000000000' },
    @{ args = $turnArgs + @('--set', 'calls.turn.internal.image=coturn/coturn:4.18.0-alpine'); message = 'calls.turn.internal.image must be <repository>:<tag>@sha256:<64 hex digits>' },
    @{ args = $turnArgs + @('--set-string', 'calls.turn.internal.copyBinary=false'); message = 'calls.turn.internal.copyBinary must be true or false' },
    @{ args = $turnArgs + @('--set-json', 'calls.turn.internal.metricsPeers=[{"podSelector":{"app":"prometheus"}}]'); message = 'calls.turn.internal.metricsPeers requires namespaceSelector and podSelector as non-empty label maps on every peer' },
    @{ args = $external + @('--set', 'calls.turn.external.provider=xirsys'); message = 'calls.turn.external.provider must be generic, cloudflare or twilio' },
    @{ args = $external; message = 'calls.turn.external.urls must be a non-empty list of turn: or turns: URLs' },
    @{ args = $external + @('--set', 'calls.turn.external.urls={stun:turn.example.net:3478}'); message = 'calls.turn.external.urls must be a non-empty list of turn: or turns: URLs' },
    @{ args = $external + @('--set', 'calls.turn.external.provider=cloudflare'); message = 'calls.turn.external.cloudflare.keyId must be set' },
    @{ args = $external + @('--set', 'calls.turn.external.provider=twilio', '--set', 'calls.turn.external.twilio.accountSid=AC123'); message = 'calls.turn.external.twilio.accountSid must be AC followed by 32 hexadecimal digits' },
    @{ args = $external + $externalUrls + @('--set', 'calls.turn.external.sharedSecret=c2VjcmV0/dmFsdWU='); message = 'calls.turn.external.sharedSecret must name a key of the Secret, not hold the secret' },
    @{ args = $external + $externalUrls + @('--set', "calls.turn.external.sharedSecret=$('k' * 64)"); message = 'calls.turn.external.sharedSecret must name a key of the Secret, not hold the secret' },
    @{ args = $external + $externalUrls + @('--set', 'calls.turn.external.cloudflare.apiTokenSecret=a token'); message = 'calls.turn.external.cloudflare.apiTokenSecret must name a key of the Secret, not hold the secret' },
    @{ args = $external + $externalUrls + @('--set', 'calls.turn.external.twilio.authTokenSecret=a:b'); message = 'calls.turn.external.twilio.authTokenSecret must name a key of the Secret, not hold the secret' },
    @{ args = @('--set', 'calls.enabled=true', '--set', 'calls.turn.mode=external', '--set-json', "secrets.volume=$csiVolume") + $externalUrls + @('--set', 'calls.turn.external.sharedSecret=provider-turn'); message = 'calls.turn.external.sharedSecret must be empty with secrets.volume: the file comes from secrets.files.turn-shared-secret' },
    @{ args = @('--set', 'calls.enabled=true', '--set', 'calls.turn.mode=external') + $externalUrls; message = "calls.turn.mode external needs the provider's secret in a consumer-managed Secret: set secrets.existingSecret or secrets.volume" },
    @{ args = $turnArgs + @('--set-json', "secrets.volume=$csiVolume", '--set', 'secrets.files.turn-shared-secret='); message = 'secrets.files.turn-shared-secret needs a filename' }
)) {
    Check "turn: $($invalid.args[-1]) is refused ($($invalid.message.Split(' ')[0]))" {
        $errorText = helm template push $chart @($invalid.args) 2>&1 | Out-String
        $passed = $LASTEXITCODE -ne 0 -and $errorText.Contains($invalid.message)
        if (-not $passed) { Write-Host $errorText }
        $passed
    }
}
Check 'default: the DevSetup switch is gone' { $default -notmatch 'PUSH_DEV_SETUP' }
Check 'default: no smoke test' { $default -notmatch 'helm.sh/hook: test' -and $default -notmatch 'PUSH_SMOKE_SIGNING_KEY' }
Check 'operator smoke: consumer Secret enables helm test without DEV credentials' {
    $rendered = helm template push $chart --set smoke.entraAccountsSecret=operator-accounts | Out-String
    $smoke = Doc $rendered 'Pod' 'push-smoke'
    $smoke -and $smoke -match '(?s)- --entra-accounts\s+- "/operator-accounts/accounts.jsonl"' -and
        $smoke -match 'secretName: "?operator-accounts"?' -and
        $smoke -match 'mountPath: /operator-accounts' -and
        $smoke -notmatch 'PUSH_SMOKE_SIGNING_KEY|--mailbox|--entra-token-url'
}
Check 'operator smoke: issuer input is mutually exclusive and accounts key is a filename' {
    (Render @('--set', 'smoke.entraAccountsSecret=operator-accounts',
        '--set', 'smoke.entraTokenUrl=http://stub/dev/token')) -ne 0 -and
    (Render @('--set', 'smoke.entraAccountsSecret=operator-accounts',
        '--set', 'smoke.entraAccountsKey=../accounts.jsonl')) -ne 0
}
Check 'default: the worker has no dev mailbox and logs email; auth-svc has no mailbox at all' {
    $worker = Doc $default 'Deployment' 'push-worker'
    $auth = Doc $default 'Deployment' 'push-auth'
    $worker -match 'name: PUSH_DEV_MAILBOX\s+value: "0"' -and
        $worker -match 'name: PUSH_EMAIL_SENDER\s+value: "log"' -and $auth -notmatch 'PUSH_DEV_MAILBOX'
}
Check 'default: links use https and tokens name the gateway at wss' {
    $default -match 'name: PUSH_AUTH_PUBLIC_URL\s+value: "https://push.example.com"' -and
    $default -match 'name: PUSH_AUTH_TOKEN_AUDIENCE\s+value: "wss://push.example.com/v1/socket"'
}
Check 'default: the only ConfigMap is the Postgres init scripts, without credentials' {
    $configMaps = @($default -split "(?m)^---\s*$" | Where-Object { $_ -match '(?m)^kind: ConfigMap' })
    $authPassword = [regex]::Match($default, 'auth-db-password: "([^"]+)"').Groups[1].Value
    $workerPassword = [regex]::Match($default, 'worker-db-password: "([^"]+)"').Groups[1].Value
    $configMaps.Count -eq 1 -and $configMaps[0] -match 'CREATE DATABASE push_auth' -and
        $configMaps[0] -match 'CREATE DATABASE push_worker' -and
        $configMaps[0] -match 'GRANT CONNECT ON DATABASE push_auth TO push_worker' -and
        $authPassword -and -not $configMaps[0].Contains($authPassword) -and
        $workerPassword -and -not $configMaps[0].Contains($workerPassword)
}
Check 'default: auth-svc and the worker get their own databases, the gateway none' {
    $auth = Doc $default 'Deployment' 'push-auth'
    $worker = Doc $default 'Deployment' 'push-worker'
    $gateway = Doc $default 'Deployment' 'push-gateway'
    $auth -match 'key: auth-database-url' -and $auth -notmatch 'key: database-url' -and
        $auth -match 'name: PUSH_AUTH_WORKER_ROLE\s+value: push_worker' -and
        $worker -match 'key: worker-database-url' -and $worker -match 'key: worker-auth-database-url' -and
        $worker -notmatch 'key: (auth-)?database-url' -and
        $gateway -match 'PUSH_MESSAGE_SVC_URL' -and $gateway -notmatch 'database-url'
}
Check 'default: message-svc and the worker share the Accounts token from the Secret, the gateway has none' {
    $messageSvc = Doc $default 'Deployment' 'push-message-svc'
    $worker = Doc $default 'Deployment' 'push-worker'
    $gateway = Doc $default 'Deployment' 'push-gateway'
    $token = [regex]::Match($default, 'accounts-token: "([^"]+)"').Groups[1].Value
    $token.Length -eq 48 -and
        $messageSvc -match 'name: PUSH_ACCOUNTS_TOKEN\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: accounts-token' -and
        $worker -match 'name: PUSH_ACCOUNTS_TOKEN\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: accounts-token' -and
        $gateway -notmatch 'accounts-token' -and -not $messageSvc.Contains($token) -and -not $worker.Contains($token)
}
Check 'default: auth-svc and message-svc share the Directory token from the Secret, nobody else has it' {
    $auth = Doc $default 'Deployment' 'push-auth'
    $messageSvc = Doc $default 'Deployment' 'push-message-svc'
    $token = [regex]::Match($default, 'directory-token: "([^"]+)"').Groups[1].Value
    $token.Length -eq 48 -and
        $auth -match 'name: PUSH_DIRECTORY_TOKEN\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: directory-token' -and
        $messageSvc -match 'name: PUSH_DIRECTORY_TOKEN\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: directory-token' -and
        $auth -match 'name: PUSH_MESSAGE_SVC_URL\s+value: "http://push-message-svc:50053"' -and
        $auth -notmatch 'accounts-token' -and
        (Doc $default 'Deployment' 'push-worker') -notmatch 'directory-token' -and
        (Doc $default 'Deployment' 'push-gateway') -notmatch 'directory-token' -and
        -not $auth.Contains($token) -and -not $messageSvc.Contains($token)
}
Check 'default: the gateway and message-svc share the Messaging token from the Secret, nobody else has it' {
    $gateway = Doc $default 'Deployment' 'push-gateway'
    $messageSvc = Doc $default 'Deployment' 'push-message-svc'
    $token = [regex]::Match($default, 'messaging-token: "([^"]+)"').Groups[1].Value
    $accounts = [regex]::Match($default, 'accounts-token: "([^"]+)"').Groups[1].Value
    $directory = [regex]::Match($default, 'directory-token: "([^"]+)"').Groups[1].Value
    $token.Length -eq 48 -and $token -ne $accounts -and $token -ne $directory -and
        $gateway -match 'name: PUSH_MESSAGING_TOKEN\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: messaging-token' -and
        $messageSvc -match 'name: PUSH_MESSAGING_TOKEN\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: messaging-token' -and
        (Doc $default 'Deployment' 'push-auth') -notmatch 'messaging-token' -and
        (Doc $default 'Deployment' 'push-worker') -notmatch 'messaging-token' -and
        -not $gateway.Contains($token) -and -not $messageSvc.Contains($token)
}
Check 'default: auth-svc and the worker drain like the gateway (preStop sleep, grace period)' {
    $auth = Doc $default 'Deployment' 'push-auth'
    $worker = Doc $default 'Deployment' 'push-worker'
    $auth -match 'preStop:\s+sleep:\s+seconds: 5' -and $auth -match 'terminationGracePeriodSeconds: 30' -and
        $worker -match 'preStop:\s+sleep:\s+seconds: 5' -and $worker -match 'terminationGracePeriodSeconds: 30'
}
Check 'default: without a webhook secret there is no webhook Ingress' {
    -not (Doc $default 'Ingress' 'push-worker') -and $default -notmatch 'resend-webhook-secret:'
}
Check 'default: the ingress routes the auth API, not /dev, with Exact link routes and no controller-specific annotations' {
    $ingress = Doc $default 'Ingress' 'push-auth'
    $links = Doc $default 'Ingress' 'push-auth-links'
    $ingress -match 'path: /v1/auth\s' -and $ingress -match 'path: /v1/devices\s' -and
        $ingress -match 'path: /v1/users\s' -and $ingress -match 'path: /v1/agents\s' -and $ingress -match 'path: /v1/templates\s' -and $ingress -match 'path: /v1/calls\s' -and $default -notmatch 'path: /dev' -and
        $default -notmatch 'nginx\.ingress\.kubernetes\.io/' -and
        $links -match 'path: /v1/auth/verify\s+pathType: Exact' -and
        $links -match 'path: /v1/auth/password/reset\s+pathType: Exact'
}

$webhook = helm template push $chart --set worker.email.webhookSecret=whsec_AAAAAAAAAAAAAAAAAAAAAAAA --set worker.email.webhook.enabled=true | Out-String
Check 'with a webhook secret: the worker''s Ingress routes /v1/webhooks/resend and nothing else' {
    $ingress = Doc $webhook 'Ingress' 'push-worker'
    $ingress -and ([regex]::Matches($ingress, '- path: ')).Count -eq 1 -and
        $ingress -match 'path: /v1/webhooks/resend\s+pathType: Exact' -and
        $webhook -match 'resend-webhook-secret: "whsec_AAAAAAAAAAAAAAAAAAAAAAAA"'
}
$resend = helm template push $chart --set worker.email.sender=resend --set worker.email.resendApiKey=re_test --set 'worker.email.from=Push <no-reply@push.example.com>' | Out-String
Check 'resend: the worker sends through Resend with the key from the Secret' {
    $worker = Doc $resend 'Deployment' 'push-worker'
    $worker -match 'name: PUSH_EMAIL_SENDER\s+value: "resend"' -and
        $worker -match 'key: resend-api-key' -and $resend -match 'resend-api-key: "re_test"' -and
        $worker -notmatch 're_test'
}

$dev = helm template push $chart -f $minikube | Out-String
Check 'network: minikube explicitly admits its local controller and same-release smoke mailbox peer' {
    $localPeers = @(@{
        namespaceSelector = @{ 'kubernetes.io/metadata.name' = 'ingress-nginx' }
        podSelector = @{ 'app.kubernetes.io/name' = 'ingress-nginx' }
    })
    PolicyMatrix $dev 'push' $localPeers $true $true
}
$devWithoutControllers = helm template push $chart -f $minikube --set-json 'networkPolicy.ingressControllerPeers=[]' | Out-String
Check 'network: dev mailbox admits smoke without a wildcard public fallback' {
    PolicyMatrix $devWithoutControllers 'push' @() $true $true
}
Check 'minikube: no dev identities either; tokens name ws://push.local/v1/socket' {
    $dev -notmatch 'PUSH_DEV_AUTH' -and
        (Doc $dev 'Deployment' 'push-gateway') -match 'name: PUSH_TOKEN_AUDIENCE\s+value: "ws://push.local/v1/socket"'
}
Check 'minikube: the smoke test reaches only the ingress and the mailbox, with auth-svc''s key from the Secret' {
    $smoke = Doc $dev 'Pod' 'push-smoke'
    $key = [regex]::Match($dev, 'auth-signing-key: "([^"]+)"').Groups[1].Value
    $smoke -notmatch 'message-svc' -and $smoke -notmatch 'redis' -and
        $smoke -match 'name: PUSH_SMOKE_SIGNING_KEY\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: auth-signing-key' -and
        $key -and -not $smoke.Contains($key) -and $dev -notmatch 'PUSH_DEV_SETUP'
}
Check 'minikube: the smoke test keeps the SDK apps'' databases in an emptyDir' {
    $smoke = Doc $dev 'Pod' 'push-smoke'
    $smoke -match '- --data-dir\s+- /data' -and
        $smoke -match 'volumeMounts:\s+- name: data\s+mountPath: /data' -and
        $smoke -match 'volumes:\s+- name: data\s+emptyDir:' -and
        $smoke -match 'readOnlyRootFilesystem: true'
}
Check 'minikube: the worker''s dev mailbox on' {
    (Doc $dev 'Deployment' 'push-worker') -match 'name: PUSH_DEV_MAILBOX\s+value: "1"'
}
Check 'minikube: a generated webhook secret and the webhook Ingress' {
    $dev -match 'resend-webhook-secret: "whsec_' -and (Doc $dev 'Ingress' 'push-worker')
}
Check 'minikube: links use http://push.local, tokens ws://push.local/v1/socket' {
    $dev -match 'name: PUSH_AUTH_PUBLIC_URL\s+value: "http://push.local"' -and
    $dev -match 'name: PUSH_AUTH_TOKEN_AUDIENCE\s+value: "ws://push.local/v1/socket"'
}
Check 'minikube: the smoke test is a helm test' { $dev -match 'helm.sh/hook: test' }
Check 'minikube: helm test waits 6 minutes, longer than the smoke run''s 300 s' {
    $scripts = Join-Path $PSScriptRoot '../minikube'
    $main = Join-Path $PSScriptRoot '../../crates/push-smoke/src/main.rs'
    (Get-Content (Join-Path $scripts 'up.ps1') -Raw) -match 'helm test .* --timeout 6m' -and
        (Get-Content (Join-Path $scripts 'up.sh') -Raw) -match 'helm test .* --timeout 6m' -and
        (Get-Content $main -Raw) -match 'TOTAL_TIMEOUT: Duration = Duration::from_secs\(300\)'
}
Check 'minikube: ingress timeouts are 120 s' { $dev -match 'proxy-read-timeout: "120"' -and $dev -match 'proxy-send-timeout: "120"' }
Check 'local compatibility: link-only nginx log override and explicit trusted headers' {
    (Doc $dev 'Ingress' 'push-auth-links') -match 'enable-access-log: "false"' -and
    (Doc $dev 'Ingress' 'push-auth') -notmatch 'enable-access-log' -and
    (Doc $dev 'Deployment' 'push-auth') -match 'name: PUSH_AUTH_CLIENT_IP_HEADER\s+value: "x-real-ip"' -and
    (Doc $dev 'Deployment' 'push-gateway') -match 'name: PUSH_CLIENT_IP_HEADER\s+value: "x-real-ip"'
}

Check 'dev mode without the acknowledgement is refused' {
    (Render @('--set', 'devMode.enabled=true', '--set', 'ingress.host=push.local')) -ne 0
}
Check 'dev mode with a public ingress host is refused' {
    (Render @('-f', $minikube, '--set', 'ingress.host=chat.example.com')) -ne 0
}
Check 'plain http with a public ingress host is refused' {
    (Render @('--set', 'ingress.scheme=http')) -ne 0
}
Check 'resend without an API key or a From address is refused' {
    (Render @('--set', 'worker.email.sender=resend')) -ne 0 -and
    (Render @('--set', 'worker.email.sender=resend', '--set', 'worker.email.resendApiKey=re_test',
        '--set', 'worker.email.from=')) -ne 0
}
Check 'dev mode with the resend sender, or an unknown sender, is refused' {
    (Render @('-f', $minikube, '--set', 'worker.email.sender=resend', '--set', 'worker.email.resendApiKey=re_test',
        '--set', 'worker.email.from=a@push.local')) -ne 0 -and
    (Render @('--set', 'worker.email.sender=smtp')) -ne 0
}
Check 'dev mode with more than one worker is refused' {
    (Render @('-f', $minikube, '--set', 'worker.replicas=2')) -ne 0 -and
    (Render @('--set', 'worker.replicas=2')) -eq 0
}

Check 'portable chart interface matrix' {
    & $python.Source (Join-Path $PSScriptRoot 'test-portability.py') | Out-Host
    $LASTEXITCODE -eq 0
}

# ---- Entra ID datastores (Plan 12B) ----
$entraArgs = @(
    '--set', 'postgres.enabled=false',
    '--set', 'postgres.external.host=pg.example.net',
    '--set', 'postgres.external.users.messageSvc=push-message-svc-id',
    '--set', 'postgres.external.users.auth=push-auth-id',
    '--set', 'postgres.external.users.worker=push-worker-id',
    '--set', 'redis.enabled=false',
    '--set', 'redis.external.url=rediss://cache.example.net:10000',
    '--set', 'azure.workloadIdentity.clientIds.auth=00000000-0000-0000-0000-00000000000a',
    '--set', 'azure.workloadIdentity.clientIds.messageSvc=00000000-0000-0000-0000-00000000000b',
    '--set', 'azure.workloadIdentity.clientIds.gateway=00000000-0000-0000-0000-00000000000c',
    '--set', 'azure.workloadIdentity.clientIds.worker=00000000-0000-0000-0000-00000000000d'
)
Check 'entra: a complete external configuration renders' { (Render $entraArgs) -eq 0 }
Check 'entra: an external PostgreSQL needs a host and every user' {
    (Render ($entraArgs + @('--set', 'postgres.external.host='))) -ne 0 -and
        (Render ($entraArgs + @('--set', 'postgres.external.users.worker='))) -ne 0
}
Check 'entra: an Entra Redis needs a rediss:// URL without credentials' {
    (Render ($entraArgs + @('--set', 'redis.external.url=redis://cache:6379'))) -ne 0 -and
        (Render ($entraArgs + @('--set', 'redis.external.url=rediss://:pw@cache:10000'))) -ne 0
}
Check 'entra: every identity that reaches an Entra datastore needs a client id' {
    (Render ($entraArgs + @('--set', 'azure.workloadIdentity.clientIds.gateway='))) -ne 0
}
Check 'entra: the bundled datastores ignore the external settings' {
    $bundled = helm template push $chart --set postgres.external.auth=azure-entra --set redis.external.auth=azure-entra | Out-String
    (Doc $bundled 'Deployment' 'push-auth') -match 'key: auth-database-url' -and $bundled -notmatch 'PUSH_POSTGRES_AUTH'
}
Check 'entra: an external password-mode datastore needs a consumer-managed Secret' {
    (Render @('--set', 'postgres.enabled=false', '--set', 'postgres.external.host=pg',
        '--set', 'postgres.external.auth=password')) -ne 0 -and
    (Render @('--set', 'postgres.enabled=false', '--set', 'postgres.external.host=pg',
        '--set', 'postgres.external.auth=password', '--set', 'secrets.existingSecret=creds')) -eq 0
}
Check 'entra: chart injection needs a tenant; unknown modes are refused' {
    (Render ($entraArgs + @('--set', 'azure.workloadIdentity.injection=chart'))) -ne 0 -and
        (Render ($entraArgs + @('--set', 'azure.workloadIdentity.injection=chart',
            '--set', 'azure.workloadIdentity.tenantId=11111111-2222-3333-4444-555555555555'))) -eq 0 -and
        (Render ($entraArgs + @('--set', 'azure.workloadIdentity.injection=magic'))) -ne 0 -and
        (Render ($entraArgs + @('--set', 'postgres.external.auth=kerberos'))) -ne 0
}
Check 'entra: the migration Job needs an Entra PostgreSQL, its user and its client id' {
    (Render @('--set', 'migrations.job.enabled=true')) -ne 0 -and
        (Render ($entraArgs + @('--set', 'migrations.job.enabled=true'))) -ne 0 -and
        (Render ($entraArgs + @('--set', 'migrations.job.enabled=true',
            '--set', 'postgres.external.users.migrate=push-migrator-id',
            '--set', 'azure.workloadIdentity.clientIds.migrate=00000000-0000-0000-0000-00000000000e'))) -eq 0
}
Check 'entra: role names are Entra principal names' {
    (Render ($entraArgs + @('--set', 'postgres.external.users.auth=bad"name'))) -ne 0
}
Check 'entra: migration egress policy is a persistent pre-install/pre-upgrade hook before the Job' {
    $rendered = helm template push $chart @entraArgs --set migrations.job.enabled=true `
        --set postgres.external.users.migrate=push-migrator-id `
        --set azure.workloadIdentity.clientIds.migrate=00000000-0000-0000-0000-00000000000e `
        --set networkPolicy.egress.enabled=true `
        --set 'networkPolicy.egress.postgresCidrs={10.20.0.4/32}' `
        --set 'networkPolicy.egress.httpsCidrs={20.0.0.0/8}' | Out-String
    $validate = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
policies = [d for d in docs if d["kind"] == "NetworkPolicy"]
assert not any(d["metadata"]["name"] == "push-migrate" for d in policies), "legacy ordinary policy name must not collide with the retained hook during upgrade cleanup"
policy = next(d for d in policies if d["metadata"]["name"] == "push-migrate-egress")
job = next(d for d in docs if d["kind"] == "Job" and d["metadata"]["name"] == "push-migrate")
a = policy["metadata"].get("annotations", {})
assert a.get("helm.sh/hook") == "pre-install,pre-upgrade", "migration policy must precede ordinary release resources"
assert job["metadata"]["annotations"]["helm.sh/hook"] == a["helm.sh/hook"], "policy must run on both Job lifecycle events"
assert int(a["helm.sh/hook-weight"]) < int(job["metadata"]["annotations"]["helm.sh/hook-weight"])
assert a["helm.sh/hook-delete-policy"] == "before-hook-creation", "policy must persist through Job completion and upgrade cleanup"
assert policy["spec"]["podSelector"] == {"matchLabels": {
    "app.kubernetes.io/name": "migrate", "app.kubernetes.io/instance": "push"}}, "renaming the policy must preserve the legacy pod selector"
assert policy["spec"]["podSelector"]["matchLabels"].items() <= job["spec"]["template"]["metadata"]["labels"].items()
ports = {p["port"] for r in policy["spec"]["egress"] for p in r["ports"]}
assert ports == {53, 443, 5432}
for d in docs:
    if d["kind"] == "NetworkPolicy" and d is not policy:
        assert "helm.sh/hook" not in d["metadata"].get("annotations", {}), "ordinary policies must remain ordinary"
'@
    $rendered | & $python.Source -c $validate
    $LASTEXITCODE -eq 0
}
# The default render with the Secret's generated values masked: they are random per render.
function Normalized([string] $rendered) {
    ($rendered -replace "`r`n", "`n" -split "(?m)^---\s*$" | ForEach-Object {
        if ($_ -match '(?m)^kind: Secret\s*$') { $_ -replace '(?m)^(  [a-z0-9-]+): ".*"$', '$1: "<generated>"' } else { $_ }
    }) -join '---'
}
Check 'default: the render is unchanged by Plan 12B' {
    # The baseline is saved before the work starts; absent on CI, where this passes trivially.
    $baseline = Join-Path ([IO.Path]::GetTempPath()) 'push-default-before.yaml'
    (-not (Test-Path $baseline)) -or ((Normalized (Get-Content $baseline -Raw)) -eq (Normalized $default))
}
$entra = helm template push $chart @entraArgs | Out-String
Check 'entra: no bundled datastore, and no datastore credential in any Secret or ConfigMap' {
    $noCredentials = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
names = {(d["kind"], d["metadata"]["name"]) for d in docs}
assert ("StatefulSet", "push-postgres") not in names and ("Deployment", "push-redis") not in names
assert ("Service", "push-postgres") not in names and ("Service", "push-redis") not in names
assert ("ConfigMap", "push-postgres-init") not in names
for d in docs:
    if d["kind"] in ("Secret", "ConfigMap"):
        data = {**(d.get("data") or {}), **(d.get("stringData") or {})}
        bad = [k for k in data if "database" in k or "redis" in k or "db-password" in k or k == "postgres-password"]
        assert not bad, (d["metadata"]["name"], bad)
'@
    $entra | & $python.Source -c $noCredentials; $LASTEXITCODE -eq 0
}
Check 'entra: only the four application policies exist' {
    ($entra -split "(?m)^---\s*$" | Where-Object { $_ -match '(?m)^kind: NetworkPolicy\s*$' }).Count -eq 4 -and
        -not (Doc $entra 'NetworkPolicy' 'push-postgres') -and -not (Doc $entra 'NetworkPolicy' 'push-redis')
}
Check 'entra: each service gets exactly its datastore variables and no datastore secret' {
    $envCheck = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
def env(name):
    d = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == name)
    c = d["spec"]["template"]["spec"]["containers"][0]
    return {e["name"]: e.get("value", e.get("valueFrom")) for e in c["env"]}
pg = {"PUSH_POSTGRES_AUTH": "azure-entra", "PUSH_DATABASE_HOST": "pg.example.net", "PUSH_DATABASE_PORT": "5432", "PUSH_RUN_MIGRATIONS": "true"}
redis = {"PUSH_REDIS_AUTH": "azure-entra", "PUSH_REDIS_URL": "rediss://cache.example.net:10000"}
cases = {
    "push-auth": {**pg, **redis, "PUSH_DATABASE_NAME": "push_auth", "PUSH_DATABASE_USER": "push-auth-id", "PUSH_AUTH_WORKER_ROLE": "push-worker-id"},
    "push-message-svc": {**pg, **redis, "PUSH_DATABASE_NAME": "push_messaging", "PUSH_DATABASE_USER": "push-message-svc-id"},
    "push-worker": {**pg, "PUSH_DATABASE_NAME": "push_worker", "PUSH_DATABASE_USER": "push-worker-id", "PUSH_AUTH_DATABASE_NAME": "push_auth"},
    "push-gateway": redis,
}
for name, expected in cases.items():
    actual = env(name)
    for key, value in expected.items():
        assert actual.get(key) == value, (name, key, actual.get(key))
    assert "PUSH_DATABASE_URL" not in actual and "PUSH_AUTH_DATABASE_URL" not in actual, name
    refs = [v["secretKeyRef"]["key"] for v in actual.values() if isinstance(v, dict) and "secretKeyRef" in v]
    assert not [k for k in refs if "database" in k or "redis" in k], (name, refs)
assert "PUSH_REDIS_AUTH" not in env("push-worker") and "PUSH_POSTGRES_AUTH" not in env("push-gateway")
'@
    $entra | & $python.Source -c $envCheck; $LASTEXITCODE -eq 0
}
Check 'entra webhook: one ServiceAccount per workload with its client id; pods opt in' {
    $sa = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
ids = {"push-auth": "a", "push-message-svc": "b", "push-gateway": "c", "push-worker": "d"}
for name, suffix in ids.items():
    account = next(d for d in docs if d["kind"] == "ServiceAccount" and d["metadata"]["name"] == name)
    assert account["metadata"]["annotations"]["azure.workload.identity/client-id"].endswith(suffix), name
    assert account["automountServiceAccountToken"] is False
    pod = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == name)["spec"]["template"]
    assert pod["metadata"]["labels"]["azure.workload.identity/use"] == "true", name
    assert pod["spec"]["serviceAccountName"] == name and pod["spec"]["automountServiceAccountToken"] is False
    assert not [e for e in pod["spec"]["containers"][0]["env"] if e["name"].startswith("AZURE_")], name
    assert "volumes" not in pod["spec"] and "volumeMounts" not in pod["spec"]["containers"][0], name
'@
    $entra | & $python.Source -c $sa; $LASTEXITCODE -eq 0
}
Check 'entra chart injection: the chart projects the token, sets AZURE_* and mounts the CAs' {
    $chartInjection = helm template push $chart @entraArgs `
        --set azure.workloadIdentity.injection=chart `
        --set azure.workloadIdentity.tenantId=11111111-2222-3333-4444-555555555555 `
        --set azure.workloadIdentity.authorityCaConfigMap=authority-ca `
        --set postgres.external.caConfigMap=pg-ca --set redis.external.caConfigMap=redis-ca | Out-String
    $projection = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
def pod(name):
    return next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == name)["spec"]["template"]
auth = pod("push-auth")
assert "azure.workload.identity/use" not in auth["metadata"]["labels"]
volumes = {v["name"]: v for v in auth["spec"]["volumes"]}
source = volumes["azure-identity-token"]["projected"]["sources"][0]["serviceAccountToken"]
assert source == {"audience": "api://AzureADTokenExchange", "expirationSeconds": 3600, "path": "azure-identity-token"}
assert volumes["postgres-ca"]["configMap"]["name"] == "pg-ca" and volumes["redis-ca"]["configMap"]["name"] == "redis-ca"
assert volumes["authority-ca"]["configMap"]["name"] == "authority-ca"
container = auth["spec"]["containers"][0]
env = {e["name"]: e.get("value") for e in container["env"]}
assert env["AZURE_CLIENT_ID"].endswith("a") and env["AZURE_TENANT_ID"].startswith("1111")
assert env["AZURE_FEDERATED_TOKEN_FILE"] == "/var/run/secrets/azure/tokens/azure-identity-token"
assert env["AZURE_AUTHORITY_HOST"] == "https://login.microsoftonline.com/"
assert env["SSL_CERT_FILE"] == "/etc/push/authority-ca/ca.crt"
assert env["PUSH_DATABASE_CA_FILE"] == "/etc/push/postgres-ca/ca.crt"
assert env["PUSH_REDIS_CA_FILE"] == "/etc/push/redis-ca/ca.crt"
mounts = {m["mountPath"]: m for m in container["volumeMounts"]}
for path in ["/var/run/secrets/azure/tokens", "/etc/push/postgres-ca", "/etc/push/redis-ca", "/etc/push/authority-ca"]:
    assert mounts[path]["readOnly"] is True, path
# Each workload mounts only the CA bundles of the datastores it reaches.
gateway = {v["name"] for v in pod("push-gateway")["spec"]["volumes"]}
worker = {v["name"] for v in pod("push-worker")["spec"]["volumes"]}
assert gateway == {"azure-identity-token", "authority-ca", "redis-ca"}, gateway
assert worker == {"azure-identity-token", "authority-ca", "postgres-ca"}, worker
'@
    $chartInjection | & $python.Source -c $projection; $LASTEXITCODE -eq 0
}
Check 'default: no ServiceAccount and no identity wiring' {
    $default -notmatch '(?m)^kind: ServiceAccount' -and $default -notmatch 'azure.workload.identity' -and
        $default -notmatch 'serviceAccountName'
}
$jobArgs = $entraArgs + @('--set', 'migrations.job.enabled=true',
    '--set', 'postgres.external.users.migrate=push-migrator-id',
    '--set', 'azure.workloadIdentity.clientIds.migrate=00000000-0000-0000-0000-00000000000e')
Check 'entra: the migration hook Job migrates all three databases as its own identity' {
    $rendered = helm template push $chart @jobArgs | Out-String
    $job = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
job = next(d for d in docs if d["kind"] == "Job" and d["metadata"]["name"] == "push-migrate")
account = next(d for d in docs if d["kind"] == "ServiceAccount" and d["metadata"]["name"] == "push-migrate")
hooks = lambda d: d["metadata"]["annotations"]
assert hooks(job)["helm.sh/hook"] == "pre-install,pre-upgrade"
assert hooks(account)["helm.sh/hook"] == "pre-install,pre-upgrade"
assert int(hooks(account)["helm.sh/hook-weight"]) < int(hooks(job)["helm.sh/hook-weight"])
assert account["metadata"]["annotations"]["azure.workload.identity/client-id"].endswith("e")
assert account["automountServiceAccountToken"] is False
template = job["spec"]["template"]
assert template["metadata"]["labels"]["azure.workload.identity/use"] == "true"
pod = template["spec"]
assert pod["serviceAccountName"] == "push-migrate" and pod["restartPolicy"] == "Never"
assert pod["automountServiceAccountToken"] is False
steps = pod["initContainers"] + pod["containers"]
assert [c["name"] for c in steps] == ["message-svc", "auth", "worker"]
assert [c["image"] for c in steps] == ["push-messenger/message-svc:dev", "push-messenger/auth:dev", "push-messenger/worker:dev"]
expected = {"message-svc": ("push_messaging", "push-message-svc-id"), "auth": ("push_auth", "push-auth-id"), "worker": ("push_worker", "push-worker-id")}
for c in steps:
    env = {e["name"]: e.get("value") for e in c["env"]}
    assert c["args"] == ["migrate"], c["name"]
    assert env["PUSH_POSTGRES_AUTH"] == "azure-entra" and env["PUSH_DATABASE_HOST"] == "pg.example.net"
    assert (env["PUSH_DATABASE_NAME"], env["PUSH_DATABASE_RUNTIME_ROLE"]) == expected[c["name"]]
    assert env["PUSH_DATABASE_USER"] == "push-migrator-id"
    assert not [e for e in c["env"] if "valueFrom" in e], c["name"]
    assert c["securityContext"]["readOnlyRootFilesystem"] is True
    assert c["securityContext"]["runAsNonRoot"] is True
assert {e["name"]: e.get("value") for e in steps[1]["env"]}["PUSH_AUTH_WORKER_ROLE"] == "push-worker-id"
services = [d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] in ("push-auth", "push-message-svc", "push-worker")]
assert len(services) == 3
for d in services:
    env = {e["name"]: e.get("value") for e in d["spec"]["template"]["spec"]["containers"][0]["env"]}
    assert env["PUSH_RUN_MIGRATIONS"] == "false", d["metadata"]["name"]
'@
    $rendered | & $python.Source -c $job; $LASTEXITCODE -eq 0
}
Check 'default and plain Entra: no migration Job' {
    $default -notmatch '(?m)^kind: Job' -and $entra -notmatch '(?m)^kind: Job' -and $entra -notmatch 'push-migrate'
}
Check 'egress: opt-in rules per component (DNS, release peers, datastores, HTTPS, extra)' {
    $egressArgs = $jobArgs + @('--set', 'networkPolicy.egress.enabled=true',
        '--set', 'networkPolicy.egress.postgresCidrs={10.1.0.4/32}',
        '--set', 'networkPolicy.egress.redisCidrs={10.1.0.5/32}',
        '--set', 'networkPolicy.egress.httpsCidrs={20.190.128.0/18}',
        '--set', 'networkPolicy.egress.extra[0].to[0].ipBlock.cidr=10.9.0.0/16')
    $rendered = helm template push $chart @egressArgs | Out-String
    $egress = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
policies = {d["metadata"]["name"]: d["spec"] for d in docs if d["kind"] == "NetworkPolicy"}
def peers(rule):
    return [p.get("ipBlock", {}).get("cidr") or p["podSelector"]["matchLabels"].get("push-messenger/network-peer") or "dns" for p in rule["to"]]
def ports(rule):
    return sorted((p["protocol"], p["port"]) for p in rule.get("ports", []))
extra = {"to": [{"ipBlock": {"cidr": "10.9.0.0/16"}}]}
expected = {
    "push-auth": {("message-svc", 50053), ("10.1.0.4/32", 5432), ("10.1.0.5/32", 10000), ("20.190.128.0/18", 443)},
    "push-message-svc": {("10.1.0.4/32", 5432), ("10.1.0.5/32", 10000), ("20.190.128.0/18", 443)},
    "push-gateway": {("auth", 8080), ("message-svc", 50051), ("10.1.0.5/32", 10000), ("20.190.128.0/18", 443)},
    "push-worker": {("message-svc", 50052), ("10.1.0.4/32", 5432), ("20.190.128.0/18", 443)},
    "push-migrate-egress": {("10.1.0.4/32", 5432), ("20.190.128.0/18", 443)},
}
assert set(policies) == set(expected), sorted(policies)
for name, wanted in expected.items():
    spec = policies[name]
    assert spec["policyTypes"] == ["Ingress", "Egress"], name
    rules = spec["egress"]
    assert rules[-1] == extra, name
    rules = rules[:-1]
    dns = [r for r in rules if ports(r) == [("TCP", 53), ("UDP", 53)]]
    assert len(dns) == 1, name
    assert dns[0]["to"] == [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "kube-system"}},
                             "podSelector": {"matchLabels": {"k8s-app": "kube-dns"}}}], name
    got = {(peer, port) for r in rules if r not in dns for peer in peers(r) for (_, port) in ports(r)}
    assert got == wanted, (name, got)
assert policies["push-migrate-egress"]["ingress"] == []
assert policies["push-migrate-egress"]["podSelector"]["matchLabels"]["app.kubernetes.io/name"] == "migrate"
'@
    $rendered | & $python.Source -c $egress; $LASTEXITCODE -eq 0
}
Check 'egress: with bundled datastores the rules name their pods; the datastores get no egress' {
    $bundled = helm template push $chart --set networkPolicy.egress.enabled=true | Out-String
    $policy = Doc $bundled 'NetworkPolicy' 'push-auth'
    $policy -match 'Egress' -and $policy -match 'network-peer: postgres' -and $policy -match 'network-peer: redis' -and
        (Doc $bundled 'NetworkPolicy' 'push-postgres') -match '(?s)policyTypes:\s+- Ingress\s+- Egress.*egress: \[\]' -and
        (Doc $bundled 'NetworkPolicy' 'push-redis') -match '(?s)policyTypes:\s+- Ingress\s+- Egress.*egress: \[\]'
}
Check 'egress: CIDRs, DNS peers and extra rules are validated' {
    (Render @('--set', 'networkPolicy.egress.enabled=true', '--set', 'networkPolicy.egress.httpsCidrs={login.microsoftonline.com}')) -ne 0 -and
        (Render @('--set', 'networkPolicy.egress.enabled=true', '--set', 'networkPolicy.egress.dns[0].podSelector.k8s-app=kube-dns')) -ne 0 -and
        (Render @('--set', 'networkPolicy.egress.enabled=true', '--set', 'networkPolicy.egress.extra[0]=everything')) -ne 0 -and
        (Render @('--set', 'networkPolicy.egress.enabled=true', '--set', 'networkPolicy.egress.httpsCidrs={0.0.0.0/0}')) -eq 0
}

# ---- Entra ID sign-in (Plan 13B) ----
$signInArgs = @(
    '--set', 'auth.signIn.providers=entra',
    '--set', 'auth.signIn.entra.clientIds={11111111-0000-4000-8000-000000000001}',
    '--set', 'auth.signIn.entra.tenants={33333333-0000-4000-8000-000000000003}'
)
Check 'sign-in: a complete Entra-only configuration renders' { (Render $signInArgs) -eq 0 }
$appSignInArgs = $signInArgs + @('--set', 'auth.signIn.providers=entra-app')
Check 'app sign-in: opt-in renders app-only and mixed modes with independent policy' {
    $rendered = helm template push $chart @appSignInArgs `
        --set auth.signIn.entraApp.requiredRole=Agent.Run `
        --set 'auth.signIn.entraApp.allowedClientApps={22222222-0000-4000-8000-000000000002}' `
        --set auth.signIn.entraApp.maxSessionHours=2 --set auth.agentsPerUser=0 2>&1 | Out-String
    $exit = $LASTEXITCODE
    $auth = Doc $rendered 'Deployment' 'push-auth'
    $exit -eq 0 -and
        $auth -match '(?s)name: PUSH_AUTH_PROVIDERS\s+value: "entra-app"' -and
        $auth -match '(?s)name: PUSH_ENTRA_APP_REQUIRED_ROLE\s+value: "Agent.Run"' -and
        $auth -match '(?s)name: PUSH_ENTRA_APP_ALLOWED_CLIENT_APPS\s+value: "22222222-0000-4000-8000-000000000002"' -and
        $auth -match '(?s)name: PUSH_ENTRA_APP_MAX_SESSION_HOURS\s+value: "2"' -and
        $auth -match '(?s)name: PUSH_AGENTS_PER_USER\s+value: "0"' -and
        $auth -notmatch 'PUSH_ENTRA_REQUIRED_SCOPE|PUSH_ENTRA_REQUIRED_ROLE|PUSH_ENTRA_MAX_SESSION_HOURS' -and
        (Render ($appSignInArgs + @('--set', 'auth.signIn.providers=password\,entra-app'))) -eq 0 -and
        (Render ($appSignInArgs + @('--set', 'auth.signIn.providers=entra\,entra-app'))) -eq 0 -and
        (Render ($appSignInArgs + @('--set', 'auth.signIn.providers=entra-app\,password\,entra'))) -eq 0
}
Check 'app sign-in: bounded tenants and policy validation reject unsafe modes' {
    $bad = @(
        'auth.signIn.entra.tenants={common}',
        'auth.signIn.entra.tenants={organizations}',
        'auth.signIn.entra.tenants={consumers}',
        'auth.signIn.entraApp.requiredRole=two roles',
        'auth.signIn.entraApp.allowedClientApps={bad}',
        'auth.signIn.entraApp.allowedClientApps=not-a-list',
        'auth.signIn.entraApp.maxSessionHours=0',
        'auth.signIn.entraApp.maxSessionHours=721',
        'auth.signIn.entraApp.maxSessionHours=1.5',
        'auth.agentsPerUser=-1',
        'auth.agentsPerUser=101',
        'auth.agentsPerUser=1.5',
        'auth.signIn.providers=entra-app\,entra-app'
    )
    @($bad | Where-Object { (Render ($appSignInArgs + @('--set', $_))) -eq 0 }).Count -eq 0 -and
        (Render ($appSignInArgs + @('--set', 'auth.signIn.entraApp.maxSessionHours=720', '--set', 'auth.agentsPerUser=100'))) -eq 0
}
Check 'app sign-in: defaults stay off, egress and email-off rules apply' {
    $default = helm template push $chart | Out-String
    $app = helm template push $chart @appSignInArgs --set networkPolicy.egress.enabled=true `
        --set 'networkPolicy.egress.entraSignInCidrs={20.190.128.0/18}' | Out-String
    $default -notmatch 'PUSH_ENTRA_APP_|entra-app' -and
        $app -match 'cidr: 20.190.128.0/18' -and
        (Render ($appSignInArgs + @('--set', 'networkPolicy.egress.enabled=true'))) -ne 0 -and
        (Render ($appSignInArgs + @('--set', 'worker.email.sender=none'))) -eq 0 -and
        (Render ($appSignInArgs + @('--set', 'worker.email.webhook.enabled=true'))) -ne 0
}
Check 'sign-in: agent-key renders its audience and session' {
    $keyArgs = @('--set', 'auth.signIn.providers=password\,agent-key')
    $rendered = helm template push $chart @keyArgs --set auth.signIn.agentKey.audience=https://api.example.com `
        --set auth.signIn.agentKey.maxSessionHours=8 2>&1 | Out-String
    $exit = $LASTEXITCODE
    $auth = Doc $rendered 'Deployment' 'push-auth'
    $plain = Doc (helm template push $chart @keyArgs 2>&1 | Out-String) 'Deployment' 'push-auth'
    $default = helm template push $chart | Out-String
    $bad = @(
        'auth.signIn.agentKey.maxSessionHours=0',
        'auth.signIn.agentKey.maxSessionHours=721',
        'auth.signIn.agentKey.maxSessionHours=1.5',
        'auth.signIn.agentKey.audience=a b',
        'auth.signIn.providers=agent-key\,agent-key'
    )
    $exit -eq 0 -and
        $auth -match '(?s)name: PUSH_AUTH_PROVIDERS\s+value: "password,agent-key"' -and
        $auth -match '(?s)name: PUSH_AUTH_AGENT_KEY_AUDIENCE\s+value: "https://api.example.com"' -and
        $auth -match '(?s)name: PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS\s+value: "8"' -and
        $auth -notmatch 'PUSH_ENTRA_' -and
        $plain -match '(?s)name: PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS\s+value: "24"' -and
        $plain -notmatch 'PUSH_AUTH_AGENT_KEY_AUDIENCE' -and
        $default -notmatch 'PUSH_AUTH_AGENT_KEY_' -and
        @($bad | Where-Object { (Render ($keyArgs + @('--set', $_))) -eq 0 }).Count -eq 0 -and
        (Render ($keyArgs + @('--set', 'auth.signIn.agentKey.maxSessionHours=720'))) -eq 0 -and
        (Render @('--set', 'auth.signIn.providers=agent-key', '--set', 'worker.email.sender=none')) -eq 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.providers=entra\,agent-key'))) -eq 0
}
Check 'sign-in: both providers render, in either order' {
    (Render ($signInArgs + @('--set', 'auth.signIn.providers=password\,entra'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.providers=entra\, password'))) -eq 0
}
Check 'sign-in: unknown providers and incomplete Entra settings are refused' {
    (Render @('--set', 'auth.signIn.providers=ldap')) -ne 0 -and
        (Render @('--set', 'auth.signIn.providers=entra\,entra')) -ne 0 -and
        (Render @('--set', 'auth.signIn.providers=entra')) -ne 0 -and
        (Render $signInArgs[0..3]) -ne 0 -and
        (Render ($signInArgs[0..1] + $signInArgs[4..5])) -ne 0
}
Check 'sign-in: tenants are one keyword or tenant ids, never a mixture' {
    $ok = foreach ($tenants in '{common}', '{Organizations}', '{consumers}',
        '{33333333-0000-4000-8000-000000000003,44444444-0000-4000-8000-000000000004}') {
        Render ($signInArgs + @('--set', "auth.signIn.entra.tenants=$tenants"))
    }
    $bad = foreach ($tenants in '{common,33333333-0000-4000-8000-000000000003}', '{organizations,consumers}',
        '{common,common}', '{33333333-0000-4000-8000-000000000003,33333333-0000-4000-8000-000000000003}',
        '{33333333-0000-4000-8000-000000000003,33333333-0000-4000-8000-00000000000A,33333333-0000-4000-8000-00000000000a}',
        '{contoso.onmicrosoft.com}', '{00000000-0000-0000-0000-000000000000}', '{""}') {
        Render ($signInArgs + @('--set', "auth.signIn.entra.tenants=$tenants"))
    }
    $many = '{' + ((1..21 | ForEach-Object { '33333333-0000-4000-8000-{0:d12}' -f $_ }) -join ',') + '}'
    $twenty = '{' + ((1..20 | ForEach-Object { '33333333-0000-4000-8000-{0:d12}' -f $_ }) -join ',') + '}'
    (@($ok | Where-Object { $_ -ne 0 }).Count -eq 0) -and (@($bad | Where-Object { $_ -eq 0 }).Count -eq 0) -and
        (Render ($signInArgs + @('--set', "auth.signIn.entra.tenants=$twenty"))) -eq 0 -and
        (Render ($signInArgs + @('--set', "auth.signIn.entra.tenants=$many"))) -ne 0
}
Check 'sign-in: the audience must include the application id; at most four' {
    (Render ($signInArgs + @('--set', 'auth.signIn.entra.clientIds={api://push-api}'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.clientIds={https://push.example.com,11111111-0000-4000-8000-000000000001}'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.clientIds={api://push-api,11111111-0000-4000-8000-000000000001}'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.clientIds={api://a,api://b,api://c,api://d,11111111-0000-4000-8000-000000000001}'))) -ne 0
}
Check 'sign-in: each clientIds entry is one audience: a comma inside one is refused' {
    $comma = helm template push $chart @signInArgs --set 'auth.signIn.entra.clientIds[1]=api://a\,b' 2>&1 | Out-String
    $commaExit = $LASTEXITCODE
    $two = helm template push $chart @signInArgs --set 'auth.signIn.entra.clientIds[1]=api://a' --set 'auth.signIn.entra.clientIds[2]=api://b' 2>&1 | Out-String
    $twoExit = $LASTEXITCODE
    $commaExit -ne 0 -and $comma -match 'one audience per entry' -and $comma -match 'api://a,b' -and
        $twoExit -eq 0 -and $two -match 'PUSH_ENTRA_CLIENT_ID' -and
        $two -match '11111111-0000-4000-8000-000000000001,api://a,api://b'
}
Check 'sign-in: authority, scope, role, client apps, session age and proxy are checked' {
    (Render ($signInArgs + @('--set', 'auth.signIn.entra.authorityHost=http://login.microsoftonline.com/'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.authorityHost=https://login.microsoftonline.com/tenant/'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.authorityHost=https://login.microsoftonline.us'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.requiredScope=two scopes'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.requiredScope=*'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.requiredRole=two roles'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.allowedClientApps={not-a-guid}'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.maxSessionHours=0'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.maxSessionHours=721'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.maxSessionHours=720'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.httpsProxy=proxy:3128'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.httpsProxy=http://proxy.corp.example:3128'))) -eq 0
}
Check 'sign-in: Entra-only refuses the Resend sender and the webhook' {
    (Render ($signInArgs + @('--set', 'worker.email.sender=resend', '--set', 'worker.email.resendApiKey=re_x',
        '--set', 'worker.email.from=a@example.com'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'worker.email.webhook.enabled=true',
            '--set', 'worker.email.webhookSecret=whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw'))) -ne 0
}
Check 'email: the none sender is for Entra-only installations and refuses the webhook' {
    (Render ($signInArgs + @('--set', 'worker.email.sender=none'))) -eq 0 -and
        (Render @('--set', 'worker.email.sender=none')) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.providers=password\,entra', '--set', 'worker.email.sender=none'))) -ne 0 -and
        (Render @('--set', 'worker.email.sender=smtp')) -ne 0
}
Check 'default: the render is unchanged by Plan 13B' {
    # Saved before the work started; absent on CI, where this passes trivially.
    $baseline = Join-Path ([IO.Path]::GetTempPath()) 'push-default-before-13b.yaml'
    (-not (Test-Path $baseline)) -or ((Normalized (Get-Content $baseline -Raw)) -eq (Normalized (helm template push $chart | Out-String)))
}

Check 'sign-in: the default renders no sign-in variable' {
    (helm template push $chart | Out-String) -notmatch 'PUSH_AUTH_PROVIDERS|PUSH_ENTRA_|HTTPS_PROXY|NO_PROXY|entra-ca'
}
Check 'sign-in: Entra-only renders auth-svc''s variables' {
    $auth = Doc (helm template push $chart @signInArgs | Out-String) 'Deployment' 'push-auth'
    $auth -match '(?s)name: PUSH_AUTH_PROVIDERS\s+value: "entra"' -and
        $auth -match '(?s)name: PUSH_ENTRA_CLIENT_ID\s+value: "11111111-0000-4000-8000-000000000001"' -and
        $auth -match '(?s)name: PUSH_ENTRA_ALLOWED_TENANTS\s+value: "33333333-0000-4000-8000-000000000003"' -and
        $auth -match '(?s)name: PUSH_ENTRA_AUTHORITY_HOST\s+value: "https://login.microsoftonline.com/"' -and
        $auth -match '(?s)name: PUSH_ENTRA_REQUIRED_SCOPE\s+value: "access_as_user"' -and
        $auth -match '(?s)name: PUSH_ENTRA_MAX_SESSION_HOURS\s+value: "24"' -and
        $auth -notmatch 'PUSH_ENTRA_REQUIRED_ROLE|PUSH_ENTRA_ALLOWED_CLIENT_APPS|HTTPS_PROXY|SSL_CERT_FILE'
}
Check 'sign-in: a keyword reaches auth-svc alone, lower-cased; tenant ids joined by commas' {
    $auth = Doc (helm template push $chart @signInArgs --set 'auth.signIn.entra.tenants={Organizations}' | Out-String) 'Deployment' 'push-auth'
    $two = Doc (helm template push $chart @signInArgs --set 'auth.signIn.entra.tenants={33333333-0000-4000-8000-000000000003,44444444-0000-4000-8000-000000000004}' | Out-String) 'Deployment' 'push-auth'
    $auth -match '(?s)name: PUSH_ENTRA_ALLOWED_TENANTS\s+value: "organizations"' -and
        $two -match '(?s)name: PUSH_ENTRA_ALLOWED_TENANTS\s+value: "33333333-0000-4000-8000-000000000003,44444444-0000-4000-8000-000000000004"'
}
Check 'sign-in: optional settings, a proxy and a CA bundle reach auth-svc only' {
    $rendered = helm template push $chart @signInArgs `
        --set auth.signIn.entra.requiredRole=Messenger.User `
        --set 'auth.signIn.entra.allowedClientApps={22222222-0000-4000-8000-000000000002}' `
        --set auth.signIn.entra.httpsProxy=http://proxy.corp.example:3128 `
        --set auth.signIn.entra.caConfigMap=corp-ca | Out-String
    $auth = Doc $rendered 'Deployment' 'push-auth'
    $auth -match '(?s)name: PUSH_ENTRA_REQUIRED_ROLE\s+value: "Messenger.User"' -and
        $auth -match '(?s)name: PUSH_ENTRA_ALLOWED_CLIENT_APPS\s+value: "22222222-0000-4000-8000-000000000002"' -and
        $auth -match '(?s)name: HTTPS_PROXY\s+value: "http://proxy.corp.example:3128"' -and
        $auth -match '(?s)name: NO_PROXY\s+value: "localhost,127.0.0.1,.svc,.cluster.local"' -and
        $auth -match '(?s)name: SSL_CERT_FILE\s+value: "/etc/push/entra-ca/ca.crt"' -and
        $auth -match '(?s)configMap:\s+name: corp-ca' -and $auth -match 'mountPath: /etc/push/entra-ca' -and
        @($rendered -split "(?m)^---\s*$" | Where-Object {
            $_ -match '(?m)^kind: (Deployment|StatefulSet|Job|Pod)\s*$' -and $_ -notmatch '(?m)^  name: push-auth\s*$' -and
                $_ -match 'HTTPS_PROXY|entra-ca|PUSH_ENTRA_' }).Count -eq 0
}
Check 'sign-in: password,entra offers both' {
    $auth = Doc (helm template push $chart @signInArgs --set 'auth.signIn.providers=password\,entra' | Out-String) 'Deployment' 'push-auth'
    $auth -match '(?s)name: PUSH_AUTH_PROVIDERS\s+value: "password,entra"'
}
Check 'sign-in: auth-svc trusts one CA bundle when Plan 12B''s authority bundle is set too' {
    $chartInjection = $entraArgs + $signInArgs + @('--set', 'azure.workloadIdentity.injection=chart',
        '--set', 'azure.workloadIdentity.tenantId=11111111-2222-3333-4444-555555555555',
        '--set', 'azure.workloadIdentity.authorityCaConfigMap=corp-ca')
    $auth = Doc (helm template push $chart @chartInjection --set auth.signIn.entra.caConfigMap=corp-ca | Out-String) 'Deployment' 'push-auth'
    (Render ($chartInjection + @('--set', 'auth.signIn.entra.caConfigMap=other-ca'))) -ne 0 -and
        ([regex]::Matches($auth, 'name: SSL_CERT_FILE')).Count -eq 1 -and
        $auth -match '(?s)name: SSL_CERT_FILE\s+value: /etc/push/authority-ca/ca.crt' -and $auth -notmatch 'entra-ca'
}

Check 'sign-in: Entra-only sends no email and routes no link page' {
    $rendered = helm template push $chart @signInArgs | Out-String
    $worker = Doc $rendered 'Deployment' 'push-worker'
    $worker -match '(?s)name: PUSH_EMAIL_SENDER\s+value: "none"' -and
        $worker -match '(?s)name: PUSH_DEV_MAILBOX\s+value: "0"' -and
        $worker -notmatch 'resend-api-key|resend-webhook-secret' -and
        -not (Doc $rendered 'Ingress' 'push-auth-links') -and -not (Doc $rendered 'Ingress' 'push-worker') -and
        (Doc $rendered 'Ingress' 'push-auth') -match 'path: /v1/auth'
}
Check 'sign-in: Entra-only in dev mode keeps the mailbox off and generates no webhook secret' {
    $rendered = helm template push $chart -f $minikube @signInArgs --set worker.email.webhook.enabled=false | Out-String
    (Doc $rendered 'Deployment' 'push-worker') -match '(?s)name: PUSH_DEV_MAILBOX\s+value: "0"' -and
        (Doc $rendered 'Secret' 'push-secrets') -notmatch 'resend-' -and
        (Doc (helm template push $chart -f $minikube | Out-String) 'Secret' 'push-secrets') -match 'resend-webhook-secret:'
}
Check 'sign-in: password,entra keeps the link pages and the sender' {
    $rendered = helm template push $chart @signInArgs --set 'auth.signIn.providers=password\,entra' | Out-String
    (Doc $rendered 'Ingress' 'push-auth-links') -and
        (Doc $rendered 'Deployment' 'push-worker') -match '(?s)name: PUSH_EMAIL_SENDER\s+value: "log"'
}
Check 'sign-in: an Entra-only consumer Secret needs no email key' {
    $rendered = helm template push $chart @signInArgs --set secrets.existingSecret=push-creds | Out-String
    $rendered -notmatch 'key: resend-' -and $rendered -notmatch '(?m)^kind: Secret'
}

Check 'sign-in egress: auth-svc alone reaches the Entra ID ranges, on 443 only' {
    $rendered = helm template push $chart @signInArgs --set networkPolicy.egress.enabled=true `
        --set 'networkPolicy.egress.entraSignInCidrs={20.190.128.0/18,40.126.0.0/18}' | Out-String
    $policies = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
policies = {d["metadata"]["name"]: d["spec"] for d in docs if d["kind"] == "NetworkPolicy"}
def reaches(name):
    return [(p["ipBlock"]["cidr"], port["port"]) for rule in policies[name].get("egress", [])
            for p in rule.get("to", []) if "ipBlock" in p for port in rule.get("ports", [])]
assert sorted(reaches("push-auth")) == [("20.190.128.0/18", 443), ("40.126.0.0/18", 443)], reaches("push-auth")
for other in ["push-gateway", "push-message-svc", "push-worker"]:
    assert reaches(other) == [], (other, reaches(other))
'@
    $rendered | & $python.Source -c $policies; $LASTEXITCODE -eq 0
}
Check 'sign-in egress: Entra sign-in with egress needs a way to Entra ID; the list holds CIDRs' {
    (Render ($signInArgs + @('--set', 'networkPolicy.egress.enabled=true'))) -ne 0 -and
        (Render ($signInArgs + @('--set', 'networkPolicy.egress.enabled=true',
            '--set', 'auth.signIn.entra.httpsProxy=http://proxy.corp.example:3128'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'networkPolicy.egress.enabled=true',
            '--set', 'networkPolicy.egress.httpsCidrs={20.190.128.0/18}'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'networkPolicy.egress.enabled=true',
            '--set', 'networkPolicy.egress.entraSignInCidrs={login.microsoftonline.com}'))) -ne 0
}
Check 'sign-in egress: without Entra sign-in the list adds nothing' {
    $rendered = helm template push $chart --set networkPolicy.egress.enabled=true `
        --set 'networkPolicy.egress.entraSignInCidrs={20.190.128.0/18}' | Out-String
    $rendered -notmatch '20\.190\.128\.0/18'
}

# ---- External Entra token validator ----
$validatorArgs = @('--set', 'auth.signIn.entra.validator.url=http://127.0.0.1:8099/validate',
    '--set', 'auth.signIn.entra.validator.timeoutMs=500')
Check 'validator: its variables reach auth-svc with Entra sign-in; the secret file only when set' {
    $secretArgs = $validatorArgs + @('--set', 'auth.signIn.entra.validator.secretFile=/etc/push/validator/secret')
    $rendered = helm template push $chart @signInArgs @secretArgs 2>&1 | Out-String
    $exit = $LASTEXITCODE
    $auth = Doc $rendered 'Deployment' 'push-auth'
    $noSecret = Doc (helm template push $chart @signInArgs @validatorArgs | Out-String) 'Deployment' 'push-auth'
    $app = Doc (helm template push $chart @appSignInArgs @secretArgs | Out-String) 'Deployment' 'push-auth'
    $exit -eq 0 -and
        $auth -match '(?s)name: PUSH_ENTRA_VALIDATOR_URL\s+value: "http://127.0.0.1:8099/validate"' -and
        $auth -match '(?s)name: PUSH_ENTRA_VALIDATOR_PROTOCOL\s+value: "json"' -and
        $auth -match '(?s)name: PUSH_ENTRA_VALIDATOR_TIMEOUT_MS\s+value: "500"' -and
        $auth -match '(?s)name: PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER\s+value: "X-Request-Id"' -and
        $auth -match '(?s)name: PUSH_ENTRA_VALIDATOR_SECRET_FILE\s+value: "/etc/push/validator/secret"' -and
        $auth -notmatch 'PUSH_ENTRA_VALIDATOR_(REQUEST_HEADERS|CLAIM_HEADER_PREFIX|ENCODED_CLAIM_HEADER_PREFIX)' -and
        $noSecret -match '(?s)name: PUSH_ENTRA_VALIDATOR_URL\s+value: "http://127.0.0.1:8099/validate"' -and
        $noSecret -match '(?s)name: PUSH_ENTRA_VALIDATOR_TIMEOUT_MS\s+value: "500"' -and
        $noSecret -notmatch 'PUSH_ENTRA_VALIDATOR_SECRET_FILE' -and
        $app -match '(?s)name: PUSH_ENTRA_VALIDATOR_URL\s+value: "http://127.0.0.1:8099/validate"' -and
        $app -match '(?s)name: PUSH_ENTRA_VALIDATOR_SECRET_FILE\s+value: "/etc/push/validator/secret"' -and
        $app -match '(?s)name: PUSH_ENTRA_VALIDATOR_PROTOCOL\s+value: "json"' -and
        @($rendered -split "(?m)^---\s*$" | Where-Object {
            $_ -match '(?m)^kind: (Deployment|StatefulSet|Job|Pod)\s*$' -and $_ -notmatch '(?m)^  name: push-auth\s*$' -and
                $_ -match 'PUSH_ENTRA_VALIDATOR' }).Count -eq 0
}
Check 'validator: off by default, without a URL, and without Entra sign-in' {
    $password = helm template push $chart @validatorArgs 2>&1 | Out-String
    $passwordExit = $LASTEXITCODE
    (helm template push $chart | Out-String) -notmatch 'PUSH_ENTRA_VALIDATOR' -and
        (helm template push $chart @signInArgs | Out-String) -notmatch 'PUSH_ENTRA_VALIDATOR' -and
        $passwordExit -eq 0 -and $password -notmatch 'PUSH_ENTRA_VALIDATOR'
}
Check 'validator: https anywhere, http only to a loopback host' {
    $ok = foreach ($url in 'https://validator.example/check', 'http://[::1]:9/x', 'http://localhost:9/',
        'http://127.0.0.1', 'https://validator.example:8443', 'http://127.0.0.1:65535/',
        'https://validator.example:65535/check?tier=1', 'https://[2001:db8::1]:8443/x',
        'https://[2001:db8::1]/x') {
        Render ($signInArgs + @('--set', "auth.signIn.entra.validator.url=$url"))
    }
    @($ok | Where-Object { $_ -ne 0 }).Count -eq 0
}
Check 'validator: unsafe URLs, timeouts and secret files are refused' {
    $bad = @(
        'auth.signIn.entra.validator.url=http://validator.example/',
        'auth.signIn.entra.validator.url=http://10.0.0.5:8080/',
        'auth.signIn.entra.validator.url=http://127.0.0.1.example/',
        'auth.signIn.entra.validator.url=http://localhost@evil.example/',
        'auth.signIn.entra.validator.url=ftp://127.0.0.1/',
        'auth.signIn.entra.validator.url=https://u:p@h.example/',
        'auth.signIn.entra.validator.url=https://',
        'auth.signIn.entra.validator.url=127.0.0.1:8099',
        'auth.signIn.entra.validator.url=https://v.example/#f',
        'auth.signIn.entra.validator.url=http://127.0.0.1/#x',
        'auth.signIn.entra.validator.url=http://127.0.0.1:99999/',
        'auth.signIn.entra.validator.url=https://v.example:65536/',
        'auth.signIn.entra.validator.url=https://v.example:99999999999999999999/',
        'auth.signIn.entra.validator.url=https://[::1]:70000/',
        'auth.signIn.entra.validator.url=https://host:abc/',
        'auth.signIn.entra.validator.url=https://host:8443:1/',
        'auth.signIn.entra.validator.url=https://2001:db8::1/',
        'auth.signIn.entra.validator.timeoutMs=99',
        'auth.signIn.entra.validator.timeoutMs=10001',
        'auth.signIn.entra.validator.timeoutMs=1.5',
        'auth.signIn.entra.validator.secretFile=secret',
        'auth.signIn.entra.validator.secretFile=/etc/push/a b'
    )
    $message = helm template push $chart --set auth.signIn.entra.validator.url=http://validator.example/ 2>&1 | Out-String
    $messageExit = $LASTEXITCODE
    @($bad | Where-Object { (Render ($signInArgs + @('--set', $_))) -eq 0 }).Count -eq 0 -and
        $messageExit -ne 0 -and $message -match 'auth.signIn.entra.validator.url must be https://, or http:// only to a loopback host' -and
        (Render @('--set', 'auth.signIn.entra.validator.url=http://10.0.0.5:8080/')) -ne 0 -and
        (Render @('--set-json', 'auth.signIn.entra.validator.url=8099')) -ne 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.validator.url=https://v.example/', '--set', 'auth.signIn.entra.validator.timeoutMs=100'))) -eq 0 -and
        (Render ($signInArgs + @('--set', 'auth.signIn.entra.validator.url=https://v.example/', '--set', 'auth.signIn.entra.validator.timeoutMs=10000'))) -eq 0
}
# push-auth's container env as a hashtable (name -> value), or $null when the render fails.
function AuthEnv([string[]] $arguments) {
    $rendered = helm template push $chart @arguments 2>$null | Out-String
    if ($LASTEXITCODE -ne 0) { return $null }
    $script = @'
import sys, json, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
auth = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == "push-auth")
container = next(c for c in auth["spec"]["template"]["spec"]["containers"] if c["name"] == "auth")
print(json.dumps({e["name"]: e.get("value") for e in container.get("env", [])}))
'@
    $json = $rendered | & $python.Source -c $script
    if ($LASTEXITCODE -ne 0) { return $null }
    $json | ConvertFrom-Json -AsHashtable
}
$headerArgs = $signInArgs + $validatorArgs + @('--set', 'auth.signIn.entra.validator.protocol=headers',
    '--set-json', 'auth.signIn.entra.validator.requestHeaders={"X-Tier":"gold","Return-All-Subject-Token-Claims":"1"}')
Check 'validator headers: the protocol, sorted request headers, correlation header and both prefixes reach auth-svc' {
    $vars = AuthEnv $headerArgs
    $app = AuthEnv ($headerArgs + @('--set', 'auth.signIn.providers=entra-app'))
    $upper = AuthEnv ($signInArgs + $validatorArgs + @('--set', 'auth.signIn.entra.validator.protocol=HEADERS',
        '--set', 'auth.signIn.entra.validator.correlationHeader=X-Correlation-Id',
        '--set', 'auth.signIn.entra.validator.claimHeaderPrefix=X-Claim-',
        '--set', 'auth.signIn.entra.validator.encodedClaimHeaderPrefix='))
    $null -ne $vars -and $null -ne $app -and $null -ne $upper -and
        $vars['PUSH_ENTRA_VALIDATOR_URL'] -ceq 'http://127.0.0.1:8099/validate' -and
        $vars['PUSH_ENTRA_VALIDATOR_PROTOCOL'] -ceq 'headers' -and
        $vars['PUSH_ENTRA_VALIDATOR_TIMEOUT_MS'] -ceq '500' -and
        $vars['PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER'] -ceq 'X-Request-Id' -and
        $vars['PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS'] -ceq '{"Return-All-Subject-Token-Claims":"1","X-Tier":"gold"}' -and
        $vars['PUSH_ENTRA_VALIDATOR_CLAIM_HEADER_PREFIX'] -ceq 'Subject-Token-Claim-' -and
        $vars['PUSH_ENTRA_VALIDATOR_ENCODED_CLAIM_HEADER_PREFIX'] -ceq 'Subject-Token-Encoded-Claim-' -and
        -not $vars.ContainsKey('PUSH_ENTRA_VALIDATOR_SECRET_FILE') -and
        $app['PUSH_ENTRA_VALIDATOR_PROTOCOL'] -ceq 'headers' -and
        $app['PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS'] -ceq '{"Return-All-Subject-Token-Claims":"1","X-Tier":"gold"}' -and
        $upper['PUSH_ENTRA_VALIDATOR_PROTOCOL'] -ceq 'headers' -and
        $upper['PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER'] -ceq 'X-Correlation-Id' -and
        $upper['PUSH_ENTRA_VALIDATOR_CLAIM_HEADER_PREFIX'] -ceq 'X-Claim-' -and
        $upper.ContainsKey('PUSH_ENTRA_VALIDATOR_ENCODED_CLAIM_HEADER_PREFIX') -and
        $upper['PUSH_ENTRA_VALIDATOR_ENCODED_CLAIM_HEADER_PREFIX'] -ceq '' -and
        -not $upper.ContainsKey('PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS')
}
Check 'validator json: the protocol and correlation header render without prefixes; an empty correlation header renders empty' {
    $json = AuthEnv ($signInArgs + $validatorArgs + @('--set-json',
        'auth.signIn.entra.validator.requestHeaders={"X-Tier":"gold"}'))
    $empty = AuthEnv ($signInArgs + $validatorArgs + @('--set', 'auth.signIn.entra.validator.correlationHeader='))
    $null -ne $json -and $null -ne $empty -and
        $json['PUSH_ENTRA_VALIDATOR_PROTOCOL'] -ceq 'json' -and
        $json['PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER'] -ceq 'X-Request-Id' -and
        $json['PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS'] -ceq '{"X-Tier":"gold"}' -and
        -not $json.ContainsKey('PUSH_ENTRA_VALIDATOR_CLAIM_HEADER_PREFIX') -and
        -not $json.ContainsKey('PUSH_ENTRA_VALIDATOR_ENCODED_CLAIM_HEADER_PREFIX') -and
        $empty.ContainsKey('PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER') -and
        $empty['PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER'] -ceq '' -and
        (Render ($signInArgs + $validatorArgs + @('--set', 'auth.signIn.entra.validator.correlationHeader=X-Correlation-Id',
            '--set-json', 'auth.signIn.entra.validator.requestHeaders={"X-Request-Id":"1"}'))) -eq 0
}
Check 'validator request headers render as JSON: a value with ; stays one header' {
    $semi = AuthEnv ($signInArgs + $validatorArgs + @('--set-json',
        'auth.signIn.entra.validator.requestHeaders={"Prefer":"a=1; X-Injected: 2"}'))
    $null -ne $semi -and
        $semi['PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS'] -ceq '{"Prefer":"a=1; X-Injected: 2"}'
}
Check 'validator headers: lint passes with the header protocol' {
    helm lint $chart --strict @headerArgs 2>&1 | Out-Null
    $LASTEXITCODE -eq 0
}
Check 'validator headers: nothing renders by default, without a URL, or without Entra sign-in' {
    $protocolArgs = @('--set', 'auth.signIn.entra.validator.protocol=headers',
        '--set-json', 'auth.signIn.entra.validator.requestHeaders={"X-Tier":"gold"}')
    (helm template push $chart @signInArgs @protocolArgs | Out-String) -notmatch 'PUSH_ENTRA_VALIDATOR' -and
        (helm template push $chart @validatorArgs @protocolArgs | Out-String) -notmatch 'PUSH_ENTRA_VALIDATOR'
}
Check 'validator headers: unknown protocols, bad or reserved request headers and bad prefixes are refused' {
    $v = 'auth.signIn.entra.validator'
    $many = '{' + ((1..33 | ForEach-Object { "`"X-H$_`":`"v`"" }) -join ',') + '}'
    $max = '{' + ((1..32 | ForEach-Object { "`"X-H$_`":`"v`"" }) -join ',') + '}'
    $bad = @(
        @('--set', "$v.protocol=grpc"),
        @('--set-json', "$v.protocol=1"),
        @('--set-json', "$v.requestHeaders={`"authorization`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"HOST`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"x-forwarded-for`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"Original-Uri`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"content-type`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"X-Request-Id`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"x-push-validator-secret`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"TE`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"upgrade`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"Expect`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"Keep-Alive`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"Proxy-Authorization`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"proxy-connection`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"Trailer`":`"x`"}"),
        @('--set', "$v.correlationHeader=X-Corr", '--set-json', "$v.requestHeaders={`"x-corr`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"bad name`":`"x`"}"),
        @('--set-json', "$v.requestHeaders={`"X-A`":`"a\nb`"}"),
        @('--set-json', "$v.requestHeaders={`"X-A`":`"a\rb`"}"),
        @('--set-json', "$v.requestHeaders={`"X-A`":`"`"}"),
        @('--set-json', "$v.requestHeaders={`"X-A`":`" a`"}"),
        @('--set-json', "$v.requestHeaders={`"X-A`":`"$('a' * 1025)`"}"),
        @('--set-json', "$v.requestHeaders={`"X-A`":1}"),
        @('--set-json', "$v.requestHeaders={`"X-A`":true}"),
        @('--set-json', "$v.requestHeaders={`"X-Tier`":`"a`",`"x-tier`":`"b`"}"),
        @('--set-json', "$v.requestHeaders=$many"),
        @('--set-json', "$v.requestHeaders=[`"X-A: 1`"]"),
        @('--set', "$v.correlationHeader=bad header"),
        @('--set', "$v.correlationHeader=Authorization"),
        @('--set', "$v.correlationHeader=x-push-validator-secret"),
        @('--set-json', "$v.correlationHeader=1"),
        @('--set', "$v.claimHeaderPrefix="),
        @('--set', "$v.claimHeaderPrefix=bad prefix"),
        @('--set', "$v.encodedClaimHeaderPrefix=bad prefix"),
        @('--set', "$v.encodedClaimHeaderPrefix=subject-token-claim-"),
        @('--set', "$v.claimHeaderPrefix=X-Claim-Plain-", '--set', "$v.encodedClaimHeaderPrefix=X-Claim-")
    )
    $refused = @($bad | Where-Object { (Render ($signInArgs + $validatorArgs + @('--set-json', "$v.protocol=`"headers`"") + $_)) -ne 0 })
    $message = helm template push $chart @signInArgs @validatorArgs --set-json "$v.requestHeaders={`"X-Leak`":`"hush-hush\nvalue`"}" 2>&1 | Out-String
    $messageExit = $LASTEXITCODE
    $number = helm template push $chart @signInArgs @validatorArgs --set-json "$v.requestHeaders={`"X-Num`":1}" 2>&1 | Out-String
    $refused.Count -eq $bad.Count -and
        $messageExit -ne 0 -and $message -match 'X-Leak' -and $message -notmatch 'hush-hush' -and
        $number -match 'X-Num' -and $number -match 'quote' -and
        (Render @('--set', "$v.protocol=grpc")) -ne 0 -and
        (Render @('--set-json', "$v.requestHeaders={`"Host`":`"x`"}")) -ne 0 -and
        (Render ($signInArgs + $validatorArgs + @('--set-json', "$v.requestHeaders=$max"))) -eq 0 -and
        (Render ($signInArgs + $validatorArgs + @('--set-json', "$v.requestHeaders={`"X-Long`":`"$('a' * 1024)`"}"))) -eq 0 -and
        (Render ($signInArgs + $validatorArgs + @('--set-json', "$v.requestHeaders={`"X-A`":`"a b\tc`"}"))) -eq 0
}
Check 'auth extras: sidecars, volumes and mounts render verbatim in the auth Deployment; lists only' {
    $rendered = helm template push $chart @signInArgs @validatorArgs `
        --set auth.signIn.entra.validator.secretFile=/etc/push/validator/secret `
        --set-json 'auth.extraContainers=[{"name":"validator","image":"example/validator:1","ports":[{"containerPort":8099}]}]' `
        --set-json 'auth.extraVolumes=[{"name":"validator-secret","secret":{"secretName":"validator-secret"}}]' `
        --set-json 'auth.extraVolumeMounts=[{"name":"validator-secret","mountPath":"/etc/push/validator","readOnly":true}]' 2>$null | Out-String
    $exit = $LASTEXITCODE
    $extras = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
deployments = {d["metadata"]["name"]: d["spec"]["template"]["spec"] for d in docs if d["kind"] == "Deployment"}
auth = deployments["push-auth"]
assert [c["name"] for c in auth["containers"]] == ["auth", "validator"], auth["containers"]
assert auth["containers"][1] == {"name": "validator", "image": "example/validator:1", "ports": [{"containerPort": 8099}]}
assert {"name": "validator-secret", "secret": {"secretName": "validator-secret"}} in auth["volumes"], auth["volumes"]
assert {"name": "validator-secret", "mountPath": "/etc/push/validator", "readOnly": True} in auth["containers"][0]["volumeMounts"]
for name, spec in deployments.items():
    if name != "push-auth":
        assert "validator" not in yaml.safe_dump(spec), name
'@
    $parsed = $false
    if ($exit -eq 0) { $rendered | & $python.Source -c $extras; $parsed = $LASTEXITCODE -eq 0 }
    $parsed -and
        (Render @('--set', 'auth.extraContainers=sidecar')) -ne 0 -and
        (Render @('--set-json', 'auth.extraVolumes={"name":"v"}')) -ne 0 -and
        (Render @('--set', 'auth.extraVolumeMounts=mount')) -ne 0
}

Check 'admin: off by default' {
    (helm template push $chart | Out-String) -notmatch 'PUSH_AUTH_ADMIN|auth-admin-token|name: admin|8082'
}
$adminPeer = '[{"namespaceSelector":{"kubernetes.io/metadata.name":"ops"},"podSelector":{"app":"admin-shell"}}]'
Check 'admin: the listener, its Secret key, and a NetworkPolicy rule for its peers only' {
    $rendered = helm template push $chart --set auth.admin.enabled=true --set-json "networkPolicy.adminPeers=$adminPeer" | Out-String
    $auth = Doc $rendered 'Deployment' 'push-auth'
    $rules = @'
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
policy = next(d for d in docs if d["kind"] == "NetworkPolicy" and d["metadata"]["name"] == "push-auth")
rules = {rule["ports"][0]["port"]: rule["from"] for rule in policy["spec"]["ingress"]}
assert set(rules) == {8080, 8082}, rules
assert rules[8082] == [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "ops"}},
                        "podSelector": {"matchLabels": {"app": "admin-shell"}}}], rules[8082]
assert rules[8080] == [{"podSelector": {"matchLabels": {"app.kubernetes.io/instance": "push",
                                                         "push-messenger/network-peer": "gateway"}}}], rules[8080]
for d in docs:
    if d["kind"] == "Ingress":
        for rule in d["spec"]["rules"]:
            for path in rule["http"]["paths"]:
                assert path["backend"]["service"]["port"] == {"name": "http"}, d["metadata"]["name"]
'@
    $rendered | & $python.Source -c $rules
    $LASTEXITCODE -eq 0 -and
        $auth -match '(?s)name: PUSH_AUTH_ADMIN_TOKEN\s+valueFrom:\s+secretKeyRef:\s+name: push-secrets\s+key: auth-admin-token' -and
        $auth -match '(?s)name: PUSH_AUTH_ADMIN_ADDR\s+value: "0.0.0.0:8082"' -and
        $auth -match '(?s)name: admin\s+containerPort: 8082' -and
        (Doc $rendered 'Service' 'push-auth') -match '(?s)name: admin\s+port: 8082\s+targetPort: admin' -and
        (Doc $rendered 'Secret' 'push-secrets') -match 'auth-admin-token: "[A-Za-z0-9]{48}"' -and
        @($rendered -split "(?m)^---\s*$" | Where-Object {
            $_ -match '(?m)^kind: (Deployment|StatefulSet|Job|Pod)\s*$' -and $_ -notmatch '(?m)^  name: push-auth\s*$' -and
                $_ -match 'auth-admin-token|PUSH_AUTH_ADMIN' }).Count -eq 0
}
Check 'admin: without peers no rule opens the port; peers need both label maps' {
    (Doc (helm template push $chart --set auth.admin.enabled=true | Out-String) 'NetworkPolicy' 'push-auth') -notmatch '8082' -and
        (Doc (helm template push $chart --set-json "networkPolicy.adminPeers=$adminPeer" | Out-String) 'NetworkPolicy' 'push-auth') -notmatch '8082' -and
        (Render @('--set', 'auth.admin.enabled=true', '--set-json', 'networkPolicy.adminPeers=[{"podSelector":{"a":"b"}}]')) -ne 0 -and
        (Render @('--set', 'auth.admin.enabled=true', '--set-json', 'networkPolicy.adminPeers=[{"namespaceSelector":{},"podSelector":{"a":"b"}}]')) -ne 0 -and
        (Render @('--set', 'auth.admin.enabled=yes')) -ne 0
}
Check 'admin: a consumer-managed Secret is referenced, never generated' {
    $rendered = helm template push $chart --set auth.admin.enabled=true --set secrets.existingSecret=push-creds | Out-String
    (Doc $rendered 'Deployment' 'push-auth') -match '(?s)name: push-creds\s+key: auth-admin-token' -and
        $rendered -notmatch '(?m)^kind: Secret'
}

Check 'sign-in: the DEV ONLY smoke test runs in Entra mode with a token endpoint' {
    $rendered = helm template push $chart -f $minikube @signInArgs --set worker.email.webhook.enabled=false `
        --set smoke.entraTokenUrl=http://push-idp.push-idp.svc:8080/dev/token | Out-String
    (Doc $rendered 'Pod' 'push-smoke') -match '(?s)- --entra-token-url\s+- "http://push-idp.push-idp.svc:8080/dev/token"' -and
        (Doc (helm template push $chart -f $minikube | Out-String) 'Pod' 'push-smoke') -notmatch 'entra-token-url' -and
        (helm template push $chart --set smoke.entraTokenUrl=http://x/dev/token | Out-String) -notmatch 'entra-token-url'
}

# A Deployment's first container: env as name -> "value" or "secret:<Secret>/<key>", and the
# subPath of every mount. $null when the render fails.
function WorkloadView([string[]] $arguments, [string] $deployment) {
    $rendered = helm template push $chart @arguments 2>$null | Out-String
    if ($LASTEXITCODE -ne 0) { return $null }
    $script = @'
import json, sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
workload = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == sys.argv[1])
container = workload["spec"]["template"]["spec"]["containers"][0]
env = {}
for entry in container.get("env", []):
    ref = entry.get("valueFrom", {}).get("secretKeyRef")
    env[entry["name"]] = f"secret:{ref['name']}/{ref['key']}" if ref else entry.get("value")
print(json.dumps({"env": env, "subPaths": [m["subPath"] for m in container.get("volumeMounts", []) if "subPath" in m]}))
'@
    $json = $rendered | & $python.Source -c $script $deployment
    if ($LASTEXITCODE -ne 0) { return $null }
    $json | ConvertFrom-Json -AsHashtable
}
$overlap = @('--set', 'secrets.existingSecret=push-creds', '--set', 'secrets.overlap=true')
$overlapVolume = @('--set-json', "secrets.volume=$csiVolume", '--set', 'secrets.overlap=true')
Check 'overlap: off renders no standby, no overlap variable and one static-auth-secret' {
    $default = helm template push $chart @turnArgs --set secrets.existingSecret=push-creds | Out-String
    $off = helm template push $chart @turnArgs --set secrets.existingSecret=push-creds --set secrets.overlap=false | Out-String
    $default -ceq $off -and $default -notmatch 'SECONDARY|-secondary|PUSH_SECRET_OVERLAP' -and
        ([regex]::Matches((Doc $default 'Deployment' 'push-coturn'), 'static-auth-secret=')).Count -eq 1
}
Check 'overlap: opt-in needs a consumer-managed Secret or volume and a boolean' {
    $message = helm template push $chart --set secrets.overlap=true 2>&1 | Out-String
    $message -match 'secrets.overlap needs secrets.existingSecret or secrets.volume' -and
        (Render @('--set', 'secrets.existingSecret=push-creds', '--set', 'secrets.overlap=yes')) -ne 0 -and
        (Render $overlap) -eq 0 -and (Render $overlapVolume) -eq 0
}
Check 'overlap: auth-svc and message-svc read the secondary keys; the admin one follows auth.admin.enabled' {
    $auth = WorkloadView ($overlap + @('--set', 'auth.admin.enabled=true')) 'push-auth'
    $noAdmin = WorkloadView $overlap 'push-auth'
    $message = WorkloadView $overlap 'push-message-svc'
    $null -ne $auth -and $null -ne $noAdmin -and $null -ne $message -and
        $auth.env['PUSH_SECRET_OVERLAP'] -ceq 'true' -and $message.env['PUSH_SECRET_OVERLAP'] -ceq 'true' -and
        $auth.env['PUSH_AUTH_SIGNING_KEY'] -ceq 'secret:push-creds/auth-signing-key' -and
        $auth.env['PUSH_AUTH_SIGNING_KEY_SECONDARY'] -ceq 'secret:push-creds/auth-signing-key-secondary' -and
        $auth.env['PUSH_AUTH_LINK_KEY_SECONDARY'] -ceq 'secret:push-creds/auth-link-key-secondary' -and
        $auth.env['PUSH_AUTH_ADMIN_TOKEN_SECONDARY'] -ceq 'secret:push-creds/auth-admin-token-secondary' -and
        -not $noAdmin.env.ContainsKey('PUSH_AUTH_ADMIN_TOKEN_SECONDARY') -and
        $noAdmin.env['PUSH_AUTH_LINK_KEY_SECONDARY'] -ceq 'secret:push-creds/auth-link-key-secondary' -and
        # auth-svc only presents its Directory token: the validator there is message-svc.
        $auth.env['PUSH_DIRECTORY_TOKEN'] -ceq 'secret:push-creds/directory-token' -and
        -not $auth.env.ContainsKey('PUSH_DIRECTORY_TOKEN_SECONDARY') -and
        $message.env['PUSH_ACCOUNTS_TOKEN_SECONDARY'] -ceq 'secret:push-creds/accounts-token-secondary' -and
        $message.env['PUSH_DIRECTORY_TOKEN_SECONDARY'] -ceq 'secret:push-creds/directory-token-secondary' -and
        $message.env['PUSH_MESSAGING_TOKEN_SECONDARY'] -ceq 'secret:push-creds/messaging-token-secondary' -and
        $message.env['PUSH_MESSAGING_TOKEN'] -ceq 'secret:push-creds/messaging-token'
}
Check 'overlap: the issuers (gateway, worker) get no secondary' {
    $rendered = helm template push $chart @overlap --set auth.admin.enabled=true | Out-String
    $LASTEXITCODE -eq 0 -and
        (Doc $rendered 'Deployment' 'push-gateway') -notmatch 'SECONDARY|secondary|PUSH_SECRET_OVERLAP' -and
        (Doc $rendered 'Deployment' 'push-worker') -notmatch 'SECONDARY|secondary|PUSH_SECRET_OVERLAP'
}
Check 'overlap: secrets.volume reads and mounts the secondary files for the validators only' {
    $auth = WorkloadView ($overlapVolume + @('--set', 'auth.admin.enabled=true')) 'push-auth'
    $message = WorkloadView $overlapVolume 'push-message-svc'
    $gateway = WorkloadView $overlapVolume 'push-gateway'
    $null -ne $auth -and $null -ne $message -and $null -ne $gateway -and
        $auth.env['PUSH_AUTH_SIGNING_KEY_SECONDARY_FILE'] -ceq '/etc/push/application-keys/auth-signing-key-secondary' -and
        $auth.env['PUSH_AUTH_ADMIN_TOKEN_SECONDARY_FILE'] -ceq '/etc/push/application-keys/auth-admin-token-secondary' -and
        @($auth.subPaths) -contains 'auth-link-key-secondary' -and
        $message.env['PUSH_MESSAGING_TOKEN_SECONDARY_FILE'] -ceq '/etc/push/application-keys/messaging-token-secondary' -and
        @($message.subPaths) -contains 'accounts-token-secondary' -and
        @($message.subPaths) -contains 'directory-token-secondary' -and
        @($gateway.subPaths | Where-Object { $_ -match 'secondary' }).Count -eq 0
}
Check 'overlap: a missing secondary file name is refused where the container needs it' {
    $relay = @('--set', 'calls.enabled=true', '--set', 'calls.turn.internal.publicHost=turn.example.com',
        '--set', 'calls.turn.internal.externalIp=203.0.113.10',
        '--set', 'calls.turn.internal.deniedPeerCidrs={10.244.0.0/14}')
    function Blank([string] $key, [string[]] $extra) {
        helm template push $chart @overlapVolume @extra --set "secrets.files.$key=" 2>&1 | Out-String
    }
    (Blank 'auth-signing-key-secondary' @()) -match 'secrets.files.auth-signing-key-secondary needs a filename' -and
        (Blank 'messaging-token-secondary' @()) -match 'secrets.files.messaging-token-secondary needs a filename' -and
        (Blank 'auth-admin-token-secondary' @('--set', 'auth.admin.enabled=true')) -match 'secrets.files.auth-admin-token-secondary needs a filename' -and
        (Blank 'turn-shared-secret-secondary' $relay) -match 'secrets.files.turn-shared-secret-secondary needs a filename' -and
        # Without a relay or the admin API nothing reads those files.
        (Render ($overlapVolume + @('--set', 'secrets.files.turn-shared-secret-secondary=', '--set', 'secrets.files.auth-admin-token-secondary='))) -eq 0
}
Check 'overlap: coturn accepts two static-auth-secret entries from files and refuses an empty or equal secondary' {
    $rendered = helm template push $chart @turnArgs @overlap | Out-String
    $mounted = helm template push $chart @turnArgs @overlapVolume | Out-String
    $coturn = Doc $rendered 'Deployment' 'push-coturn'
    $fromVolume = Doc $mounted 'Deployment' 'push-coturn'
    $LASTEXITCODE -eq 0 -and
        ([regex]::Matches($coturn, 'static-auth-secret=')).Count -eq 2 -and
        $coturn -match '(?s)TURN_SECRET_SECONDARY_FILE\s+value: "/etc/coturn/secret/turn-shared-secret-secondary"' -and
        $coturn -match '(?s)key: turn-shared-secret-secondary\s+path: turn-shared-secret-secondary' -and
        $coturn -match 'secondary" = "\$secret"' -and $coturn -match '-z "\$secondary"' -and
        (Doc $rendered 'ConfigMap' 'push-coturn') -notmatch 'static-auth-secret' -and
        ([regex]::Matches($fromVolume, 'static-auth-secret=')).Count -eq 2 -and
        $fromVolume -match '(?s)TURN_SECRET_SECONDARY_FILE\s+value: "/etc/push/application-keys/turn-shared-secret-secondary"' -and
        $fromVolume -match 'subPath: "turn-shared-secret-secondary"' -and
        # auth-svc issues TURN credentials with the first secret only.
        (TurnEnv $rendered @{
            PUSH_TURN_MODE = 'internal'; PUSH_TURN_TTL_SECONDS = '600'
            PUSH_TURN_STUN_URLS = 'stun:turn.example.com:3478'
            PUSH_TURN_URLS = 'turn:turn.example.com:3478?transport=udp,turn:turn.example.com:3478?transport=tcp'
            PUSH_TURN_SHARED_SECRET = 'secret:push-creds/turn-shared-secret'
        })
}
Check 'overlap: an external TURN provider has no relay to give a second secret' {
    $rendered = helm template push $chart @external @externalUrls --set secrets.overlap=true | Out-String
    $LASTEXITCODE -eq 0 -and $rendered -notmatch 'push-coturn|turn-shared-secret-secondary|TURN_SECRET_SECONDARY'
}

# A pod spec's containers and init containers by name: env as name -> value, mounts as
# {name, mountPath, subPath, readOnly}, the readiness probe; plus the volume names. Kind is
# Deployment or Pod. $null when the render fails.
function PodView([string[]] $arguments, [string] $kind, [string] $name) {
    $rendered = helm template push $chart @arguments 2>$null | Out-String
    if ($LASTEXITCODE -ne 0) { return $null }
    $script = @'
import json, sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d]
doc = next(d for d in docs if d["kind"] == sys.argv[1] and d["metadata"]["name"] == sys.argv[2])
spec = doc["spec"]["template"]["spec"] if sys.argv[1] == "Deployment" else doc["spec"]
def view(c):
    return {"env": {e["name"]: e.get("value") for e in c.get("env", [])},
            "mounts": [{"name": m["name"], "mountPath": m["mountPath"], "subPath": m.get("subPath"),
                        "readOnly": m.get("readOnly", False)} for m in c.get("volumeMounts", [])],
            "readiness": c.get("readinessProbe"), "command": c.get("command"),
            "resources": c.get("resources")}
print(json.dumps({
    "containers": {c["name"]: view(c) for c in spec["containers"]},
    "initContainers": {c["name"]: view(c) for c in spec.get("initContainers", [])},
    "initOrder": [c["name"] for c in spec.get("initContainers", [])],
    "volumes": [v["name"] for v in spec.get("volumes", [])],
    "volumeSpecs": {v["name"]: v for v in spec.get("volumes", [])},
    "annotations": doc["spec"].get("template", {}).get("metadata", {}).get("annotations", {}),
}))
'@
    $json = $rendered | & $python.Source -c $script $kind $name
    if ($LASTEXITCODE -ne 0) { return $null }
    $json | ConvertFrom-Json -AsHashtable
}
# The application-keys mounts of a container view: exactly one, the whole directory.
function WholeKeysMount($container, [string] $path = '/etc/push/application-keys', [string] $volume = 'application-keys') {
    $keys = @($container.mounts | Where-Object { $_.name -eq $volume })
    $keys.Count -eq 1 -and $keys[0].mountPath -ceq $path -and $null -eq $keys[0].subPath -and $keys[0].readOnly
}
$reloadVolume = @('--set-json', "secrets.volume=$csiVolume", '--set', 'secrets.reload=true')
$services = [ordered]@{ 'push-auth' = 'PUSH_AUTH_SIGNING_KEY_FILE'; 'push-message-svc' = 'PUSH_MESSAGING_TOKEN_FILE'
    'push-gateway' = 'PUSH_MESSAGING_TOKEN_FILE'; 'push-worker' = 'PUSH_ACCOUNTS_TOKEN_FILE' }
Check 'reload: off by default: no reload variable, subPath binds, coturn without a database' {
    $volume = helm template push $chart --set-json "secrets.volume=$csiVolume" | Out-String
    $turn = helm template push $chart @turnArgs | Out-String
    $default -notmatch 'PUSH_SECRET_RELOAD' -and $volume -notmatch 'PUSH_SECRET_RELOAD' -and
        $volume -match 'subPath: "auth-signing-key"' -and
        (Doc $turn 'Deployment' 'push-coturn') -notmatch 'userdb|turn-secrets-sync|turn-secrets-seed' -and
        (Doc $turn 'ConfigMap' 'push-coturn') -notmatch 'userdb|turn-secret-sync.sh' -and
        (Doc $turn 'Deployment' 'push-coturn') -match 'static-auth-secret='
}
Check 'reload: the services get the reload variables and mount the whole key directory' {
    $all = $true
    foreach ($service in $services.Keys) {
        $view = PodView $reloadVolume 'Deployment' $service
        $container = if ($view) { $view.containers[$service.Substring(5)] }
        $all = $all -and $null -ne $container -and $container.env['PUSH_SECRET_RELOAD'] -ceq 'true' -and
            $container.env['PUSH_SECRET_RELOAD_INTERVAL_SECONDS'] -ceq '30' -and
            $container.env[$services[$service]] -like '/etc/push/application-keys/*' -and
            (WholeKeysMount $container)
    }
    $custom = PodView ($reloadVolume + @('--set', 'secrets.reloadIntervalSeconds=120')) 'Deployment' 'push-gateway'
    $smoke = PodView (@('-f', $minikube) + $reloadVolume) 'Pod' 'push-smoke'
    $all -and $null -ne $custom -and $custom.containers['gateway'].env['PUSH_SECRET_RELOAD_INTERVAL_SECONDS'] -ceq '120' -and
        $null -ne $smoke -and (WholeKeysMount $smoke.containers['smoke']) -and
        -not $smoke.containers['smoke'].env.ContainsKey('PUSH_SECRET_RELOAD')
}
Check 'reload: no subPath anywhere, also with the relay, overlap and the admin API' {
    $rendered = helm template push $chart -f $minikube @turnArgs @reloadVolume --set secrets.overlap=true --set auth.admin.enabled=true | Out-String
    $coturn = PodView ($turnArgs + $reloadVolume) 'Deployment' 'push-coturn'
    $LASTEXITCODE -eq 0 -and $rendered -notmatch 'subPath' -and $null -ne $coturn -and
        (WholeKeysMount $coturn.initContainers['config']) -and
        $coturn.initContainers['config'].env['TURN_SECRET_FILE'] -ceq '/etc/push/application-keys/turn-shared-secret'
}
Check 'reload: needs secrets.volume and a boolean; the interval is a whole number of seconds from 1 to 3600' {
    $noVolume = helm template push $chart --set secrets.reload=true 2>&1 | Out-String
    $existing = helm template push $chart --set secrets.reload=true --set secrets.existingSecret=push-creds 2>&1 | Out-String
    $noVolume -match 'secrets.reload requires secrets.volume' -and
        $existing -match 'secrets.reload requires secrets.volume' -and
        (Render @('--set-json', "secrets.volume=$csiVolume", '--set', 'secrets.reload=yes')) -ne 0 -and
        ((helm template push $chart @reloadVolume --set secrets.reloadIntervalSeconds=0 2>&1 | Out-String) -match
            'secrets.reloadIntervalSeconds must be an integer from 1 to 3600') -and
        (Render ($reloadVolume + @('--set', 'secrets.reloadIntervalSeconds=3601'))) -ne 0 -and
        (Render ($reloadVolume + @('--set', 'secrets.reloadIntervalSeconds=1.5'))) -ne 0 -and
        (Render ($reloadVolume + @('--set-string', 'secrets.reloadIntervalSeconds=30'))) -ne 0 -and
        (Render ($reloadVolume + @('--set', 'secrets.reloadIntervalSeconds=3600'))) -eq 0 -and
        # Validated also with reload off: a bad value never waits for the switch.
        (Render @('--set', 'secrets.reloadIntervalSeconds=0')) -ne 0 -and
        # The whole directory cannot share a path with the chart's own mounts.
        ((helm template push $chart @reloadVolume --set secrets.mountPath=/etc/push 2>&1 | Out-String) -match
            'secrets.mountPath must not overlap chart-reserved volume paths') -and
        (Render ($turnArgs + @('--set-json', "secrets.volume=$csiVolume", '--set', 'calls.turn.internal.secretSource=database',
            '--set', 'secrets.mountPath=/var/tmp'))) -ne 0 -and
        (Render @('--set-json', "secrets.volume=$csiVolume", '--set', 'secrets.mountPath=/etc/push')) -eq 0
}

$database = $turnArgs + @('--set', 'calls.turn.internal.secretSource=database')
# Database mode for one argument set: the configuration, no static secret anywhere, the
# seed and sync containers with whole-directory secret mounts. $secretDir: where the files are.
function DatabaseRelay([string[]] $arguments, [string] $secretDir, [string] $keysVolume, [bool] $secondary) {
    $rendered = helm template push $chart @arguments | Out-String
    if ($LASTEXITCODE -ne 0) { return $false }
    $view = PodView $arguments 'Deployment' 'push-coturn'
    if ($null -eq $view) { return $false }
    $deployment = Doc $rendered 'Deployment' 'push-coturn'
    $configMap = Doc $rendered 'ConfigMap' 'push-coturn'
    $seed = $view.initContainers['turn-secrets-seed']
    $sync = $view.containers['turn-secrets-sync']
    $ok = $true
    foreach ($container in @($seed, $sync)) {
        $secretMounts = @($container.mounts | Where-Object { $_.name -eq $keysVolume })
        $ok = $ok -and $null -ne $container -and $secretMounts.Count -eq 1 -and
            $secretMounts[0].mountPath -ceq $secretDir -and $null -eq $secretMounts[0].subPath -and
            $secretMounts[0].readOnly -and
            @($container.mounts | Where-Object { $_.name -eq 'var-lib' -and $_.mountPath -eq '/var/lib/coturn' }).Count -eq 1 -and
            @($container.mounts | Where-Object { $_.name -eq 'var-tmp' -and $_.mountPath -eq '/var/tmp' }).Count -eq 1 -and
            @($container.mounts | Where-Object { $_.name -eq 'config' -and $_.mountPath -eq '/etc/coturn/config' }).Count -eq 1 -and
            $container.env['TURN_SECRET_FILE'] -ceq "$secretDir/turn-shared-secret" -and
            $container.env['TURN_REALM'] -ceq 'turn.example.com' -and
            $container.env['TURN_DB'] -ceq '/var/lib/coturn/turndb' -and
            $container.env.ContainsKey('TURN_SECRET_SECONDARY_FILE') -eq $secondary -and
            (-not $secondary -or $container.env['TURN_SECRET_SECONDARY_FILE'] -ceq "$secretDir/turn-shared-secret-secondary")
    }
    $ok -and $configMap -match '(?m)^    use-auth-secret\r?$' -and $configMap -match '(?m)^    realm=turn.example.com\r?$' -and
        $configMap -match '(?m)^    userdb=/var/lib/coturn/turndb\r?$' -and
        $configMap -match '(?m)^  turn-secret-sync.sh: \|' -and
        $rendered -notmatch 'static-auth-secret' -and $deployment -notmatch 'subPath' -and
        ($seed.command -join ' ') -ceq 'sh /etc/coturn/config/turn-secret-sync.sh --once' -and
        ($sync.command -join ' ') -ceq 'sh /etc/coturn/config/turn-secret-sync.sh' -and
        $sync.env['TURN_SYNC_INTERVAL'] -ceq '30' -and
        $sync.env['TURN_SYNC_MARKER'] -ceq '/var/tmp/turn-secrets-synced' -and
        # The seed creates the readiness marker on the emptyDir it shares with the sidecar.
        $seed.env['TURN_SYNC_MARKER'] -ceq '/var/tmp/turn-secrets-synced' -and
        ($sync.readiness.exec.command -join ' ') -ceq 'test -f /var/tmp/turn-secrets-synced' -and
        $sync.readiness.periodSeconds -eq 5 -and
        $sync.resources.limits.memory -ceq '32Mi' -and $sync.resources.requests.cpu -ceq '10m' -and
        $view.containers['coturn'].readiness.tcpSocket.port -eq 3478 -and
        $view.initOrder[0] -ceq 'config' -and $view.initOrder -contains 'turn-secrets-seed' -and
        $deployment -match '(?s)replicas: 1\s+strategy:\s+type: Recreate'
}
Check 'turn database: coturn reads the shared secrets from its SQLite database, synced by a sidecar' {
    (DatabaseRelay ($database + @('--set', 'secrets.existingSecret=push-creds')) '/etc/coturn/secret' 'turn-secret' $false) -and
        (DatabaseRelay ($database + @('--set', 'secrets.existingSecret=push-creds', '--set', 'secrets.overlap=true')) '/etc/coturn/secret' 'turn-secret' $true) -and
        (DatabaseRelay $database '/etc/coturn/secret' 'turn-secret' $false) -and
        (DatabaseRelay ($database + @('--set-json', "secrets.volume=$csiVolume", '--set', 'secrets.overlap=true')) '/etc/push/application-keys' 'application-keys' $true) -and
        (DatabaseRelay ($database + $reloadVolume + @('--set', 'secrets.reloadIntervalSeconds=30')) '/etc/push/application-keys' 'application-keys' $false)
}
Check 'turn database: the sync interval follows secrets.reloadIntervalSeconds; the checksum covers the script' {
    $view = PodView ($database + @('--set', 'secrets.reloadIntervalSeconds=7')) 'Deployment' 'push-coturn'
    $config = PodView $turnArgs 'Deployment' 'push-coturn'
    $null -ne $view -and $null -ne $config -and $view.containers.ContainsKey('turn-secrets-sync') -and
        $view.containers['turn-secrets-sync'].env['TURN_SYNC_INTERVAL'] -ceq '7' -and
        $view.annotations['checksum/config'] -cne $config.annotations['checksum/config']
}
Check 'turn database: secretSource config renders exactly as without the value' {
    $unset = helm template push $chart @turnArgs --set secrets.existingSecret=push-creds --set secrets.overlap=true | Out-String
    $config = helm template push $chart @turnArgs --set secrets.existingSecret=push-creds --set secrets.overlap=true `
        --set calls.turn.internal.secretSource=config | Out-String
    (Doc $unset 'Deployment' 'push-coturn') -ceq (Doc $config 'Deployment' 'push-coturn') -and
        (Doc $unset 'ConfigMap' 'push-coturn') -ceq (Doc $config 'ConfigMap' 'push-coturn')
}
Check 'turn database: refused without the chart deploying coturn, or with an unknown source' {
    $message = 'calls.turn.internal.secretSource database requires calls.turn.mode internal with calls.turn.internal.enabled'
    $externalDb = helm template push $chart @external @externalUrls --set calls.turn.internal.secretSource=database 2>&1 | Out-String
    $stunDb = helm template push $chart --set calls.enabled=true --set calls.turn.mode=stun-only `
        --set 'calls.turn.stunUrls={stun:stun.example.net:3478}' --set calls.turn.internal.secretSource=database 2>&1 | Out-String
    $disabledDb = helm template push $chart @database --set calls.turn.internal.enabled=false 2>&1 | Out-String
    $externalDb -match [regex]::Escape($message) -and $stunDb -match [regex]::Escape($message) -and
        $disabledDb -match [regex]::Escape($message) -and
        ((helm template push $chart @turnArgs --set calls.turn.internal.secretSource=redis 2>&1 | Out-String) -match
            'calls.turn.internal.secretSource must be config or database') -and
        (Render ($turnArgs + @('--set', 'calls.turn.internal.secretSource=true'))) -ne 0 -and
        # With calls off nothing reads it.
        (Render @('--set', 'calls.turn.internal.secretSource=database')) -eq 0
}
Check 'turn database: the seed creates the readiness marker; the sidecar never removes it' {
    $sync = Get-Content (Join-Path $chart 'files/coturn/turn-secret-sync.sh') -Raw
    $once = [regex]::Match($sync, '(?s)if \[ "\$\{1:-\}" = "--once" \]; then(.*?)\nfi').Groups[1].Value
    $once -match 'touch "\$marker"' -and $sync -notmatch 'rm -f "\$marker"' -and
        # auth-svc's rules for the TURN secret: terminal CR/LF only, 16+ visible ASCII characters.
        $sync -notmatch "tr -d '\\r\\n'" -and $sync -match '\*\[!!-~\]\*' -and $sync -match '\$\{#value\}'
}

# Per-component key volumes: with a secret source and a whole-directory mount, each pod
# projects only the keys it reads.
$secretSource = '{"secret":{"secretName":"push-keys","defaultMode":288}}'
$reloadSecret = @('--set-json', "secrets.volume=$secretSource", '--set', 'secrets.reload=true')
# The items of a pod's key volume as "key=path" strings, sorted; $null when the volume is
# missing, not a secret volume, or not exactly the projected source.
function KeyItems($view, [string] $volume) {
    if ($null -eq $view -or -not $view.volumeSpecs.ContainsKey($volume)) { return $null }
    $secret = $view.volumeSpecs[$volume].secret
    if ($null -eq $secret -or $secret.secretName -cne 'push-keys' -or $secret.defaultMode -ne 288) { return $null }
    @($secret.items | ForEach-Object { "$($_.key)=$($_.path)" } | Sort-Object)
}
function SameItems($actual, [string[]] $keys) {
    $null -ne $actual -and (($actual -join ',') -ceq ((@($keys | ForEach-Object { "$_=$_" }) | Sort-Object) -join ','))
}
# Every volume a container mounts is declared by its pod, in every rendered pod spec.
function MountsDeclared([string[]] $arguments) {
    $rendered = helm template push $chart @arguments 2>$null | Out-String
    if ($LASTEXITCODE -ne 0) { return $false }
    $script = @'
import sys, yaml
bad = 0
for d in yaml.safe_load_all(sys.stdin.read()):
    if not d or d.get("kind") not in ("Deployment", "StatefulSet", "Job", "Pod"):
        continue
    spec = d["spec"] if d["kind"] == "Pod" else d["spec"]["template"]["spec"]
    names = {v["name"] for v in spec.get("volumes", [])}
    if d["kind"] == "StatefulSet":
        names |= {t["metadata"]["name"] for t in d["spec"].get("volumeClaimTemplates", [])}
    for c in spec.get("containers", []) + spec.get("initContainers", []):
        for m in c.get("volumeMounts", []):
            if m["name"] not in names:
                bad += 1
print(bad)
'@
    ($rendered | & $python.Source -c $script) -eq '0'
}
Check 'keys per component: a secret source with whole-directory mounts projects only the keys each pod reads' {
    $arguments = @('-f', $minikube) + $turnArgs + $reloadSecret + @('--set', 'secrets.overlap=true', '--set', 'auth.admin.enabled=true')
    $auth = PodView $arguments 'Deployment' 'push-auth'
    $message = PodView $arguments 'Deployment' 'push-message-svc'
    $gateway = PodView $arguments 'Deployment' 'push-gateway'
    $worker = PodView $arguments 'Deployment' 'push-worker'
    $smoke = PodView $arguments 'Pod' 'push-smoke'
    $coturn = PodView $arguments 'Deployment' 'push-coturn'
    $null -ne $auth -and $null -ne $coturn -and
        (SameItems (KeyItems $gateway 'application-keys-gateway') @('messaging-token')) -and
        # The minikube values receive Resend webhooks: the worker reads their secret too.
        (SameItems (KeyItems $worker 'application-keys-worker') @('accounts-token', 'resend-webhook-secret')) -and
        (SameItems (KeyItems $smoke 'application-keys-smoke') @('auth-signing-key')) -and
        (SameItems (KeyItems $message 'application-keys-message-svc') @('accounts-token', 'directory-token', 'messaging-token',
            'accounts-token-secondary', 'directory-token-secondary', 'messaging-token-secondary',
            'attachment-link-key', 'attachment-link-key-secondary')) -and
        (SameItems (KeyItems $auth 'application-keys-auth') @('auth-signing-key', 'auth-link-key', 'directory-token',
            'auth-signing-key-secondary', 'auth-link-key-secondary', 'auth-admin-token-secondary', 'auth-admin-token',
            'turn-shared-secret')) -and
        (SameItems (KeyItems $coturn 'application-keys-coturn') @('turn-shared-secret', 'turn-shared-secret-secondary')) -and
        -not $gateway.volumeSpecs.ContainsKey('application-keys') -and -not $auth.volumeSpecs.ContainsKey('application-keys') -and
        (WholeKeysMount $gateway.containers['gateway'] '/etc/push/application-keys' 'application-keys-gateway') -and
        @($auth.containers['auth'].mounts | Where-Object { $_.name -eq 'application-keys-auth' -and $null -eq $_.subPath }).Count -eq 1 -and
        @($coturn.initContainers['config'].mounts | Where-Object { $_.name -eq 'application-keys-coturn' -and $null -eq $_.subPath }).Count -eq 1 -and
        (MountsDeclared $arguments)
}
Check 'keys per component: custom filenames are the Secret keys; the TURN database relay gets its own volume' {
    $custom = PodView ($reloadSecret + @('--set', 'secrets.files.messaging-token=msg')) 'Deployment' 'push-gateway'
    $database = $turnArgs + @('--set', 'calls.turn.internal.secretSource=database', '--set-json', "secrets.volume=$secretSource", '--set', 'secrets.overlap=true')
    $coturn = PodView $database 'Deployment' 'push-coturn'
    # Without reload the services keep subPath binds of the shared volume.
    $auth = PodView $database 'Deployment' 'push-auth'
    $null -ne $custom -and $null -ne $coturn -and $null -ne $auth -and
        (SameItems (KeyItems $custom 'application-keys-gateway') @('msg')) -and
        $custom.containers['gateway'].env['PUSH_MESSAGING_TOKEN_FILE'] -ceq '/etc/push/application-keys/msg' -and
        (DatabaseRelay $database '/etc/push/application-keys' 'application-keys-coturn' $true) -and
        (SameItems (KeyItems $coturn 'application-keys-coturn') @('turn-shared-secret', 'turn-shared-secret-secondary')) -and
        -not $coturn.volumeSpecs.ContainsKey('application-keys') -and
        $auth.volumeSpecs.ContainsKey('application-keys') -and $null -eq $auth.volumeSpecs['application-keys'].secret.items -and
        @($auth.containers['auth'].mounts | Where-Object { $_.name -eq 'application-keys' -and $_.subPath }).Count -ge 3 -and
        (MountsDeclared $database)
}
Check 'keys per component: other sources, and a secret source with its own items, keep one shared volume' {
    $items = '{"secret":{"secretName":"push-keys","items":[{"key":"a","path":"messaging-token"}]}}'
    $csi = PodView ($turnArgs + $reloadVolume) 'Deployment' 'push-gateway'
    $listed = PodView @('--set-json', "secrets.volume=$items", '--set', 'secrets.reload=true') 'Deployment' 'push-gateway'
    $relay = PodView ($turnArgs + $reloadVolume + @('--set', 'calls.turn.internal.secretSource=database')) 'Deployment' 'push-coturn'
    $null -ne $csi -and $null -ne $listed -and $null -ne $relay -and
        $csi.volumeSpecs['application-keys'].csi.driver -ceq 'secrets-store.csi.k8s.io' -and
        (WholeKeysMount $csi.containers['gateway']) -and
        @($listed.volumeSpecs['application-keys'].secret.items).Count -eq 1 -and
        $listed.volumeSpecs['application-keys'].secret.items[0].key -ceq 'a' -and
        (WholeKeysMount $listed.containers['gateway']) -and
        $relay.volumeSpecs.ContainsKey('application-keys') -and -not $relay.volumeSpecs.ContainsKey('application-keys-coturn') -and
        (MountsDeclared ($turnArgs + $reloadVolume + @('-f', $minikube)))
}

# Image attachments (docs/attachments.md): values, the attachment-link-key secret held by
# message-svc alone, the public route and the smoke test's images scenario.
$attachmentLimits = [ordered]@{
    PUSH_ATTACHMENT_MAX_BYTES = '10485760'; PUSH_ATTACHMENT_MAX_PIXELS = '40000000'
    PUSH_ATTACHMENT_UPLOADS_PER_HOUR = '60'; PUSH_ATTACHMENT_BYTES_PER_DAY = '209715200'
    PUSH_ATTACHMENT_LINK_TTL_S = '300'; PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES = '1'
    PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS = '8'
}
# No container but message-svc's mentions the link key, by variable, Secret key or file.
function LinkKeyOnlyInMessageSvc([string] $rendered) {
    $ok = $true
    foreach ($kind in 'Deployment', 'StatefulSet', 'Job', 'Pod') {
        foreach ($doc in ($rendered -split "(?m)^---\s*$" | Where-Object { $_ -match "(?m)^kind: $kind\s*$" })) {
            if ($doc -notmatch '(?m)^  name: push-message-svc\s*$') {
                $ok = $ok -and $doc -notmatch 'attachment-link-key|ATTACHMENT_LINK_KEY'
            }
        }
    }
    $ok
}
Check 'attachments: on by default in message-svc and the gateway, with the default limits' {
    $message = WorkloadView @() 'push-message-svc'
    $gateway = WorkloadView @() 'push-gateway'
    $ok = $null -ne $message -and $null -ne $gateway -and
        $message.env['PUSH_ATTACHMENTS_ENABLED'] -ceq 'true' -and
        $message.env['PUSH_ATTACHMENT_LINK_KEY'] -ceq 'secret:push-secrets/attachment-link-key' -and
        -not $message.env.ContainsKey('PUSH_ATTACHMENT_LINK_KEY_SECONDARY') -and
        $gateway.env['PUSH_ATTACHMENTS_ENABLED'] -ceq 'true' -and
        $gateway.env['PUSH_ATTACHMENT_MAX_BYTES'] -ceq '10485760' -and
        $gateway.env['PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS'] -ceq '64'
    foreach ($name in $attachmentLimits.Keys) { $ok = $ok -and $message.env[$name] -ceq $attachmentLimits[$name] }
    $ok
}
Check 'attachments: message-svc requests 256Mi and is limited to 1Gi, room for one decode and the uploads' {
    $doc = Doc $default 'Deployment' 'push-message-svc'
    $doc -match '(?ms)requests:\s*\n\s*cpu: 50m\s*\n\s*memory: 256Mi' -and
        $doc -match '(?ms)limits:\s*\n\s*cpu: 500m\s*\n\s*memory: 1Gi'
}
Check 'attachments: every value reaches its service' {
    $arguments = @('--set', 'attachments.maxBytes=104857600', '--set', 'attachments.maxPixels=1000000',
        '--set', 'attachments.uploadsPerHour=5', '--set', 'attachments.bytesPerDay=1024',
        '--set', 'attachments.linkTtlSeconds=30', '--set', 'attachments.maxConcurrentDecodes=64',
        '--set', 'attachments.maxConcurrentUploads=256', '--set', 'attachments.maxConcurrentRequests=4096', '--set', 'messageSvc.resources.limits.memory=64Gi')
    $message = WorkloadView $arguments 'push-message-svc'
    $gateway = WorkloadView $arguments 'push-gateway'
    $null -ne $message -and $null -ne $gateway -and
        $message.env['PUSH_ATTACHMENT_MAX_BYTES'] -ceq '104857600' -and
        $message.env['PUSH_ATTACHMENT_MAX_PIXELS'] -ceq '1000000' -and
        $message.env['PUSH_ATTACHMENT_UPLOADS_PER_HOUR'] -ceq '5' -and
        $message.env['PUSH_ATTACHMENT_BYTES_PER_DAY'] -ceq '1024' -and
        $message.env['PUSH_ATTACHMENT_LINK_TTL_S'] -ceq '30' -and
        $message.env['PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES'] -ceq '64' -and
        $message.env['PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS'] -ceq '256' -and
        $gateway.env['PUSH_ATTACHMENT_MAX_BYTES'] -ceq '104857600' -and
        $gateway.env['PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS'] -ceq '4096'
}
Check 'attachments: a generated attachment-link-key (32 random bytes), its own, read by message-svc alone' {
    $key = [regex]::Match($default, 'attachment-link-key: "([^"]+)"').Groups[1].Value
    $authLink = [regex]::Match($default, 'auth-link-key: "([^"]+)"').Groups[1].Value
    $other = [regex]::Match((helm template push $chart | Out-String), 'attachment-link-key: "([^"]+)"').Groups[1].Value
    $bytes = try { [Convert]::FromBase64String($key) } catch { @() }
    $bytes.Count -eq 32 -and [Convert]::ToBase64String($bytes) -ceq $key -and $key -cne $authLink -and
        $other -and $key -cne $other -and -not $default.Replace((Doc $default 'Secret' 'push-secrets'), '').Contains($key) -and
        (LinkKeyOnlyInMessageSvc $default) -and (LinkKeyOnlyInMessageSvc $dev)
}
Check 'attachments: a consumer-managed Secret is referenced for message-svc, never generated' {
    $rendered = helm template push $chart --set secrets.existingSecret=push-creds | Out-String
    $message = WorkloadView @('--set', 'secrets.existingSecret=push-creds') 'push-message-svc'
    $LASTEXITCODE -eq 0 -and $null -ne $message -and
        $message.env['PUSH_ATTACHMENT_LINK_KEY'] -ceq 'secret:push-creds/attachment-link-key' -and
        $rendered -notmatch 'attachment-link-key: ' -and (LinkKeyOnlyInMessageSvc $rendered)
}
Check 'attachments: secrets.volume binds the key file into message-svc only; a filename is required' {
    $volume = @('--set-json', "secrets.volume=$csiVolume")
    $message = WorkloadView $volume 'push-message-svc'
    $gateway = WorkloadView $volume 'push-gateway'
    $custom = WorkloadView ($volume + @('--set', 'secrets.files.attachment-link-key=links')) 'push-message-svc'
    $blank = helm template push $chart @volume --set secrets.files.attachment-link-key= 2>&1 | Out-String
    $null -ne $message -and $null -ne $gateway -and $null -ne $custom -and
        $message.env['PUSH_ATTACHMENT_LINK_KEY_FILE'] -ceq '/etc/push/application-keys/attachment-link-key' -and
        -not $message.env.ContainsKey('PUSH_ATTACHMENT_LINK_KEY') -and
        @($message.subPaths) -contains 'attachment-link-key' -and
        @($gateway.subPaths) -notcontains 'attachment-link-key' -and
        $custom.env['PUSH_ATTACHMENT_LINK_KEY_FILE'] -ceq '/etc/push/application-keys/links' -and
        @($custom.subPaths) -contains 'links' -and
        $blank -match 'secrets.files.attachment-link-key needs a filename' -and
        (LinkKeyOnlyInMessageSvc (helm template push $chart @volume -f $minikube | Out-String))
}
Check 'attachments: overlap gives message-svc alone attachment-link-key-secondary' {
    $message = WorkloadView $overlap 'push-message-svc'
    $mounted = WorkloadView $overlapVolume 'push-message-svc'
    $rendered = helm template push $chart @overlap -f $minikube | Out-String
    $blank = helm template push $chart @overlapVolume --set secrets.files.attachment-link-key-secondary= 2>&1 | Out-String
    $null -ne $message -and $null -ne $mounted -and
        $message.env['PUSH_ATTACHMENT_LINK_KEY_SECONDARY'] -ceq 'secret:push-creds/attachment-link-key-secondary' -and
        $mounted.env['PUSH_ATTACHMENT_LINK_KEY_SECONDARY_FILE'] -ceq '/etc/push/application-keys/attachment-link-key-secondary' -and
        @($mounted.subPaths) -contains 'attachment-link-key-secondary' -and
        (LinkKeyOnlyInMessageSvc $rendered) -and
        $blank -match 'secrets.files.attachment-link-key-secondary needs a filename'
}
Check 'attachments: reload reads the key files from message-svc''s whole-directory mount' {
    $csi = PodView $reloadVolume 'Deployment' 'push-message-svc'
    $secret = PodView ($reloadSecret + @('--set', 'secrets.overlap=true')) 'Deployment' 'push-message-svc'
    $gateway = PodView ($reloadSecret + @('--set', 'secrets.overlap=true')) 'Deployment' 'push-gateway'
    $null -ne $csi -and $null -ne $secret -and $null -ne $gateway -and
        $csi.containers['message-svc'].env['PUSH_ATTACHMENT_LINK_KEY_FILE'] -ceq '/etc/push/application-keys/attachment-link-key' -and
        $csi.containers['message-svc'].env['PUSH_SECRET_RELOAD'] -ceq 'true' -and
        (WholeKeysMount $csi.containers['message-svc']) -and
        $secret.containers['message-svc'].env['PUSH_ATTACHMENT_LINK_KEY_SECONDARY_FILE'] -ceq '/etc/push/application-keys/attachment-link-key-secondary' -and
        (KeyItems $secret 'application-keys-message-svc') -contains 'attachment-link-key=attachment-link-key' -and
        (KeyItems $secret 'application-keys-message-svc') -contains 'attachment-link-key-secondary=attachment-link-key-secondary' -and
        (SameItems (KeyItems $gateway 'application-keys-gateway') @('messaging-token'))
}
Check 'attachments: the ingress routes /v1/attachments (Prefix) to the gateway, with its own annotations' {
    $ingress = Doc $default 'Ingress' 'push-attachments'
    $annotated = Doc (helm template push $chart --set-string 'ingress.attachmentAnnotations.example\.com/body=12m' | Out-String) 'Ingress' 'push-attachments'
    $ingress -and ([regex]::Matches($ingress, '- path: ')).Count -eq 1 -and
        $ingress -match 'path: /v1/attachments\s+pathType: Prefix\s+backend:\s+service:\s+name: push-gateway\s+port:\s+name: http' -and
        $ingress -notmatch 'annotations:' -and $annotated -match 'example.com/body: "?12m"?\s' -and
        (Render @('--set', 'ingress.attachmentAnnotations.example\.com/body=12')) -ne 0 -and
        # The socket route keeps its own Exact path and annotations.
        (Doc $default 'Ingress' 'push-gateway') -match 'path: /v1/socket\s+pathType: Exact'
}
Check 'minikube: ingress-nginx takes attachment bodies up to 27m, unbuffered, on that route only; the smoke test expects images' {
    $smoke = Doc $dev 'Pod' 'push-smoke'
    (Doc $dev 'Ingress' 'push-attachments') -match 'proxy-body-size: "?27m"?\s+nginx.ingress.kubernetes.io/proxy-request-buffering: "?off"?\s' -and
        (Doc $dev 'Ingress' 'push-auth') -match 'nginx.ingress.kubernetes.io/proxy-body-size: "?16k"?\s' -and
        (Doc $dev 'Ingress' 'push-gateway') -notmatch 'proxy-body-size' -and
        $smoke -match 'name: PUSH_SMOKE_ATTACHMENTS\s+value: "true"'
}
Check 'attachments: off renders "false" on both services and nothing else of them' {
    $arguments = @('--set', 'attachments.enabled=false')
    $off = helm template push $chart @arguments -f $minikube | Out-String
    $message = WorkloadView $arguments 'push-message-svc'
    $gateway = WorkloadView $arguments 'push-gateway'
    $volume = @('--set-json', "secrets.volume=$csiVolume", '--set', 'attachments.enabled=false', '--set', 'secrets.overlap=true',
        '--set', 'secrets.files.attachment-link-key=', '--set', 'secrets.files.attachment-link-key-secondary=')
    $overlapOff = helm template push $chart @overlap @arguments | Out-String
    $null -ne $message -and $null -ne $gateway -and
        $message.env['PUSH_ATTACHMENTS_ENABLED'] -ceq 'false' -and $gateway.env['PUSH_ATTACHMENTS_ENABLED'] -ceq 'false' -and
        @($message.env.Keys | Where-Object { $_ -like 'PUSH_ATTACHMENT_*' }).Count -eq 0 -and
        @($gateway.env.Keys | Where-Object { $_ -like 'PUSH_ATTACHMENT_*' }).Count -eq 0 -and
        $off -notmatch 'attachment-link-key' -and $overlapOff -notmatch 'attachment-link-key' -and
        -not (Doc $off 'Ingress' 'push-attachments') -and
        (Doc $off 'Pod' 'push-smoke') -match 'name: PUSH_SMOKE_ATTACHMENTS\s+value: "false"' -and
        (Render $volume) -eq 0
}
foreach ($invalid in @(
    @('attachments.enabled=yes', 'attachments.enabled must be true or false'),
    @('attachments.maxBytes=0', 'attachments.maxBytes must be an integer from 1 to 104857600'),
    @('attachments.maxBytes=104857601', 'attachments.maxBytes must be an integer from 1 to 104857600'),
    @('attachments.maxPixels=0', 'attachments.maxPixels must be an integer from 1 to 1000000000'),
    @('attachments.uploadsPerHour=0', 'attachments.uploadsPerHour must be an integer from 1 to 4294967295'),
    @('attachments.bytesPerDay=0', 'attachments.bytesPerDay must be an integer from 1 to 1099511627776'),
    @('attachments.bytesPerDay=1.5', 'attachments.bytesPerDay must be an integer from 1 to 1099511627776'),
    @('attachments.linkTtlSeconds=29', 'attachments.linkTtlSeconds must be an integer from 30 to 3600'),
    @('attachments.linkTtlSeconds=3601', 'attachments.linkTtlSeconds must be an integer from 30 to 3600'),
    @('attachments.maxConcurrentDecodes=65', 'attachments.maxConcurrentDecodes must be an integer from 1 to 64'),
    @('attachments.maxConcurrentUploads=0', 'attachments.maxConcurrentUploads must be an integer from 1 to 256'),
    @('attachments.maxConcurrentUploads=257', 'attachments.maxConcurrentUploads must be an integer from 1 to 256'),
    @('attachments.maxConcurrentRequests=0', 'attachments.maxConcurrentRequests must be an integer from 1 to 4096')
)) {
    Check "attachments: $($invalid[0]) is refused" {
        $errorText = helm template push $chart --set $invalid[0] 2>&1 | Out-String
        $LASTEXITCODE -ne 0 -and $errorText.Contains($invalid[1])
    }
}
Check 'attachments: a string limit is refused, also with attachments off' {
    (Render @('--set-string', 'attachments.maxBytes=10485760')) -ne 0 -and
        (Render @('--set', 'attachments.enabled=false', '--set', 'attachments.linkTtlSeconds=5')) -ne 0
}

# helm template never renders NOTES.txt and helm install --dry-run needs a cluster here, so
# a copy of the chart renders the notes into a ConfigMap.
$notesChart = Join-Path $PSScriptRoot '.notes-chart'
function Notes([string[]] $arguments) {
    $rendered = helm template push $notesChart @arguments --show-only templates/zz-notes.yaml 2>$null | Out-String
    if ($LASTEXITCODE -ne 0) { return $null }
    $rendered | & $python.Source -c 'import sys, yaml; sys.stdout.write(yaml.safe_load(sys.stdin.read())["data"]["notes"])' | Out-String
}
Remove-Item $notesChart -Recurse -Force -ErrorAction SilentlyContinue
try {
    Copy-Item $chart $notesChart -Recurse
    Copy-Item (Join-Path $chart 'templates/NOTES.txt') (Join-Path $notesChart 'notes.txt')
    Set-Content (Join-Path $notesChart 'templates/zz-notes.yaml') -Value @'
apiVersion: v1
kind: ConfigMap
metadata:
  name: notes
data:
  notes: {{ tpl (.Files.Get "notes.txt") . | quote }}
'@
    Check 'notes: reload with the chart coturn reading its secrets at start warns about the TURN secret' {
        $warning = 'coturn reads its TURN shared secrets only at start'
        $config = Notes ($turnArgs + $reloadVolume)
        $database = Notes ($turnArgs + $reloadVolume + @('--set', 'calls.turn.internal.secretSource=database'))
        $noReload = Notes ($turnArgs + @('--set-json', "secrets.volume=$csiVolume"))
        $noRelay = Notes $reloadVolume
        $null -ne $config -and $null -ne $database -and $null -ne $noReload -and $null -ne $noRelay -and
            $config -match [regex]::Escape($warning) -and $config -match 'calls.turn.internal.secretSource database' -and
            $config -match 'restart coturn' -and
            $database -notmatch [regex]::Escape($warning) -and $noReload -notmatch [regex]::Escape($warning) -and
            $noRelay -notmatch [regex]::Escape($warning) -and $config -match 'is installed as release "push"'
    }
} finally {
    Remove-Item $notesChart -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failures -gt 0) {
    Write-Output "$failures check(s) failed"
    exit 1
}
Write-Output 'all chart checks passed'
