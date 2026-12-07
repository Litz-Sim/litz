#!/usr/bin/env python3
"""Attach the GitHub trusted publisher to every workspace crate on crates.io.

Trusted publishing cannot create a crate, so a crate that has never been
published has to go up once with a developer token before this script can
attach the workflow. After that first publish, this is the whole setup a new
crate needs.

The token comes from CARGO_REGISTRY_TOKEN or ~/.cargo/credentials.toml and is
never printed. `--check` audits without writing and exits nonzero when a
publisher is missing, which makes it usable as a release preflight.
"""

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[1]
API = "https://crates.io/api/v1"
OWNER = "Litz-Sim"
REPOSITORY = "litz"
WORKFLOW = "publish.yml"


def crates_io_token():
    from_env = os.environ.get("CARGO_REGISTRY_TOKEN")
    if from_env:
        return from_env
    path = pathlib.Path.home() / ".cargo/credentials.toml"
    try:
        text = path.read_text()
    except FileNotFoundError:
        sys.exit(f"no crates.io token: set CARGO_REGISTRY_TOKEN or write {path}")
    # A token belongs to the section it sits under. Read only the two spellings
    # Cargo uses for crates.io, never a mirror's token.
    section, found = "", {}
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        header = re.fullmatch(r"\[(.+)\]", line)
        if header:
            section = header.group(1)
            continue
        value = re.fullmatch(r'token\s*=\s*"([^"]*)"', line)
        if value:
            found[section] = value.group(1)
    for name in ("registries.crates-io", "registry", ""):
        if found.get(name):
            return found[name]
    sys.exit(f"no crates.io token in {path}")


def request(url, token, payload=None):
    headers = {
        "Accept": "application/json",
        "User-Agent": "litz-release (https://github.com/Litz-Sim/litz)",
        "Authorization": f"Bearer {token}",
    }
    data = None
    if payload is not None:
        data = json.dumps(payload).encode()
        headers["Content-Type"] = "application/json"
    http_request = urllib.request.Request(
        url, data=data, headers=headers, method="POST" if data is not None else "GET"
    )
    try:
        with urllib.request.urlopen(http_request, timeout=30) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as error:
        raw = error.read().decode(errors="replace")
        try:
            return error.code, json.loads(raw)
        except json.JSONDecodeError:
            return error.code, raw


def call(url, token, payload=None):
    # crates.io rate-limits the API; a short backoff is enough for this volume.
    for attempt in range(4):
        status, body = request(url, token, payload)
        if status != 429 or attempt == 3:
            return status, body
        time.sleep(5 * (attempt + 1))
    return status, body


def workspace_crates():
    result = subprocess.run(
        [str(ROOT / "tools/publish-crates.sh"), "--list"],
        check=True,
        capture_output=True,
        text=True,
    )
    return [line.strip() for line in result.stdout.splitlines() if line.strip()]


def audit(name, token):
    quoted = urllib.parse.quote(name)
    status, body = call(
        f"{API}/trusted_publishing/github_configs?crate={quoted}", token
    )
    if status == 404:
        return "missing", None
    if status != 200:
        return "error", body
    configs = body.get("github_configs", [])
    if not configs:
        return "missing", None
    expected = (OWNER, REPOSITORY, WORKFLOW, None)
    for config in configs:
        actual = (
            config.get("repository_owner"),
            config.get("repository_name"),
            config.get("workflow_filename"),
            config.get("environment"),
        )
        if actual == expected:
            return "ok", config
    return "wrong", configs[0]


def crate_exists(name, token):
    status, _ = call(f"{API}/crates/{urllib.parse.quote(name)}", token)
    return status == 200


def add_publisher(name, token):
    payload = {
        "github_config": {
            "crate": name,
            "repository_owner": OWNER,
            "repository_name": REPOSITORY,
            "workflow_filename": WORKFLOW,
            "environment": None,
        }
    }
    return call(f"{API}/trusted_publishing/github_configs", token, payload)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--check",
        action="store_true",
        help="audit only; exit nonzero unless every publisher is correct",
    )
    parser.add_argument(
        "--crate",
        action="append",
        metavar="NAME",
        help="limit the run to one crate; repeatable",
    )
    args = parser.parse_args()

    token = crates_io_token()
    names = args.crate or workspace_crates()
    if not names:
        sys.exit("no crates found")

    missing, wrong, failed = [], [], []
    for name in names:
        state, config = audit(name, token)
        if state == "ok":
            print(f"ok      {name}")
        elif state == "missing":
            print(f"missing {name}")
            missing.append(name)
        elif state == "wrong":
            owner = config.get("repository_owner")
            repo = config.get("repository_name")
            workflow = config.get("workflow_filename")
            environment = config.get("environment")
            print(
                f"wrong   {name}: has {owner}/{repo} {workflow} "
                f"environment={environment}; expected {OWNER}/{REPOSITORY} "
                f"{WORKFLOW} environment=None"
            )
            wrong.append(name)
        else:
            print(f"error   {name}: {config}")
            failed.append(name)

    if args.check:
        if not missing and not wrong and not failed:
            print("\nall publishers configured")
            return
        if missing:
            print(f"\n{len(missing)} missing: {' '.join(missing)}")
        print(f"\n{len(missing) + len(wrong) + len(failed)} crate(s) need attention")
        sys.exit(1)

    for name in missing:
        if not crate_exists(name, token):
            print(
                f"skip    {name}: not on crates.io yet; publish its first version "
                f"with `cargo publish -p {name} --registry crates-io --locked`, "
                "then rerun this script"
            )
            failed.append(name)
            continue
        status, body = add_publisher(name, token)
        if status in (200, 201):
            print(f"added   {name}: {body.get('github_config', {}).get('id', '?')}")
        else:
            print(f"failed  {name}: HTTP {status} {body}")
            failed.append(name)
        time.sleep(0.4)

    if wrong:
        print(
            f"\n{len(wrong)} crate(s) have a different publisher; fix them on "
            "crates.io rather than adding a second config"
        )
    if wrong or failed:
        sys.exit(1)
    print(f"\nall {len(names)} publishers configured")


if __name__ == "__main__":
    main()
