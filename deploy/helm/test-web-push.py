"""Web push in the chart: only message-svc gets the key and the way out, and what message-svc
would refuse is refused at render time.

Renders without a kubeconfig and never prints rendered output.

    python deploy/helm/test-web-push.py
"""

from concurrent.futures import ThreadPoolExecutor
import copy
import json
import os
from pathlib import Path
import subprocess
import tempfile

import yaml

CHART = Path(__file__).resolve().parent / "push-messenger"
APPLE = "17.0.0.0/8"
GOOGLE = "2001:4860::/32"
MANY = [f"17.0.{number}.0/24" for number in range(150)] + [
    f"2001:4860:{number:x}::/48" for number in range(1, 151)]
KEY = "web-push-private-key"
ON = {
    "calls": {"enabled": True, "turn": {"mode": "stun-only", "stunUrls": ["stun:stun.example.com"]}},
    "secrets": {"existingSecret": "consumer-credentials"},
    "webPush": {"enabled": True, "subject": "https://push.example.com"},
}


def merge(base, patch):
    merged = copy.deepcopy(base)
    for key, value in patch.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = merge(merged[key], value)
        else:
            merged[key] = copy.deepcopy(value)
    return merged


def helm(values):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "values.json"
        path.write_text(json.dumps(values), encoding="utf-8")
        env = dict(os.environ, KUBECONFIG=str(Path(directory) / "absent"))
        return subprocess.run(
            ["helm", "template", "web", str(CHART), "--namespace", "consumer", "-f", str(path)],
            env=env, text=True, capture_output=True, timeout=60, check=False,
        )


def render(values):
    result = helm(values)
    assert result.returncode == 0, "helm template failed: " + result.stderr[-400:]
    return [doc for doc in yaml.safe_load_all(result.stdout) if doc]


def refused(patch, message):
    result = helm(merge(ON, patch))
    assert result.returncode != 0, "unexpectedly rendered: " + message
    assert message in result.stderr, f"expected {message!r}, got: {result.stderr[-400:]}"


def environment(docs):
    """The web push variables of every container, by workload."""
    found = {}
    for doc in docs:
        template = doc.get("spec", {}).get("template", {}).get("spec")
        if not template:
            continue
        for container in template["containers"] + template.get("initContainers", []):
            for entry in container.get("env", []):
                if "WEB_PUSH" in entry["name"]:
                    found.setdefault(doc["metadata"]["name"], {})[entry["name"]] = entry
    return found


def ways_out(docs, cidr):
    """The policies with a rule to `cidr`, each with the ports of that rule."""
    return [
        (doc["metadata"]["name"], [port["port"] for port in rule["ports"]])
        for doc in docs if doc["kind"] == "NetworkPolicy"
        for rule in doc["spec"].get("egress", [])
        for to in rule.get("to", []) if to.get("ipBlock", {}).get("cidr") == cidr
    ]


def egress(*cidrs, **more):
    return {"networkPolicy": {"egress": {"enabled": True, "webPushCidrs": list(cidrs), **more}}}


def off_renders_nothing():
    off = {"webPush": {"enabled": False}}
    for values in ({}, merge(ON, off), merge(ON, merge(off, egress(APPLE)))):
        docs = render(values)
        assert not environment(docs)
        assert not ways_out(docs, APPLE)
        assert KEY not in json.dumps(docs)


def only_message_svc_gets_the_settings():
    docs = render(ON)
    assert json.dumps(docs).count(KEY) == 1
    found = environment(docs)
    assert list(found) == ["web-message-svc"], sorted(found)
    variables = found["web-message-svc"]
    values = {name: entry.get("value") for name, entry in variables.items()}
    secret = variables["PUSH_WEB_PUSH_PRIVATE_KEY"].pop("valueFrom")
    assert secret == {"secretKeyRef": {"name": "consumer-credentials", "key": KEY}}
    assert values == {
        "PUSH_WEB_PUSH_ENABLED": "true",
        "PUSH_WEB_PUSH_SUBJECT": "https://push.example.com",
        "PUSH_WEB_PUSH_SERVICES": "google,apple,microsoft",
        "PUSH_WEB_PUSH_PRIVATE_KEY": None,
    }


def the_settings_reach_the_service():
    # Kubernetes would replace $(NAME) in a value, and reads $$ as $.
    subject = "https://push.example.com/?a=$(PUSH_REDIS_URL)"
    patch = {"webPush": {"subject": subject, "services": ["mozilla", "google"]}}
    found = environment(render(merge(ON, patch)))["web-message-svc"]
    assert found["PUSH_WEB_PUSH_SUBJECT"]["value"] == subject.replace("$", "$$")
    assert found["PUSH_WEB_PUSH_SERVICES"]["value"] == "mozilla,google"


def the_key_can_be_a_file():
    volume = {"secret": {"secretName": "keys"}}
    for reload in (False, True):
        secrets = {"existingSecret": "", "volume": volume, "reload": reload, "files": {KEY: "push.pem"}}
        docs = render(merge(ON, {"secrets": secrets}))
        found = environment(docs)
        assert list(found) == ["web-message-svc"], sorted(found)
        path = found["web-message-svc"]["PUSH_WEB_PUSH_PRIVATE_KEY_FILE"]["value"]
        assert path == "/etc/push/application-keys/push.pem"
        assert "PUSH_WEB_PUSH_PRIVATE_KEY" not in found["web-message-svc"]
        holders = [
            doc["metadata"]["name"] for doc in docs
            if doc["kind"] == "Deployment" and '"push.pem"' in json.dumps(doc["spec"]["template"]["spec"])
        ]
        assert holders == ["web-message-svc"], holders


def the_own_secret_of_the_chart_is_enough():
    """Without a cluster nobody can look the key up. test-web-push-cluster.ps1 has one."""
    docs = render(merge(ON, {"secrets": {"existingSecret": ""}}))
    secret = next(doc for doc in docs if doc["kind"] == "Secret")
    assert KEY not in json.dumps(secret), "the chart must not render the key"
    entry = environment(docs)["web-message-svc"]["PUSH_WEB_PUSH_PRIVATE_KEY"]
    assert entry["valueFrom"] == {"secretKeyRef": {"name": "web-secrets", "key": KEY}}


def only_message_svc_gets_a_way_out():
    docs = render(merge(ON, egress(APPLE, GOOGLE)))
    for cidr in (APPLE, GOOGLE):
        assert ways_out(docs, cidr) == [("web-message-svc", [443])], ways_out(docs, cidr)
    for more in ({"httpsCidrs": [APPLE]}, {"extra": [{"ports": [{"port": 443}]}]}):
        render(merge(ON, egress(**more)))


def a_long_list_gets_a_way_out():
    docs = render(merge(ON, egress(*MANY)))
    for cidr in MANY:
        assert ways_out(docs, cidr) == [("web-message-svc", [443])], ways_out(docs, cidr)


def refusals():
    push = lambda **settings: {"webPush": settings}
    subject = "webPush.subject must be an https: or a mailto: address"
    names = "webPush.services must be a list of google, apple, microsoft or mozilla"
    cidrs = "networkPolicy.egress.webPushCidrs must"
    private = "networkPolicy.egress.webPushCidrs must hold public ranges only"
    yield push(enabled="true"), "webPush.enabled must be true or false"
    yield push(contact="x"), 'webPush: unknown field "contact"'
    yield {"calls": {"enabled": False}}, "webPush.enabled needs calls.enabled"
    yield push(subject=""), "webPush.enabled needs webPush.subject"
    for value in ("push@example.com", "http://example.com", "https://", "mailto:a b@example.com",
                  "https://example.com/" + "a" * 237, 7):
        yield push(subject=value), subject
    for value in ("google", ["example"], ["Google"], [], ["google", "google"]):
        yield push(services=value), names
    volume = {"existingSecret": "", "volume": {"secret": {"secretName": "keys"}}, "files": {KEY: ""}}
    yield {"secrets": volume}, "secrets.files.web-push-private-key needs a filename"
    yield {"secrets": {"webPushPrivateKey": "x"}}, 'secrets: unknown field "webPushPrivateKey"'
    yield {"secrets": {"webPushPrivateKey": None}}, 'unknown field "webPushPrivateKey": remove it'
    yield egress(), "message-svc must reach the push services"
    yield {"networkPolicy": {"egress": {"enabled": True, "webPushCidrs": APPLE}}}, cidrs + " be a list"
    for value in ("fcm.googleapis.com", "17.0.0.0", "17.0.0.1/8", "17.0.0.0/33", 7):
        yield egress(value), cidrs + " hold CIDRs"
    for value in ("10.0.0.0/8", "10.1.2.0/24", "172.20.0.0/16", "192.168.1.0/24", "127.0.0.1/32",
                  "169.254.169.254/32", "0.0.0.0/0", "8.0.0.0/5", "::/0", "::1/128", "fd00::/8",
                  "fe80::/64", "::ffff:0:0/96"):
        yield egress(APPLE, value), private
    for value, other in (("10.1.2.0/24", "10.0.0.0/8"), ("fd00::/8", "fc00::/7")):
        yield egress(*MANY, value), f"{private}: {value} and {other} overlap"
        yield egress(value, *MANY), f"{private}: {value} and {other} overlap"


checks = [
    off_renders_nothing, only_message_svc_gets_the_settings, the_settings_reach_the_service,
    the_key_can_be_a_file, the_own_secret_of_the_chart_is_enough,
    only_message_svc_gets_a_way_out, a_long_list_gets_a_way_out,
]
failures = []
with ThreadPoolExecutor(max_workers=4) as pool:
    jobs = [(check.__name__, pool.submit(check)) for check in checks]
    jobs += [(str(patch), pool.submit(refused, patch, message)) for patch, message in refusals()]
    jobs.append(("the longest contact", pool.submit(
        render, merge(ON, {"webPush": {"subject": "https://example.com/" + "a" * 236}}))))
    for name, job in jobs:
        error = job.exception()
        if error:
            failures.append(f"{name}: {type(error).__name__} {error}")
for failure in failures:
    print("FAIL " + failure)
if failures:
    raise SystemExit(1)
print(f"ok   web push ({len(jobs)} checks)")
