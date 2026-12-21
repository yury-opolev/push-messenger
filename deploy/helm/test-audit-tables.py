"""The hot store in Azure Table Storage in the chart (audit.hot.backend tables): its settings,
its sign-in by workload identity or by a key file, and what it no longer needs from the
chart, the hot database. Renders without a kubeconfig. Synthetic values only.

    python deploy/helm/test-audit-tables.py
"""

import importlib.util
from pathlib import Path

HELM = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("audit_service", HELM / "test-audit-service.py")
service = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(service)

KEY_PATH = "/etc/push/audit-hot-tables/audit-hot-tables-key"


def tables(auth="workloadIdentity", password=False):
    """push-audit with its hot store in tables, on Entra ID or on a password database."""
    values = service.entra()
    values["audit"]["hot"] = {"backend": "tables", "tables": {"account": "pushaudit", "auth": auth}}
    if password:
        values["postgres"]["external"]["auth"] = "password"
        values["migrations"]["job"]["enabled"] = False
    return values


def audit_pod(values):
    docs = service.render(values)
    return docs, service.find(docs, "Deployment", "trail-audit")["spec"]["template"]


def check_tables_env():
    """Workload identity: no key file, no hot database, and the identity is injected."""
    docs, template = audit_pod(tables())
    pod = template["spec"]
    env = service.env_of(pod["containers"][0])
    assert not any(name.startswith("PUSH_AUDIT_HOT") for name in env), env
    volumes = {volume["name"] for volume in pod["volumes"]}
    assert "audit-hot-tables-key" not in volumes
    assert template["metadata"]["labels"]["azure.workload.identity/use"] == "true"
    config = service.find(docs, "ConfigMap", "trail-audit")["data"]["audit.json"]
    assert '"backend":"tables"' in config.replace(" ", "") and "pushaudit" in config
    spec = service.find(docs, "NetworkPolicy", "trail-audit")["spec"]
    https = {"to": [{"ipBlock": {"cidr": "10.2.0.0/16"}}], "ports": [{"protocol": "TCP", "port": 443}]}
    assert https in spec["egress"], "egress 443 reaches the table service"


def check_tables_no_migrate():
    """Tables keep nothing in PostgreSQL: no migration step, no init container, no hot URLs."""
    docs = service.render(tables())
    job = service.find(docs, "Job", "trail-migrate")["spec"]["template"]["spec"]
    assert [step["name"] for step in job["initContainers"]] == ["message-svc", "auth"]
    docs, template = audit_pod(tables(password=True))
    pod = template["spec"]
    assert "initContainers" not in pod
    env = service.env_of(pod["containers"][0])
    assert "PUSH_AUDIT_HOT_DATABASE_URL" not in env
    assert env["PUSH_MESSAGING_DATABASE_URL"], "message-svc's database is still the drain's"
    assert template["metadata"]["labels"]["azure.workload.identity/use"] == "true"
    account = service.find(docs, "ServiceAccount", "trail-audit")
    assert account["metadata"]["annotations"]["azure.workload.identity/client-id"] == "id-audit"


def check_chart_injection():
    values = tables(password=True)
    values["azure"]["workloadIdentity"].update(injection="chart", tenantId="tenant-1")
    _, template = audit_pod(values)
    pod = template["spec"]
    env = service.env_of(pod["containers"][0])
    assert env["AZURE_CLIENT_ID"] == "id-audit" and env["AZURE_TENANT_ID"] == "tenant-1"
    assert env["AZURE_FEDERATED_TOKEN_FILE"].endswith("azure-identity-token")
    assert "azure-identity-token" in {volume["name"] for volume in pod["volumes"]}


def check_key_mode():
    """A key: a file from the Secret, never a variable, and the endpoint when it is set."""
    values = tables("key", password=True)
    values["auditService"]["hotTables"] = {"endpoint": "https://pushaudit.table.core.chinacloudapi.cn"}
    _, template = audit_pod(values)
    pod = template["spec"]
    container = pod["containers"][0]
    env = service.env_of(container)
    assert env["PUSH_AUDIT_HOT_TABLES_KEY_FILE"] == KEY_PATH
    assert env["PUSH_AUDIT_HOT_TABLES_ENDPOINT"] == "https://pushaudit.table.core.chinacloudapi.cn"
    assert not [name for name, value in env.items()
                if "tables" in name.lower() and isinstance(value, dict)], "the key is never a variable"
    mounts = {mount["name"]: mount for mount in container["volumeMounts"]}
    assert mounts["audit-hot-tables-key"] == {
        "name": "audit-hot-tables-key", "mountPath": "/etc/push/audit-hot-tables", "readOnly": True}
    volumes = {volume["name"]: volume for volume in pod["volumes"]}
    assert volumes["audit-hot-tables-key"]["secret"] == {
        "secretName": "consumer-credentials", "defaultMode": 0o440,
        "items": [{"key": "audit-hot-tables-key", "path": "audit-hot-tables-key"}]}
    default = tables("key", password=True)
    env = service.env_of(audit_pod(default)[1]["spec"]["containers"][0])
    assert "PUSH_AUDIT_HOT_TABLES_ENDPOINT" not in env


def check_tables_refusals():
    def refused(change, error, **kwargs):
        values = tables(**kwargs)
        change(values)
        service.render(values, error)

    refused(lambda v: v["audit"]["hot"]["tables"].update(account="Bad_Name"),
            "audit.hot.tables.account must be a storage account name")
    refused(lambda v: v["secrets"].update(existingSecret=""),
            "needs secrets.existingSecret holding audit-hot-tables-key", auth="key")
    refused(lambda v: v["auditService"].update(hotTables={"endpoint": "http://tables.example.test"}),
            "auditService.hotTables.endpoint must be an https:// URL")
    refused(lambda v: v["auditService"].update(hotTables={"endpoint": "https://u:p@tables.example.test"}),
            "auditService.hotTables.endpoint must be an https:// URL")
    refused(lambda v: v["azure"]["workloadIdentity"]["clientIds"].update(audit=""),
            "azure.workloadIdentity.clientIds.audit", password=True)
    refused(lambda v: v["azure"]["workloadIdentity"]["clientIds"].update(audit="id-auth"),
            "must be its own identity", password=True)
    refused(lambda v: v["audit"].update(erasure="cryptoShred"),
            "requires audit.hot.backend postgres")
    keyed = tables("key", password=True)
    keyed["azure"]["workloadIdentity"]["clientIds"].update(audit="")
    service.render(keyed)


def main():
    check_tables_env()
    check_tables_no_migrate()
    check_chart_injection()
    check_key_mode()
    check_tables_refusals()
    print("ok   audit tables: settings, sign-in, no hot database and refusals")


if __name__ == "__main__":
    main()
