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


PROXY = "http://web-push-proxy.egress.svc.cluster.local:4750"
PEER = {"namespaceSelector": {"kubernetes.io/metadata.name": "egress"}, "podSelector": {"app": "web-push-proxy"}}


def through(url=PROXY, peer=PEER, **more):
    return merge({"webPush": {"proxy": {"url": url, "peer": peer}}}, more)


def rules_of(docs, name):
    """The egress rules of one policy, without the one for DNS."""
    policy = next(doc for doc in docs if doc["kind"] == "NetworkPolicy" and doc["metadata"]["name"] == name)
    return [rule for rule in policy["spec"]["egress"] if rule["ports"][0]["port"] != 53]


def a_proxy_is_the_only_way_out():
    for url, port in ((PROXY, 4750), ("http://10.0.0.7:65535", 65535), ("http://[fd00::7]:80", 80),
                      ("http://[FD00:0:0:0:0:0:0:0007]:3128", 3128), ("http://proxy.example.:4750", 4750)):
        docs = render(merge(ON, through(url, **egress())))
        found = environment(docs)
        assert list(found) == ["web-message-svc"], sorted(found)
        assert found["web-message-svc"]["PUSH_WEB_PUSH_PROXY"]["value"] == url
        rule = {
            "ports": [{"protocol": "TCP", "port": port}],
            "to": [{key: {"matchLabels": labels} for key, labels in PEER.items()}],
        }
        without = render(merge(ON, merge({"webPush": {"enabled": False}}, egress())))
        for doc in (doc for doc in docs if doc["kind"] == "NetworkPolicy"):
            name = doc["metadata"]["name"]
            if name in ("web-postgres", "web-redis"):
                continue
            expected = rules_of(without, name) + ([rule] if name == "web-message-svc" else [])
            assert rules_of(docs, name) == expected, name


def a_proxy_needs_no_peer_without_egress_rules():
    docs = render(merge(ON, through(peer={})))
    assert environment(docs)["web-message-svc"]["PUSH_WEB_PUSH_PROXY"]["value"] == PROXY


def an_empty_proxy_changes_nothing():
    patch = egress(APPLE)
    plain = render(merge(ON, patch))
    for proxy in (None, {}, {"url": "", "peer": {}}):
        assert render(merge(ON, merge(patch, {"webPush": {"proxy": proxy}}))) == plain
    assert "PUSH_WEB_PUSH_PROXY" not in environment(plain)["web-message-svc"]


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
    form = "webPush.proxy.url must be http://, a host and a port"
    for value in ("web-push-proxy:4750", "https://proxy:4750", "http://proxy", "http://proxy:0",
                  "http://proxy:65536", "http://proxy:4750/", "http://proxy:4750?a", "http://proxy:4750#a",
                  "http://user@proxy:4750", "http://user:secret@proxy:4750", "http://proxy:$(A)", 4750,
                  # What message-svc refuses too, see web_push/proxy/tests.rs.
                  "http://10.7:4750", "http://1234:4750", "http://010.0.0.7:4750", "http://10.0.0.256:4750",
                  "http://proxy.0x7f:4750", "http://[:::]:3128", "http://[fd00::7]x:3128", "http://fd00::7:3128",
                  "http://:4750", "http://pro xy:4750"):
        yield through(value), form
    peer = "webPush.proxy.peer needs namespaceSelector and podSelector"
    yield through(peer={}, **egress()), peer
    for value in ("proxy", {"podSelector": PEER["podSelector"]}, {**PEER, "namespaceSelector": {}},
                  {**PEER, "podSelector": "proxy"}, {**PEER, "ipBlock": {"cidr": APPLE}}):
        yield push(proxy={"url": PROXY, "peer": value}), peer
    yield through(**egress(APPLE)), "webPush.proxy.url and networkPolicy.egress.webPushCidrs exclude each other"
    yield through(""), "webPush.proxy.peer needs webPush.proxy.url"
    yield push(proxy=PROXY), "webPush.proxy must be a map"
    yield push(proxy={"address": PROXY}), 'webPush.proxy: unknown field "address"'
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
    a_proxy_is_the_only_way_out, a_proxy_needs_no_peer_without_egress_rules,
    an_empty_proxy_changes_nothing,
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
