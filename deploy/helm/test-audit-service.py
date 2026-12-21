"""The audit sink writer in the chart (auditService): push-audit's Deployment, its
ServiceAccount and NetworkPolicy, the drain role and the hot database step of the migration Job, the settings that
message-svc mounts, and the refusals. Off, the render is the default one.

Renders without a kubeconfig and never prints rendered output. Synthetic values only.

    python deploy/helm/test-audit-service.py
"""

import copy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

import yaml

HELM = Path(__file__).resolve().parent
CHART = HELM / "push-messenger"

AUDIT = {
    "enabled": True,
    "attachments": "hash",
    "retention": {"days": 365, "deletedAccountDays": 365},
    "sink": {"primary": {"type": "immutableBlob", "provider": "azure",
                         "container": "audit-trail", "keyRef": "audit-trail-key"}},
}
SERVICE = {
    "enabled": True,
    "preview": True,
    "archiveUrl": "file:///var/lib/push-audit/archive",
    "stagingUrl": "https://account.blob.core.windows.net/audit-staging/push",
    "unlockedArchive": True,
    "volume": {"persistentVolumeClaim": {"claimName": "audit-data"}},
    "key": {"secretName": "audit-trail-key"},
}


def entra():
    """External PostgreSQL with Entra ID, the migration Job, egress and push-audit on."""
    return {
        "secrets": {"existingSecret": "consumer-credentials"},
        "postgres": {"enabled": False, "external": {
            "host": "db.example.test",
            "users": {"messageSvc": "message-svc", "auth": "auth", "worker": "worker",
                      "migrate": "migrate", "audit": "audit-drain"}}},
        "migrations": {"job": {"enabled": True}},
        "azure": {"workloadIdentity": {"clientIds": {
            "auth": "id-auth", "messageSvc": "id-message", "worker": "id-worker",
            "migrate": "id-migrate", "audit": "id-audit"}}},
        "networkPolicy": {"egress": {"enabled": True, "postgresCidrs": ["10.1.0.4/32"],
                                     "httpsCidrs": ["10.2.0.0/16"]}},
        "audit": copy.deepcopy(AUDIT),
        "auditService": copy.deepcopy(SERVICE),
    }


def render(values, error=None):
    with tempfile.TemporaryDirectory(dir=HELM, prefix=".audit-service-") as directory:
        path = Path(directory) / "values.json"
        path.write_text(json.dumps(values), encoding="utf-8")
        env = dict(os.environ, KUBECONFIG=str(Path(directory) / "absent"))
        result = subprocess.run(
            ["helm", "template", "trail", str(CHART), "-f", str(path)],
            env=env, text=True, capture_output=True, timeout=60, check=False,
        )
    if error is not None:
        assert result.returncode != 0, "invalid values rendered: " + error
        assert error in result.stderr, f"missing error {error!r}: {result.stderr.strip()[-300:]}"
        return []
    assert result.returncode == 0, "helm template failed: " + result.stderr.strip()[-300:]
    return [doc for doc in yaml.safe_load_all(result.stdout) if doc]


def find(docs, kind, name):
    found = [doc for doc in docs if doc["kind"] == kind and doc["metadata"]["name"] == name]
    return found[0] if found else None


def env_of(container):
    return {item["name"]: item.get("value", item.get("valueFrom")) for item in container["env"]}


def check_deployment(docs):
    deployment = find(docs, "Deployment", "trail-audit")
    assert deployment["spec"]["replicas"] == 1
    pod = deployment["spec"]["template"]["spec"]
    assert pod["serviceAccountName"] == "trail-audit"
    assert pod["automountServiceAccountToken"] is False
    container = pod["containers"][0]
    assert container["image"] == "push-messenger/audit:dev"
    assert container["securityContext"]["readOnlyRootFilesystem"] is True
    assert "ports" not in container and "readinessProbe" not in container, "no admin, no port"
    env = env_of(container)
    assert env == {
        "PUSH_AUDIT_CONFIG_FILE": "/etc/push/audit/audit.json",
        "PUSH_AUDIT_PREVIEW": "1",
        "PUSH_POSTGRES_AUTH": "azure-entra",
        "PUSH_MESSAGING_DATABASE_HOST": "db.example.test",
        "PUSH_MESSAGING_DATABASE_PORT": "5432",
        "PUSH_MESSAGING_DATABASE_NAME": "push_messaging",
        "PUSH_MESSAGING_DATABASE_USER": "audit-drain",
        "PUSH_AUDIT_HOT_DATABASE_HOST": "db.example.test",
        "PUSH_AUDIT_HOT_DATABASE_PORT": "5432",
        "PUSH_AUDIT_HOT_DATABASE_NAME": "push_audit",
        "PUSH_AUDIT_HOT_DATABASE_USER": "audit-drain",
        "PUSH_AUDIT_ARCHIVE_URL": SERVICE["archiveUrl"],
        "PUSH_AUDIT_STAGING_URL": SERVICE["stagingUrl"],
        "PUSH_AUDIT_KEY_PROVIDER": "local",
        "PUSH_AUDIT_KEY_FILE": "/etc/push/audit-key/audit-trail-key",
        "PUSH_AUDIT_UNLOCKED_ARCHIVE": "1",
    }, env
    mounts = {mount["name"]: mount["mountPath"] for mount in container["volumeMounts"]}
    assert mounts["audit-data"] == "/var/lib/push-audit"
    assert mounts["audit-exports"] == "/var/push-audit-exports"
    volumes = {volume["name"]: volume for volume in pod["volumes"]}
    assert volumes["audit-exports"] == {"name": "audit-exports", "emptyDir": {}}
    assert volumes["audit-settings"]["configMap"]["name"] == "trail-audit"
    assert volumes["audit-data"]["persistentVolumeClaim"] == {"claimName": "audit-data"}
    assert volumes["audit-trail-key"]["secret"] == {
        "secretName": "audit-trail-key", "defaultMode": 0o440,
        "items": [{"key": "audit-trail-key", "path": "audit-trail-key"}]}
    labels = deployment["spec"]["template"]["metadata"]["labels"]
    assert labels["azure.workload.identity/use"] == "true"
    account = find(docs, "ServiceAccount", "trail-audit")
    assert account["metadata"]["annotations"]["azure.workload.identity/client-id"] == "id-audit"
    assert account["automountServiceAccountToken"] is False
    return deployment


def check_policy(docs):
    policies = [doc for doc in docs if doc["kind"] == "NetworkPolicy"]
    names = {doc["metadata"]["name"] for doc in policies}
    assert "trail-audit" in names and len(policies) == 7, names
    spec = find(docs, "NetworkPolicy", "trail-audit")["spec"]
    assert spec["ingress"] == [], "push-audit serves nothing without the admin listener"
    targets = [rule["to"][0] for rule in spec["egress"][1:]]
    assert targets == [{"ipBlock": {"cidr": "10.1.0.4/32"}}, {"ipBlock": {"cidr": "10.2.0.0/16"}}]


ADMIN = {
    "enabled": True,
    "tokenSecretKey": "audit-admin-token",
    "entra": {"clientId": "11111111-0000-4000-8000-000000000001",
              "tenants": "33333333-0000-4000-8000-000000000003"},
}


def admin_values(**change):
    values = entra()
    values["auditService"]["admin"] = {**copy.deepcopy(ADMIN), **change}
    return values


def check_admin():
    """The admin listener: env, port, its own Service and the policy that limits who calls."""
    docs = render(admin_values(requireEntra=True))
    pod = find(docs, "Deployment", "trail-audit")["spec"]["template"]["spec"]
    container = pod["containers"][0]
    env = env_of(container)
    assert env["PUSH_AUDIT_ADMIN_ADDR"] == "0.0.0.0:8090"
    assert env["PUSH_AUDIT_ADMIN_TOKEN"] == {"secretKeyRef": {
        "name": "consumer-credentials", "key": "audit-admin-token"}}
    assert env["PUSH_AUDIT_ADMIN_ENTRA_CLIENT_ID"] == ADMIN["entra"]["clientId"]
    assert env["PUSH_AUDIT_ADMIN_ENTRA_ALLOWED_TENANTS"] == ADMIN["entra"]["tenants"]
    assert env["PUSH_AUDIT_ADMIN_ENTRA_REQUIRED_ROLE"] == "Audit.Admin"
    assert env["PUSH_AUDIT_ADMIN_TOKEN_DISABLED"] == "true"
    assert container["ports"] == [{"name": "admin", "containerPort": 8090}]
    service = find(docs, "Service", "trail-audit-admin")
    assert service["spec"]["type"] == "ClusterIP"
    assert service["spec"]["ports"] == [{"name": "admin", "port": 8090, "targetPort": "admin"}]
    assert service["spec"]["selector"] == deployment_selector(docs)
    spec = find(docs, "NetworkPolicy", "trail-audit")["spec"]
    assert spec["ingress"] == [{
        "ports": [{"protocol": "TCP", "port": 8090}],
        "from": [{"podSelector": {"matchLabels": {"push.io/audit-admin-client": "true"}}}]}]
    assert len([doc for doc in docs if doc["kind"] == "NetworkPolicy"]) == 7
    ingresses = [doc for doc in docs if doc["kind"] == "Ingress"]
    assert ingresses and "audit" not in json.dumps(ingresses), "no Ingress routes the admin port"
    entra_only = admin_values(tokenSecretKey="")
    env = env_of(find(render(entra_only), "Deployment", "trail-audit")
                 ["spec"]["template"]["spec"]["containers"][0])
    assert "PUSH_AUDIT_ADMIN_TOKEN" not in env and "PUSH_AUDIT_ADMIN_TOKEN_DISABLED" not in env
    token_only = admin_values(entra={"clientId": "", "tenants": "", "requiredRole": "Audit.Admin"},
                              port=9000)
    docs = render(token_only)
    env = env_of(find(docs, "Deployment", "trail-audit")["spec"]["template"]["spec"]["containers"][0])
    assert env["PUSH_AUDIT_ADMIN_ADDR"] == "0.0.0.0:9000"
    assert not any(name.startswith("PUSH_AUDIT_ADMIN_ENTRA") for name in env)
    assert find(docs, "Service", "trail-audit-admin")["spec"]["ports"][0]["port"] == 9000


def deployment_selector(docs):
    return find(docs, "Deployment", "trail-audit")["spec"]["selector"]["matchLabels"]


def check_exports_volume():
    """The packages go to a volume of the consumer, or to an emptyDir that a restart empties."""
    values = entra()
    values["auditService"]["exports"] = {"volume": {"persistentVolumeClaim": {"claimName": "exports"}}}
    pod = find(render(values), "Deployment", "trail-audit")["spec"]["template"]["spec"]
    volumes = {volume["name"]: volume for volume in pod["volumes"]}
    assert volumes["audit-exports"]["persistentVolumeClaim"] == {"claimName": "exports"}


def check_message_svc(docs, deployment):
    message = find(docs, "Deployment", "trail-message-svc")
    container = message["spec"]["template"]["spec"]["containers"][0]
    env = env_of(container)
    assert env["PUSH_AUDIT_CONFIG_FILE"] == "/etc/push/audit/audit.json"
    assert env["PUSH_AUDIT_PREVIEW"] == "1"
    mounts = {mount["name"]: mount["mountPath"] for mount in container["volumeMounts"]}
    assert mounts["audit-settings"] == "/etc/push/audit"
    payload = find(docs, "ConfigMap", "trail-audit")["data"]["audit.json"]
    digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()
    for owner in (message, deployment):
        annotations = owner["spec"]["template"]["metadata"]["annotations"]
        assert annotations["push-messenger/audit-settings"] == digest
    job = find(docs, "Job", "trail-migrate")["spec"]["template"]["spec"]
    step = next(c for c in job["initContainers"] if c["name"] == "message-svc")
    assert env_of(step)["PUSH_AUDIT_DRAIN_ROLE"] == "audit-drain"


def check_variants():
    password = entra()
    password["postgres"]["external"]["auth"] = "password"
    password["migrations"]["job"]["enabled"] = False
    password["auditService"]["key"] = {"provider": "azure-key-vault",
                                       "id": "https://vault.example.test/keys/trail/1",
                                       "unwrapIds": "https://vault.example.test/keys/old/1"}
    docs = render(password)
    pod = find(docs, "Deployment", "trail-audit")["spec"]["template"]["spec"]
    env = env_of(pod["containers"][0])
    assert env["PUSH_MESSAGING_DATABASE_URL"] == {"secretKeyRef": {
        "name": "consumer-credentials", "key": "audit-database-url"}}
    assert env["PUSH_AUDIT_HOT_DATABASE_URL"] == {"secretKeyRef": {
        "name": "consumer-credentials", "key": "audit-hot-database-url"}}
    init = pod["initContainers"][0]
    assert init["name"] == "hot-migrate" and init["args"] == ["migrate"]
    assert init["image"] == "push-messenger/audit:dev"
    assert env_of(init) == {"PUSH_DATABASE_URL": {"secretKeyRef": {
        "name": "consumer-credentials", "key": "audit-hot-owner-url"}}}
    assert env["PUSH_AUDIT_KEY_ID"] == "https://vault.example.test/keys/trail/1"
    assert env["PUSH_AUDIT_KEY_UNWRAP_IDS"] == "https://vault.example.test/keys/old/1"
    assert env["PUSH_AUDIT_UNLOCKED_ARCHIVE"] == "1"
    assert "PUSH_AUDIT_KEY_FILE" not in env
    assert "audit-trail-key" not in {volume["name"] for volume in pod["volumes"]}
    secondary = entra()
    secondary["auditService"]["key"]["secondary"] = True
    pod = find(render(secondary), "Deployment", "trail-audit")["spec"]["template"]["spec"]
    assert env_of(pod["containers"][0])["PUSH_AUDIT_KEY_FILE_SECONDARY"] == \
        "/etc/push/audit-key/audit-trail-key-secondary"


def check_hot(docs):
    """The hot database is migrated by its own step of the Job, after message-svc."""
    job = find(docs, "Job", "trail-migrate")["spec"]["template"]["spec"]
    names = [step["name"] for step in job["initContainers"]] + [c["name"] for c in job["containers"]]
    assert names == ["message-svc", "audit-hot", "auth", "worker"], names
    step = next(c for c in job["initContainers"] if c["name"] == "audit-hot")
    assert step["image"] == "push-messenger/audit:dev" and step["args"] == ["migrate"]
    env = env_of(step)
    assert env["PUSH_DATABASE_NAME"] == "push_audit" and env["PUSH_DATABASE_USER"] == "migrate"
    assert env["PUSH_DATABASE_HOST"] == "db.example.test"
    pod = find(docs, "Deployment", "trail-audit")["spec"]["template"]["spec"]
    assert "initContainers" not in pod, "Entra migrates in the Job"
    off = entra()
    off["audit"]["hot"] = {"backend": "none"}
    docs = render(off)
    pod = find(docs, "Deployment", "trail-audit")["spec"]["template"]["spec"]
    assert not any(name.startswith("PUSH_AUDIT_HOT") for name in env_of(pod["containers"][0]))
    job = find(docs, "Job", "trail-migrate")["spec"]["template"]["spec"]
    assert [step["name"] for step in job["initContainers"]] == ["message-svc", "auth"]


def check_refusals():
    def refused(change, error):
        values = entra()
        change(values)
        render(values, error)
    refused(lambda v: v["auditService"].update(preview=False), "auditService.preview true")
    refused(lambda v: v["auditService"].update(enabled="true"), "auditService.enabled must be a boolean")
    refused(lambda v: v.update(audit={"enabled": False}), "push-audit has nothing to do")
    refused(lambda v: v["auditService"].update(archiveUrl=""), "auditService.archiveUrl is required")
    refused(lambda v: v["auditService"].update(archiveUrl="gs://bucket/trail"),
            "GCS sink not implemented yet")
    refused(lambda v: v["auditService"].update(archiveUrl="https://files.example/trail"),
            "an https:// archive must be an Azure container")
    refused(lambda v: v["auditService"].update(unlockedArchive=False), "cannot be locked")
    refused(lambda v: v["auditService"].update(volume={}), "set auditService.volume")
    refused(lambda v: v["auditService"].update(archiveUrl="file:///etc/trail"),
            "under file:///var/lib/push-audit/")
    refused(lambda v: v["auditService"].update(stagingUrl="s3://user:secret@bucket/x"),
            "auditService.stagingUrl must be an s3://")
    refused(lambda v: v["auditService"].update(stagingUrl=SERVICE["archiveUrl"] + "/"),
            "must differ from auditService.archiveUrl")
    refused(lambda v: v["auditService"].update(key={"provider": "vault"}),
            "auditService.key.provider must be")
    refused(lambda v: v["auditService"].update(key={"secretName": ""}),
            "auditService.key.secretName must name")
    refused(lambda v: v["auditService"].update(key={"provider": "aws-kms"}),
            "auditService.key.id is required")
    refused(lambda v: v["migrations"]["job"].update(enabled=False), "needs migrations.job.enabled")
    for key, user in [("messageSvc", "message-svc"), ("auth", "auth"), ("worker", "worker"),
                      ("migrate", "migrate")]:
        refused(lambda v, user=user: v["postgres"]["external"]["users"].update(audit=user),
                f"must be its own role, not postgres.external.users.{key}")
    for key, identity in [("auth", "id-auth"), ("messageSvc", "id-message"),
                          ("worker", "id-worker"), ("migrate", "id-migrate")]:
        refused(lambda v, identity=identity:
                v["azure"]["workloadIdentity"]["clientIds"].update(audit=identity),
                f"must be its own identity, not azure.workloadIdentity.clientIds.{key}")
    refused(lambda v: v["azure"]["workloadIdentity"]["clientIds"].update(
        gateway="id-audit"), "not azure.workloadIdentity.clientIds.gateway")
    refused(lambda v: v["azure"]["workloadIdentity"]["clientIds"].update(audit=""),
            "azure.workloadIdentity.clientIds.audit")
    refused(lambda v: v["audit"].update(hot={"backend": "tables", "tables": {"account": "audit"}}),
            "audit.hot.backend tables is not implemented yet")
    refused(lambda v: v["audit"].update(hot={"postgres": {"database": "push_messaging"}}),
            "audit.hot.postgres.database must differ")
    refused(lambda v: v["audit"].update(hot={"postgres": {"host": "other.example.test"}}),
            "audit.hot.postgres.host is not supported")
    refused(lambda v: v.update(postgres={"enabled": True}), "needs an external PostgreSQL")


COPIES = {
    "attachments": {
        "enabled": True,
        "store": {"type": "objectStore", "objectStore": {
            "url": "https://account.blob.core.windows.net/attachments"}},
        "encryption": {"keyProvider": "azure-key-vault",
                       "keyId": "https://vault.vault.azure.net/keys/attachments"},
    },
}


def check_attachment_copies():
    """With bytes, push-audit gets the attachment store and key settings to copy from."""
    values = entra()
    values["audit"]["attachments"] = "bytes"
    values.update(copy.deepcopy(COPIES))
    env = env_of(find(render(values), "Deployment", "trail-audit")
                 ["spec"]["template"]["spec"]["containers"][0])
    assert env["PUSH_ATTACHMENT_STORE_URL"] == COPIES["attachments"]["store"]["objectStore"]["url"]
    assert env["PUSH_ATTACHMENT_KEY_PROVIDER"] == "azure-key-vault"
    assert env["PUSH_ATTACHMENT_KEY_ID"] == COPIES["attachments"]["encryption"]["keyId"]
    hashed = entra()
    hashed.update(copy.deepcopy(COPIES))
    env = env_of(find(render(hashed), "Deployment", "trail-audit")
                 ["spec"]["template"]["spec"]["containers"][0])
    assert not any(name.startswith("PUSH_ATTACHMENT") for name in env), "hash mode needs no key"
    hashed["auditService"]["attachments"] = {"drainLeftoverCopies": True}
    env = env_of(find(render(hashed), "Deployment", "trail-audit")
                 ["spec"]["template"]["spec"]["containers"][0])
    assert env["PUSH_ATTACHMENT_STORE_URL"], "leftover copies are still made on request"
    volume = copy.deepcopy(hashed)
    volume["attachments"]["store"]["objectStore"] = {"url": "file:///data", "volume": {
        "persistentVolumeClaim": {"claimName": "bytes"}}, "mountPath": "/attachment-bytes"}
    render(volume, "drainLeftoverCopies needs attachments.enabled")
    on_volume = copy.deepcopy(volume)
    on_volume["auditService"]["attachments"] = {"drainLeftoverCopies": False}
    on_volume["audit"]["attachments"] = "bytes"
    render(on_volume, "not a volume")
    plain = entra()
    env = env_of(find(render(plain), "Deployment", "trail-audit")
                 ["spec"]["template"]["spec"]["containers"][0])
    assert not any(name.startswith("PUSH_ATTACHMENT") for name in env), "no object store"
    refused = entra()
    refused["audit"]["attachments"] = "bytes"
    render(refused, "audit.attachments bytes needs attachments.enabled")


def metrics_values(**change):
    values = entra()
    values["auditService"]["metrics"] = {"enabled": True, **change}
    return values


def check_metrics():
    """The metrics listener: env, port and the policy that limits who scrapes."""
    docs = render(metrics_values(port=9100))
    container = find(docs, "Deployment", "trail-audit")["spec"]["template"]["spec"]["containers"][0]
    assert env_of(container)["PUSH_AUDIT_METRICS_ADDR"] == "0.0.0.0:9100"
    assert container["ports"] == [{"name": "metrics", "containerPort": 9100}]
    spec = find(docs, "NetworkPolicy", "trail-audit")["spec"]
    assert spec["ingress"] == [{
        "ports": [{"protocol": "TCP", "port": 9100}],
        "from": [{"podSelector": {"matchLabels": {"push.io/audit-metrics-scraper": "true"}}}]}]
    assert find(docs, "Service", "trail-audit-admin") is None, "metrics need no Service"
    both = admin_values()
    both["auditService"]["metrics"] = {"enabled": True, "port": 9090}
    ports = find(render(both), "Deployment", "trail-audit")["spec"]["template"]["spec"]["containers"][0]["ports"]
    assert [port["name"] for port in ports] == ["admin", "metrics"]
    off = find(render(entra()), "Deployment", "trail-audit")["spec"]["template"]["spec"]["containers"][0]
    assert "PUSH_AUDIT_METRICS_ADDR" not in env_of(off)


def check_metrics_refusals():
    render(metrics_values(port=80), "auditService.metrics.port must be")
    render(metrics_values(port=8081), "auditService.metrics.port must be")
    render(metrics_values(enabled="yes"), "auditService.metrics.enabled must be a boolean")
    clash = admin_values()
    clash["auditService"]["metrics"] = {"enabled": True, "port": 8090}
    render(clash, "auditService.metrics.port must be")

def check_admin_refusals():
    def refused(values, error):
        render(values, error)

    refused(admin_values(tokenSecretKey="", entra={"clientId": "", "tenants": "",
                                                    "requiredRole": "Audit.Admin"}),
            "needs auditService.admin.tokenSecretKey or auditService.admin.entra")
    refused(admin_values(requireEntra=True, entra={"clientId": "", "tenants": "",
                                                    "requiredRole": "Audit.Admin"}),
            "auditService.admin.requireEntra needs")
    refused(admin_values(entra={"clientId": ADMIN["entra"]["clientId"], "tenants": "",
                                "requiredRole": "Audit.Admin"}),
            "needs both clientId and tenants")
    refused(admin_values(entra={**ADMIN["entra"], "requiredRole": ""}),
            "auditService.admin.entra.requiredRole must name an app role")
    refused(admin_values(port=80), "auditService.admin.port must be")
    refused(admin_values(port=8081), "auditService.admin.port must be")
    refused(admin_values(enabled="true"), "auditService.admin.enabled must be a boolean")
    refused(admin_values(requireEntra="yes"), "auditService.admin.requireEntra must be a boolean")
    refused(admin_values(tokenSecretKey="bad key!"), "must be a Secret key name")
    values = entra()
    values["auditService"]["exports"] = {"volume": "emptyDir"}
    refused(values, "auditService.exports.volume must be a Kubernetes VolumeSource")


def check_cloud_archives():
    """An S3 or Azure archive, whose lock push-audit verifies at start, needs no override or
    volume."""
    for url in ["s3://audit-trail/push",
                "https://account.blob.core.windows.net/audit-trail/push"]:
        values = entra()
        values["auditService"].update(archiveUrl=url, unlockedArchive=False, volume={})
        pod = find(render(values), "Deployment", "trail-audit")["spec"]["template"]["spec"]
        env = env_of(pod["containers"][0])
        assert env["PUSH_AUDIT_ARCHIVE_URL"] == url
        assert "PUSH_AUDIT_UNLOCKED_ARCHIVE" not in env
        assert "audit-data" not in {volume["name"] for volume in pod["volumes"]}


def check_off():
    """Without auditService, audit settings only render their ConfigMap, as before."""
    values = entra()
    del values["auditService"]
    docs = render(values)
    assert find(docs, "Deployment", "trail-audit") is None
    assert find(docs, "ServiceAccount", "trail-audit") is None
    assert find(docs, "NetworkPolicy", "trail-audit") is None
    message = find(docs, "Deployment", "trail-message-svc")
    container = message["spec"]["template"]["spec"]["containers"][0]
    assert not any(name.startswith("PUSH_AUDIT") for name in env_of(container))
    step = find(docs, "Job", "trail-migrate")["spec"]["template"]["spec"]["initContainers"][0]
    assert "PUSH_AUDIT_DRAIN_ROLE" not in env_of(step)


def main():
    docs = render(entra())
    deployment = check_deployment(docs)
    check_policy(docs)
    check_hot(docs)
    check_message_svc(docs, deployment)
    check_variants()
    check_admin()
    check_exports_volume()
    check_refusals()
    check_admin_refusals()
    check_metrics()
    check_attachment_copies()
    check_metrics_refusals()
    check_cloud_archives()
    check_off()
    print("ok   audit service: deployment, policy, drain role, settings and refusals")


if __name__ == "__main__":
    main()
