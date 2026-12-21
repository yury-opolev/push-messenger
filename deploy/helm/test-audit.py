"""Audit trail settings in the chart: the defaults and every refusal match push-audit.

The cases come from crates/push-audit/tests/fixtures/configs.json, which the Rust tests
read too. Renders without a kubeconfig and never prints rendered output. The audit
ConfigMap payload of each valid case must equal fixtures/rendered.json, which the Rust
tests load; --write-rendered rewrites that file after a deliberate change.

    python deploy/helm/test-audit.py [--write-rendered]
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import copy
import json
import os
from pathlib import Path
import subprocess
import tempfile

import yaml

HELM = Path(__file__).resolve().parent
CHART = HELM / "push-messenger"
FIXTURES = HELM.parent.parent / "crates" / "push-audit" / "tests" / "fixtures"
FIXTURE = FIXTURES / "configs.json"
RENDERED = FIXTURES / "rendered.json"
# A consumer Secret keeps the render free of generated passwords, so two renders compare.
FIXED = {"secrets": {"existingSecret": "consumer-credentials"}}


def merge(base, patch):
    merged = copy.deepcopy(base)
    for key, value in patch.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = merge(merged[key], value)
        else:
            merged[key] = copy.deepcopy(value)
    return merged


def config_of(fixture, case):
    return case["config"] if "config" in case else merge(fixture["base"], case["patch"])


def render(audit):
    """Exit code, output and error output of helm template with these audit values."""
    with tempfile.TemporaryDirectory(dir=HELM, prefix=".audit-fixture-") as directory:
        path = Path(directory) / "values.json"
        values = dict(FIXED) if audit is None else dict(FIXED, audit=audit)
        path.write_text(json.dumps(values), encoding="utf-8")
        env = dict(os.environ, KUBECONFIG=str(Path(directory) / "absent"))
        result = subprocess.run(
            ["helm", "template", "audit", str(CHART), "-f", str(path)],
            env=env, text=True, capture_output=True, timeout=60, check=False,
        )
    return result.returncode, result.stdout, result.stderr


def audit_payload(stdout):
    """The audit.json of the audit ConfigMap, or None when the chart renders none."""
    for doc in yaml.safe_load_all(stdout):
        if doc and doc.get("kind") == "ConfigMap" and "audit.json" in doc.get("data", {}):
            return doc["data"]["audit.json"]
    return None


def check_case(fixture, case, error):
    """A problem, or None, and the audit payload of a valid case."""
    config = config_of(fixture, case)
    code, stdout, stderr = render(config)
    if error is None:
        if code != 0:
            return f"{case['name']}: refused: {stderr.strip()[-300:]}", None
        payload = audit_payload(stdout)
        expected = config.get("enabled") is True or config["sink"].get("primary") is not None
        if (payload is not None) != expected:
            return f"{case['name']}: audit ConfigMap rendered={payload is not None}", None
        return None, payload
    if code == 0:
        return f"{case['name']}: rendered, expected {error!r}", None
    return (None if error in stderr else f"{case['name']}: wrong error {stderr.strip()[-300:]!r}"), None


def check_off(fixture):
    """Audit that was never turned on adds nothing to the render."""
    plain = render(None)
    off = render(config_of(fixture, fixture["valid"][0]))
    assert plain[0] == 0 and audit_payload(plain[1]) is None, "the default render has audit output"
    assert off == plain, "an audit-off render differs from the default render"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--write-rendered", action="store_true")
    args, _ = parser.parse_known_args()
    fixture = json.loads(FIXTURE.read_text(encoding="utf-8"))
    values = yaml.safe_load((CHART / "values.yaml").read_text(encoding="utf-8"))
    assert values["audit"] == fixture["defaults"], "chart audit defaults differ from push-audit"
    cases = [(case, None) for case in fixture["valid"]]
    cases += [(case, case["error"]) for case in fixture["invalid"]]
    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(lambda item: check_case(fixture, *item), cases))
    problems = [problem for problem, _ in results if problem]
    assert not problems, "\n".join(problems)
    rendered = {case["name"]: payload for (case, _), (_, payload) in zip(cases, results)
                if payload is not None}
    if args.write_rendered:
        RENDERED.write_text(json.dumps(rendered, indent=2) + "\n", encoding="utf-8", newline="\n")
    assert rendered == json.loads(RENDERED.read_text(encoding="utf-8")), \
        "the audit ConfigMap payloads differ from fixtures/rendered.json"
    check_off(fixture)
    print(f"ok   audit {len(cases)} shared configuration cases")


if __name__ == "__main__":
    main()
