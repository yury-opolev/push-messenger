"""File attachment settings in the chart: what the chart renders reaches message-svc, and
what it refuses matches what message-svc refuses.

The cases come from crates/push-message-svc/tests/fixtures/file-configs.json, which the Rust
tests (tests/file_configs.rs) feed to message-svc too. Renders without a kubeconfig and
never prints rendered output.

    python deploy/helm/test-attachment-files.py
"""

from concurrent.futures import ThreadPoolExecutor
import copy
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import yaml

HELM = Path(__file__).resolve().parent
CHART = HELM / "push-messenger"
FIXTURE = HELM.parent.parent / "crates" / "push-message-svc" / "tests" / "fixtures" / "file-configs.json"
# A consumer Secret keeps the render free of generated passwords.
FIXED = {"secrets": {"existingSecret": "consumer-credentials"}}


def merge(base, patch):
    merged = copy.deepcopy(base)
    for key, value in patch.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = merge(merged[key], value)
        else:
            merged[key] = copy.deepcopy(value)
    return merged


def helm(values):
    """The completed process of `helm template` with `values` over the fixed Secret."""
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "values.json"
        path.write_text(json.dumps(merge(FIXED, values)), encoding="utf-8")
        env = dict(os.environ, KUBECONFIG=str(Path(directory) / "absent"))
        return subprocess.run(
            ["helm", "template", "files", str(CHART), "--namespace", "consumer", "-f", str(path)],
            env=env, text=True, capture_output=True, timeout=60, check=False,
        )


def render(values):
    result = helm(values)
    assert result.returncode == 0, "helm template failed: " + result.stderr[-400:]
    return [doc for doc in yaml.safe_load_all(result.stdout) if doc]


def refused(values, message):
    result = helm(values)
    assert result.returncode != 0, "unexpectedly rendered: " + message
    assert message in result.stderr, f"expected {message!r}, got: {result.stderr[-400:]}"


def message_svc(docs):
    deployment = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == "files-message-svc")
    spec = deployment["spec"]["template"]["spec"]
    return spec, {e["name"]: e.get("value") for e in spec["containers"][0]["env"]}


def valid_case(case):
    _, env = message_svc(render(case["values"]))
    for name, value in case["env"].items():
        assert env.get(name) == value, f"{case['name']}: {name} is {env.get(name)!r}, not {value!r}"


def invalid_case(case):
    refused(case["values"], case["chart"])


def groups_match(fixture):
    text = (CHART / "templates" / "_attachment-files.tpl").read_text(encoding="utf-8")
    listed = re.search(r'define "push.fileGroups" -}}\n\{\{- join " " \(list ([^)]*)\)', text)
    assert listed, "the chart's group list is missing"
    assert re.findall(r'"([^"]+)"', listed.group(1)) == fixture["groups"], "the chart's groups differ from the service's"
    for group in fixture["groups"]:
        render({"attachments": {"files": {"allow": [group.upper()]}}})


def blocklist():
    digest = "AB" * 32
    docs = render({"attachments": {"hashBlocklist": {"digests": [digest]}}})
    config_map = next(d for d in docs if d["kind"] == "ConfigMap" and d["metadata"]["name"] == "files-attachment-blocklist")
    assert config_map["data"]["sha256.txt"].split() == [digest.lower()]
    spec, env = message_svc(docs)
    assert env["PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE"] == "/etc/push/attachment-blocklist/sha256.txt"
    volume = next(v for v in spec["volumes"] if v["name"] == "attachment-blocklist")
    assert volume["configMap"]["name"] == "files-attachment-blocklist"
    mount = next(m for m in spec["containers"][0]["volumeMounts"] if m["name"] == "attachment-blocklist")
    assert mount["mountPath"] == "/etc/push/attachment-blocklist" and mount["readOnly"] and "subPath" not in mount

    docs = render({"attachments": {"hashBlocklist": {"existingConfigMap": "operator-hashes"}}})
    spec, env = message_svc(docs)
    assert not any(d["kind"] == "ConfigMap" and d["metadata"]["name"].endswith("attachment-blocklist") for d in docs)
    assert next(v for v in spec["volumes"] if v["name"] == "attachment-blocklist")["configMap"]["name"] == "operator-hashes"
    assert "PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE" in env

    spec, env = message_svc(render({}))
    assert "PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE" not in env
    assert not any(v["name"] == "attachment-blocklist" for v in spec.get("volumes", []))
    spec, env = message_svc(render({"attachments": {"enabled": False, "hashBlocklist": {"digests": [digest]}}}))
    assert not [name for name in env if name.startswith("PUSH_ATTACHMENT_")]

    refused({"attachments": {"hashBlocklist": {"digests": ["abc"]}}}, "SHA-256 digests of 64 hex characters")
    refused({"attachments": {"hashBlocklist": {"digests": [digest], "existingConfigMap": "x"}}}, "mutually exclusive")
    refused({"attachments": {"hashBlocklist": {"existingConfigMap": "Not A Name"}}}, "must be a ConfigMap name")


def memory():
    on = {"attachments": {"files": {"enabled": True}}}
    render(on)
    needed = 1 * 12 * 40_000_000 + 8 * 10_485_760 + 8 * 26_214_400 + 104_857_600
    limit = lambda text: merge(on, {"messageSvc": {"resources": {"limits": {"memory": text}}}})
    refused(limit("600Mi"), f"messageSvc.resources.limits.memory is below {needed} bytes")
    render(limit("850Mi"))
    render(limit("2Gi"))
    render({"attachments": {"files": {"enabled": False}}, "messageSvc": {"resources": {"limits": {"memory": "64Mi"}}}})
    refused(limit("lots"), "is not a memory quantity")
    bigger = merge(on, {"attachments": {"files": {"maxConcurrentUploads": 64}}})
    refused(bigger, "messageSvc.resources.limits.memory is below")


def streaming():
    """Files above 100 MiB stream: memory counts 100 MiB per upload, and audit copies them in parts."""
    store = {"store": {"type": "objectStore", "objectStore": {"url": "file:///var/lib/push/blobs"}}, "encryption": {"allowUnencrypted": True}}
    big = {"attachments": {**store, "files": {"enabled": True, "maxBytes": 262_144_000}}}
    limit = lambda text: merge(big, {"messageSvc": {"resources": {"limits": {"memory": text}}}})
    needed = 1 * 12 * 40_000_000 + 8 * 10_485_760 + 8 * 104_857_600 + 104_857_600
    refused(limit("1Gi"), f"messageSvc.resources.limits.memory is below {needed} bytes")
    render(limit("1450Mi"))
    # The default limit holds files of any size.
    render(big)
    sink = {"primary": {"type": "immutableBlob", "provider": "azure", "container": "audit-trail", "keyRef": "audit-trail-key"}}
    audit = lambda mode: merge(big, {"audit": {"enabled": True, "attachments": mode, "retention": {"days": 365, "deletedAccountDays": 365}, "sink": sink}})
    for mode in ("hash", "metadata", "bytes"):
        render(audit(mode))


def scan():
    """The scanner's token comes from the Secret named, only with a hook, and a half-named one is refused."""
    hook = {"url": "https://scanner.scan.svc/scan", "tokenSecret": {"name": "scanner-token", "key": "bearer"}}
    spec, _ = message_svc(render({"attachments": {"scan": {"mode": "hook", "hook": hook}}}))
    entries = {e["name"]: e for e in spec["containers"][0]["env"]}
    assert entries["PUSH_ATTACHMENT_SCAN_TOKEN"]["valueFrom"]["secretKeyRef"] == {"name": "scanner-token", "key": "bearer"}
    assert "value" not in entries["PUSH_ATTACHMENT_SCAN_TOKEN"], "the token is never rendered as a value"

    spec, _ = message_svc(render({"attachments": {"scan": {"mode": "hook", "hook": {"url": hook["url"]}}}}))
    assert not any(e["name"] == "PUSH_ATTACHMENT_SCAN_TOKEN" for e in spec["containers"][0]["env"])
    spec, env = message_svc(render({"attachments": {"scan": {"hook": hook}}}))
    assert "PUSH_ATTACHMENT_SCAN_URL" not in env and not any(e["name"] == "PUSH_ATTACHMENT_SCAN_TOKEN" for e in spec["containers"][0]["env"])

    refused({"attachments": {"scan": {"hook": {"tokenSecret": {"name": "only-a-name"}}}}}, "needs both name and key, or neither")
    refused({"attachments": {"scan": {"images": "yes"}}}, "attachments.scan.images must be true or false")


def smoke():
    """The smoke test runs its files scenario only with files and attachments on, and has room for the files."""
    minikube = yaml.safe_load((CHART / "values-minikube.yaml").read_text(encoding="utf-8"))

    def pod(values):
        docs = render(merge(minikube, values))
        pod = next(d for d in docs if d["kind"] == "Pod" and d["metadata"]["name"].endswith("smoke"))
        return pod, {e["name"]: e.get("value") for e in pod["spec"]["containers"][0]["env"]}

    spec, env = pod({})
    assert (env["PUSH_SMOKE_ATTACHMENTS"], env["PUSH_SMOKE_FILES"]) == ("true", "true")
    assert spec["spec"]["containers"][0]["resources"]["limits"]["memory"] == "384Mi"
    assert next(v for v in spec["spec"]["volumes"] if v["name"] == "data")["emptyDir"]["sizeLimit"] == "128Mi"
    _, env = pod({"attachments": {"files": {"enabled": False}}})
    assert (env["PUSH_SMOKE_ATTACHMENTS"], env["PUSH_SMOKE_FILES"]) == ("true", "false")
    _, env = pod({"attachments": {"enabled": False}})
    assert (env["PUSH_SMOKE_ATTACHMENTS"], env["PUSH_SMOKE_FILES"]) == ("false", "false")


def upload_ingress():
    """The upload route takes bodies of the largest file, unbuffered, and no other route does."""
    minikube = yaml.safe_load((CHART / "values-minikube.yaml").read_text(encoding="utf-8"))
    ingresses = {d["metadata"]["name"]: d for d in render(minikube) if d["kind"] == "Ingress"}
    annotations = ingresses["files-attachments"]["metadata"]["annotations"]
    assert annotations["nginx.ingress.kubernetes.io/proxy-body-size"] == "27m"
    assert annotations["nginx.ingress.kubernetes.io/proxy-request-buffering"] == "off"
    for name, ingress in ingresses.items():
        if name != "files-attachments":
            assert "proxy-request-buffering" not in str(ingress["metadata"].get("annotations")), name


fixture = json.loads(FIXTURE.read_text(encoding="utf-8"))
groups_match(fixture)
with ThreadPoolExecutor(max_workers=4) as pool:
    jobs = [pool.submit(valid_case, case) for case in fixture["valid"]]
    jobs += [pool.submit(invalid_case, case) for case in fixture["invalid"]]
    for job in jobs:
        job.result()
blocklist()
scan()
memory()
streaming()
smoke()
upload_ingress()
print("ok   attachment files")
