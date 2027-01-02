#!/usr/bin/env python3
"""Measure kernel and component startup for a committed revision on macOS.

Builds optimized binaries in a temporary checkout with keyring's in-memory
backend. Signed component payloads are copied from the installed desktop app.
Use the same installed app, machine and run count for comparisons.
"""
import argparse
import http.client
import json
import os
from pathlib import Path
import select
import shutil
import statistics
import subprocess
import tempfile
import time

NAMES = ("sin90", "documents")


def prepare(cli, resources, work, env):
    for name in NAMES:
        dest = work / name
        shutil.copytree(resources / (name + "-module"), dest)
        command = [cli, "package-integrity", "generate", "--root", dest]
        for binary in sorted((dest / "bin").iterdir()):
            if binary.is_file():
                command.extend(("--executable", binary.relative_to(dest)))
        subprocess.run(command, env=env, check=True, stdout=subprocess.DEVNULL)


def read_api(conn, token, name, *, wait_for_component=False):
    conn.request("GET", "/api/v1/" + name, headers={"Authorization": "Bearer " + token})
    response = conn.getresponse()
    body = response.read()
    if wait_for_component and response.status == 503:
        return None
    if response.status != 200:
        raise RuntimeError(f"{name} returned HTTP {response.status}")
    return json.loads(body)


def sample(daemon, root, env, names):
    with tempfile.TemporaryFile() as log:
        start = time.monotonic()
        def elapsed():
            return round(1000 * (time.monotonic() - start), 1)
        process = subprocess.Popen([daemon, "serve", "--port", "0", "--auth-mode", "legacy-single-token", "--ready-omit-token"],
                                   env=env, stdout=subprocess.PIPE, stderr=log)
        try:
            if not select.select([process.stdout], [], [], 30)[0]:
                raise TimeoutError("daemon did not publish readiness within 30s")
            if json.loads(process.stdout.readline())["type"] != "ready":
                raise RuntimeError("unexpected daemon output")
            info = json.loads((root / "daemon.json").read_text())
            conn = http.client.HTTPConnection("127.0.0.1", info["port"], timeout=5)
            try:
                read_api(conn, info["token"], "health")
                health = elapsed()
                if not names:
                    return {"health_ms": health}
                sin90_ms = None
                while time.monotonic() - start < 30:
                    if sin90_ms is None:
                        today = read_api(conn, info["token"], "sin90/today", wait_for_component=True)
                        if today is not None:
                            sin90_ms = elapsed()
                    rows = read_api(conn, info["token"], "components")["components"]
                    states = {row["id"]: row["state"] for row in rows}
                    if sin90_ms is not None and all(states.get(name) == "ready" for name in names):
                        return {"health_ms": health, "sin90_today_ms": sin90_ms, "components_ready_ms": elapsed()}
                    time.sleep(0.015)
                raise TimeoutError(f"component readiness timed out: {states}")
            finally:
                conn.close()
        finally:
            process.terminate()
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            process.stdout.close()


def measure(resources, binaries, runs):
    cli = binaries / "agent24"
    daemon = binaries / "agent24d"
    samples = {"empty": [], "installed": [], "restarted": []}
    with tempfile.TemporaryDirectory(prefix="agent24-startup-") as directory:
        work = Path(directory)
        env = {"HOME": directory, "PATH": os.environ["PATH"], "TMPDIR": directory}
        prepare(cli, resources, work, env)
        for i in range(runs):
            cases = ("empty", "installed") if i % 2 == 0 else ("installed", "empty")
            for case in cases:
                with tempfile.TemporaryDirectory(dir=work) as profile:
                    root = Path(profile)
                    run_env = dict(env, HOME=profile, AGENT24_DATA_DIR=profile, A24_OS_PACKAGES=str(root / "packages"))
                    names = NAMES if case == "installed" else ()
                    for name in names:
                        subprocess.run([cli, "os", "install", work / name], env=run_env,
                                       check=True, stdout=subprocess.DEVNULL)
                    for label in ((case, "restarted") if names else (case,)):
                        row = sample(daemon, root, run_env, names)
                        samples[label].append(row)
                        print(json.dumps(dict(run=i + 1, case=label, **row)), flush=True)
    for case, rows in samples.items():
        medians = {k: statistics.median(row[k] for row in rows) for k in rows[0]}
        print(json.dumps(dict(case=case, runs=len(rows), medians=medians)))


def build_and_measure(revision, resources, runs):
    repo = Path(__file__).resolve().parents[1]
    commit = subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", revision + "^{commit}"], cwd=repo, text=True,
    ).strip()
    with tempfile.TemporaryDirectory(prefix="a24-build-") as temp:
        checkout = Path(temp) / "source"
        subprocess.run(["git", "worktree", "add", "--detach", checkout, commit], cwd=repo, check=True)
        try:
            rust = checkout / "rust"
            for crate in ("agent24-idoris", "agent24-comm"):
                manifest = rust / "crates" / crate / "Cargo.toml"
                # agent24-idoris was removed on 2026-12-30; older commits still have it.
                if not manifest.exists():
                    continue
                contents = manifest.read_text()
                # Both manifests use keyring with default-features=false. Drop
                # the macOS backend in this private copy only.
                contents = contents.replace('["apple-native"]', '[]').replace('"apple-native",', '')
                manifest.write_text(contents)
            features = subprocess.check_output(
                ["cargo", "tree", "-i", "keyring", "-e", "features"], cwd=rust, text=True,
            )
            if 'keyring feature "apple-native"' in features:
                raise RuntimeError("build still has access to the macOS keychain")
            subprocess.run(["cargo", "build", "--release", "-p", "agent24d", "-p", "agent24-cli"],
                           cwd=rust, check=True)
            print(json.dumps({"commit": commit, "profile": "release", "credentials": "mock"}), flush=True)
            measure(resources, rust / "target" / "release", runs)
        finally:
            subprocess.run(["git", "worktree", "remove", "--force", checkout], cwd=repo, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resources", type=Path, default=Path("/Applications/Agent24.app/Contents/Resources"))
    parser.add_argument("--revision", default="HEAD")
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    build_and_measure(args.revision, args.resources.resolve(), args.runs)


if __name__ == "__main__":
    main()
