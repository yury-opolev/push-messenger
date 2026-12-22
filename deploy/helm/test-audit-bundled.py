"""The audit trail with the bundled PostgreSQL: the init script that creates push-audit's
login, the owner of its hot database and the group roles, the generated passwords and URLs,
the grant of the drain role by message-svc, and the limits of push-audit's rights.

Renders without a kubeconfig and never prints rendered output. Synthetic values only.

    python deploy/helm/test-audit-bundled.py
"""

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import yaml

HELM = Path(__file__).resolve().parent
CHART = HELM / "push-messenger"

VALUES = {
    "audit": {
        "enabled": True,
        "attachments": "hash",
        "retention": {"days": 365, "deletedAccountDays": 365},
        "sink": {"primary": {"type": "immutableBlob", "provider": "azure",
                             "container": "audit-trail", "keyRef": "audit-trail-key"}},
    },
    "auditService": {
        "enabled": True,
        "preview": True,
        "archiveUrl": "file:///var/lib/push-audit/archive",
        "stagingUrl": "file:///var/lib/push-audit/staging",
        "unlockedArchive": True,
        "volume": {"persistentVolumeClaim": {"claimName": "audit-data"}},
        "key": {"secretName": "audit-trail-key"},
    },
}


def render(values, error=None):
    with tempfile.TemporaryDirectory(dir=HELM, prefix=".audit-bundled-") as directory:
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


def find(docs, kind, suffix):
    found = [doc for doc in docs if doc["kind"] == kind and doc["metadata"]["name"] == "trail-" + suffix]
    assert found, f"no {kind} trail-{suffix}"
    return found[0]


def env_of(container):
    return {item["name"]: item for item in container.get("env", [])}


def check_init_script(docs):
    script = find(docs, "ConfigMap", "postgres-init")["data"]["30-push-audit.sh"]
    for statement in ("CREATE ROLE push_audit LOGIN NOSUPERUSER", "CREATE ROLE push_audit_owner LOGIN NOSUPERUSER",
                      "CREATE DATABASE push_audit OWNER push_audit_owner",
                      "REVOKE ALL ON DATABASE push_audit FROM PUBLIC",
                      "GRANT CONNECT ON DATABASE push_audit TO push_audit",
                      "GRANT CONNECT ON DATABASE push_messaging TO push_audit"):
        assert statement in script, "init script lacks: " + statement
    for group in ("writer", "export", "maintenance", "keys"):
        assert f"CREATE ROLE push_audit_{group} NOLOGIN" in script, group
    assert "GRANT push_audit_writer, push_audit_export, push_audit_maintenance, push_audit_keys TO push_audit" in script
    assert "NOINHERIT" in script
    assert not re.search(r"(?<!NO)SUPERUSER", script), "push-audit must never be a superuser"
    assert "push_auth TO push_audit" not in script and "push_worker TO push_audit" not in script
    assert "PUSH_AUDIT_DB_PASSWORD" in script and "PUSH_AUDIT_OWNER_DB_PASSWORD" in script
    earlier = find(docs, "ConfigMap", "postgres-init")["data"]["10-push-auth.sh"]
    assert "REVOKE ALL ON DATABASE push_auth FROM PUBLIC" in earlier, "push_auth must stay closed to push-audit"


def check_postgres_and_secret(docs):
    statefulset = find(docs, "StatefulSet", "postgres")
    env = env_of(statefulset["spec"]["template"]["spec"]["containers"][0])
    for name, key in (("PUSH_AUDIT_DB_PASSWORD", "audit-db-password"),
                      ("PUSH_AUDIT_OWNER_DB_PASSWORD", "audit-owner-db-password")):
        reference = env[name]["valueFrom"]["secretKeyRef"]
        assert reference["key"] == key, name
    data = find(docs, "Secret", "secrets")["stringData"]
    for key in ("audit-db-password", "audit-owner-db-password"):
        assert re.fullmatch(r"[A-Za-z0-9]{32}", data[key]), key + " must be generated, letters and digits"
    assert data["audit-db-password"] != data["audit-owner-db-password"]
    login, owner = data["audit-db-password"], data["audit-owner-db-password"]
    assert data["audit-database-url"] == f"postgres://push_audit:{login}@trail-postgres:5432/push_messaging"
    assert data["audit-hot-database-url"] == f"postgres://push_audit:{login}@trail-postgres:5432/push_audit"
    assert data["audit-hot-owner-url"] == f"postgres://push_audit_owner:{owner}@trail-postgres:5432/push_audit"


def check_drain_grant(docs):
    pod = find(docs, "Deployment", "message-svc")["spec"]["template"]["spec"]
    init = next(item for item in pod["initContainers"] if item["name"] == "grant-audit-drain")
    assert init["args"] == ["migrate"]
    env = env_of(init)
    assert env["PUSH_AUDIT_DRAIN_ROLE"]["value"] == "push_audit"
    assert env["PUSH_AUDIT_DRAIN_ROLE_OPTIONAL"]["value"] == "1", "a missing role must not stop message-svc"
    assert env["PUSH_DATABASE_URL"]["valueFrom"]["secretKeyRef"]["key"] == "database-url"
    audit = find(docs, "Deployment", "audit")["spec"]["template"]["spec"]
    for container in audit.get("initContainers", []) + audit["containers"]:
        assert "PUSH_AUDIT_DRAIN_ROLE" not in env_of(container)
        assert "postgres-password" not in json.dumps(container), "push-audit never gets the superuser password"
    database = env_of(audit["containers"][0])["PUSH_MESSAGING_DATABASE_URL"]["valueFrom"]["secretKeyRef"]
    assert database["key"] == "audit-database-url"


def check_policy(docs):
    policy = find(docs, "NetworkPolicy", "postgres")
    peers = [peer["podSelector"]["matchLabels"]["push-messenger/network-peer"]
             for rule in policy["spec"]["ingress"] for peer in rule["from"]]
    assert "audit" in peers, "push-audit must reach the bundled PostgreSQL"


def check_off_and_refusals():
    plain = dict(VALUES, auditService=dict(VALUES["auditService"], enabled=False))
    docs = render(plain)
    assert "30-push-audit.sh" not in find(docs, "ConfigMap", "postgres-init")["data"]
    env = env_of(find(docs, "StatefulSet", "postgres")["spec"]["template"]["spec"]["containers"][0])
    assert "PUSH_AUDIT_DB_PASSWORD" not in env
    data = find(docs, "Secret", "secrets")["stringData"]
    for key in ("audit-db-password", "audit-owner-db-password"):
        assert re.fullmatch(r"[A-Za-z0-9]{32}", data[key]), key + " must exist before audit is turned on"
    assert "audit-database-url" not in data, "no audit URL while audit is off"
    given = {"postgres": {"auditPassword": "LoginPass123", "auditOwnerPassword": "OwnerPass456"}}
    data = find(render(dict(VALUES, **given)), "Secret", "secrets")["stringData"]
    assert data["audit-db-password"] == "LoginPass123" and data["audit-owner-db-password"] == "OwnerPass456"
    assert ":LoginPass123@" in data["audit-database-url"]
    render(dict(VALUES, postgres={"auditPassword": "no spaces!"}), "postgres.auditPassword")
    render(dict(VALUES, postgres={"auditOwnerPassword": "no spaces!"}), "postgres.auditOwnerPassword")
    render(dict(VALUES, secrets={"existingSecret": "mine"}, postgres={"auditPassword": "LoginPass123"}),
           "postgres.auditPassword")
    hot = json.loads(json.dumps(VALUES))
    hot["audit"]["hot"] = {"postgres": {"database": "push_messaging"}}
    render(hot, "audit.hot.postgres.database must differ")
    other = json.loads(json.dumps(VALUES))
    other["audit"]["hot"] = {"postgres": {"database": "trail_hot"}}
    render(other, "audit.hot.postgres.database must be push_audit with the bundled PostgreSQL")


def main():
    docs = render(VALUES)
    check_init_script(docs)
    check_postgres_and_secret(docs)
    check_drain_grant(docs)
    check_policy(docs)
    check_off_and_refusals()
    print("ok   audit with the bundled PostgreSQL: roles, secrets, drain grant and limits")


if __name__ == "__main__":
    main()
