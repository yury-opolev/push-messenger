"""Audit trail settings in the chart: the defaults and every refusal match push-audit.

The cases come from crates/push-audit/tests/fixtures/configs.json, which the Rust tests
read too. Renders without a kubeconfig and never prints rendered output.

    python deploy/helm/test-audit.py
"""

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
FIXTURE = HELM.parent.parent / "crates" / "push-audit" / "tests" / "fixtures" / "configs.json"


def merge(base, patch):
    merged = copy.deepcopy(base)
    for key, value in patch.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = merge(merged[key], value)
        else:
            merged[key] = copy.deepcopy(value)
    return merged


def render(audit):
    """Exit code and error output of helm template with these audit values."""
    with tempfile.TemporaryDirectory(dir=HELM, prefix=".audit-fixture-") as directory:
        path = Path(directory) / "values.json"
        path.write_text(json.dumps({"audit": audit}), encoding="utf-8")
        env = dict(os.environ, KUBECONFIG=str(Path(directory) / "absent"))
        result = subprocess.run(
            ["helm", "template", "audit", str(CHART), "-f", str(path)],
            env=env, text=True, capture_output=True, timeout=60, check=False,
        )
    return result.returncode, result.stderr


def check_case(fixture, case, error):
    code, stderr = render(merge(fixture["base"], case["patch"]))
    if error is None:
        return None if code == 0 else f"{case['name']}: refused: {stderr.strip()[-300:]}"
    if code == 0:
        return f"{case['name']}: rendered, expected {error!r}"
    return None if error in stderr else f"{case['name']}: wrong error {stderr.strip()[-300:]!r}"


def main():
    fixture = json.loads(FIXTURE.read_text(encoding="utf-8"))
    values = yaml.safe_load((CHART / "values.yaml").read_text(encoding="utf-8"))
    assert values["audit"] == fixture["defaults"], "chart audit defaults differ from push-audit"
    cases = [(case, None) for case in fixture["valid"]]
    cases += [(case, case["error"]) for case in fixture["invalid"]]
    with ThreadPoolExecutor(max_workers=4) as pool:
        problems = [p for p in pool.map(lambda item: check_case(fixture, *item), cases) if p]
    assert not problems, "\n".join(problems)
    print(f"ok   audit {len(cases)} shared configuration cases")


if __name__ == "__main__":
    main()
