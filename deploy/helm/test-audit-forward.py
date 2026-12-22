"""Forwarding sinks in the chart (audit.sink.export): the credentials that reach push-audit as
environment variables from keys of the consumer Secret, the extra authorities, the egress, and
the refusals of plain endpoints. Renders without a kubeconfig. Synthetic values only.

    python deploy/helm/test-audit-forward.py
"""

import importlib.util
from pathlib import Path

HELM = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("audit_service", HELM / "test-audit-service.py")
service = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(service)

SINKS = [
    {"type": "webhook", "endpoint": "https://siem.example.test/ingest", "secretKey": "audit-forward-siem"},
    {"type": "otlp", "endpoint": "https://collector.example.test/v1/logs", "secretKey": "audit-forward-otlp"},
    {"type": "syslog", "endpoint": "tls://syslog.example.test:6514"},
]


def forwarding(**forward):
    values = service.entra()
    values["audit"]["sink"]["export"] = [dict(sink) for sink in SINKS]
    values["auditService"]["forward"] = forward
    return values


def audit_pod(values):
    docs = service.render(values)
    return docs, service.find(docs, "Deployment", "trail-audit")["spec"]["template"]["spec"]


def check_credentials():
    """Each sink with a key reads it from the consumer Secret; the value is never rendered."""
    docs, pod = audit_pod(forwarding())
    env = service.env_of(pod["containers"][0])
    reference = lambda key: {"secretKeyRef": {"name": "consumer-credentials", "key": key}}
    assert env["PUSH_AUDIT_FORWARD_SECRET_0"] == reference("audit-forward-siem"), env
    assert env["PUSH_AUDIT_FORWARD_SECRET_1"] == reference("audit-forward-otlp"), env
    assert "PUSH_AUDIT_FORWARD_SECRET_2" not in env, "syslog takes no credential"
    assert "PUSH_AUDIT_FORWARD_CA_FILE" not in env
    config = service.find(docs, "ConfigMap", "trail-audit")["data"]["audit.json"]
    assert "audit-forward-siem" in config and "tls://syslog.example.test:6514" in config


def check_authorities():
    """A ConfigMap of authorities is mounted read-only, and its file is named."""
    _, pod = audit_pod(forwarding(caConfigMap="forward-ca"))
    container = pod["containers"][0]
    env = service.env_of(container)
    assert env["PUSH_AUDIT_FORWARD_CA_FILE"] == "/etc/push/audit-forward-ca/ca.crt", env
    mounts = {mount["name"]: mount for mount in container["volumeMounts"]}
    assert mounts["audit-forward-ca"] == {
        "name": "audit-forward-ca", "mountPath": "/etc/push/audit-forward-ca", "readOnly": True}
    volumes = {volume["name"]: volume for volume in pod["volumes"]}
    assert volumes["audit-forward-ca"]["configMap"] == {
        "name": "forward-ca", "items": [{"key": "ca.crt", "path": "ca.crt"}]}


def check_egress():
    """Egress to the sinks is closed by default and opens only to the listed ranges."""
    rule = {"to": [{"ipBlock": {"cidr": "10.3.0.0/24"}}], "ports": [{"protocol": "TCP", "port": 6514}]}
    closed = service.find(service.render(forwarding()), "NetworkPolicy", "trail-audit")["spec"]
    assert rule not in closed["egress"]
    values = forwarding(egress=[{"cidr": "10.3.0.0/24", "port": 6514}])
    opened = service.find(service.render(values), "NetworkPolicy", "trail-audit")["spec"]
    assert rule in opened["egress"], opened["egress"]


def check_off():
    """Without sinks nothing about forwarding renders."""
    values = service.entra()
    _, pod = audit_pod(values)
    env = service.env_of(pod["containers"][0])
    assert not any(name.startswith("PUSH_AUDIT_FORWARD") for name in env), env
    assert "audit-forward-ca" not in {volume["name"] for volume in pod["volumes"]}


def check_refusals():
    def refused(change, error):
        values = forwarding()
        change(values)
        service.render(values, error)

    sinks = lambda values: values["audit"]["sink"]["export"]
    refused(lambda v: sinks(v)[0].update(endpoint="http://siem.example.test/ingest"),
            "audit.sink.export.endpoint for webhook and otlp must start with https://")
    refused(lambda v: sinks(v)[2].update(endpoint="udp://syslog.example.test:514"),
            "audit.sink.export.endpoint for syslog must be tls://host:port")
    refused(lambda v: sinks(v)[0].pop("secretKey"),
            "audit.sink.export.secretKey is required for webhook")
    refused(lambda v: sinks(v)[2].update(secretKey="syslog-secret"),
            "audit.sink.export.secretKey is not allowed for syslog")
    refused(lambda v: sinks(v)[1].update(secretKey="Bearer abc"),
            "audit.sink.export.secretKey must be a key name")
    refused(lambda v: v["auditService"]["forward"].update(caConfigMap="Not A Name"),
            "auditService.forward.caConfigMap must be a ConfigMap name")
    refused(lambda v: v["auditService"]["forward"].update(egress=[{"cidr": "10.3.0.0/24"}]),
            "auditService.forward.egress entries need a cidr and a port from 1 to 65535")
    refused(lambda v: v["auditService"]["forward"].update(egress=[{"cidr": "10.3.0.0/24", "port": 70000}]),
            "auditService.forward.egress entries need a cidr and a port from 1 to 65535")
    refused(lambda v: v["auditService"]["forward"].update(proxy="x"),
            "auditService.forward: unknown field `proxy`")


def main():
    check_credentials()
    check_authorities()
    check_egress()
    check_off()
    check_refusals()
    print("ok   audit forwarding: credentials, authorities, egress and refusals")


if __name__ == "__main__":
    main()
