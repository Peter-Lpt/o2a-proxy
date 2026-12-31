#!/usr/bin/env python3
"""Offline release checks shared by CI, tag builds and local maintainers."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def read(relative):
    return json.loads((ROOT / relative).read_text(encoding="utf-8"))


def rust_version(manifest, package):
    result = subprocess.check_output([
        "cargo", "metadata", "--offline", "--no-deps", "--locked", "--format-version", "1",
        "--manifest-path", manifest,
    ], cwd=ROOT)
    return next(p["version"] for p in json.loads(result)["packages"] if p["name"] == package)


def validate(tag):
    tauri = read("desktop/src-tauri/tauri.conf.json")
    versions = {
        "package.json": read("desktop/package.json")["version"],
        "tauri.conf.json": tauri["version"],
        "desktop/Cargo.toml": rust_version("desktop/src-tauri/Cargo.toml", "o2a-desktop"),
        "workspace engine": rust_version("Cargo.toml", "o2a-engine"),
    }
    print("  ".join(f"{k}={v}" for k, v in versions.items()))
    if len(set(versions.values())) != 1:
        sys.exit("Version mismatch")
    if tag is not None and tag != "v" + tauri["version"]:
        sys.exit("Release tag mismatch")
    if "o2a-engine" not in tauri["build"]["beforeBuildCommand"]:
        sys.exit("Desktop build does not include engine")
    for os_name in ("linux", "macos", "windows"):
        bundle = read(f"desktop/src-tauri/tauri.{os_name}.conf.json")["bundle"]
        resources = bundle["resources"]
        engine = "o2a-engine.exe" if os_name == "windows" else "o2a-engine"
        if resources.get("../../target/release/" + engine) != engine:
            sys.exit(f"{os_name}: missing matching engine resource")
        if "VibeBar-LICENSE" not in resources.values():
            sys.exit(f"{os_name}: missing third-party notice")
        for path, destination in resources.items():
            if destination != engine and not (ROOT / "desktop/src-tauri" / path).is_file():
                sys.exit(f"{os_name}: missing {path}")
        print(f"{os_name}: {engine}, license OK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", default=os.getenv("GITHUB_REF_NAME")
                        if os.getenv("GITHUB_REF_TYPE") == "tag" else None)
    validate(parser.parse_args().tag)
