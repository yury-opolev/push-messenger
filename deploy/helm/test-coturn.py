"""Checks the complete coturn objects of a rendered chart, for test-chart.ps1 (CoturnMatrix).

Reads the case as JSON on standard input. The objects are parsed with PyYAML; the denied-peer-ip
ranges are recomputed from the CIDRs with Python's ipaddress module.
"""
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
# No TCP to peers (RFC 6062): a signed-in person must not get a TCP proxy to the internet.
assert "no-tcp-relay" in static.splitlines(), "no-tcp-relay is always set"
# Few answers to forged senders: 401 answers over UDP are limited for each source address.
assert {"unauthorized-ratelimit", "unauthorized-ratelimit-rps=50"} <= set(static.splitlines())
cidrs = [line for line in lines if line and not line.startswith("#")] + case["cidrs"]
# Special-purpose IPv6 (RFC 9637, 9602, 5180, 7343) that no peer on the internet has.
assert {"3fff::/20", "5f00::/16", "2001:2::/48", "2001:20::/28"} <= set(cidrs), cidrs

config = doc("ConfigMap", "push-coturn")["data"]["turnserver.conf"]
assert config.startswith(static), "the static options come first, unchanged"
added = config[len(static):].splitlines()
expected = ["# Set by the chart from calls.turn.internal.", "realm=" + case["realm"],
            "external-ip=" + case["externalIp"], f"min-port={case['min']}", f"max-port={case['max']}",
            "user-quota=12", f"total-quota={case['total']}", f"max-bps={case['maxBps']}",
            f"bps-capacity={case['capacity']}"]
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
    ports.append((f"ru-{port}", port, port, "UDP"))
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
public.append({"protocol": "UDP", "port": case["min"], "endPort": case["max"]})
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
# UDP only, and not to the ports of servers such as DNS: the relay opens no TCP connection.
assert policy["egress"] == [{"ports": [{"protocol": "UDP", "port": 1024, "endPort": 65535}],
                             "to": [{"ipBlock": {"cidr": "0.0.0.0/0", "except": v4}},
                                    {"ipBlock": {"cidr": "::/0", "except": v6}}]}], policy["egress"]
assert sum(d["kind"] == "NetworkPolicy" for d in docs) == 7
