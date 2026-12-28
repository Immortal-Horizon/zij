"""Fail before granting registry credentials or running expensive release jobs."""
import os
from pathlib import Path
import re
import subprocess
import tomllib

EXPECTED = set("""
zij zij-acp zij-app-client zij-audio zij-browser zij-client zij-config zij-engine
zij-protocol zij-sandbox zij-sandbox-bsd zij-sandbox-linux zij-sandbox-windows
zij-stt zij-stt-sherpa zij-tools zij-tts zij-tts-sherpa zij-tui zij-vad zij-vad-sherpa zij-voice
""".split())
PRIVATE = {"zij-platform-ci"}


def load(path):
    return tomllib.loads(Path(path).read_text(encoding="utf-8"))


workspace = load("Cargo.toml")["workspace"]
version = workspace["package"]["version"]
tag = os.environ["RELEASE_TAG"]
if not re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", tag) or tag != "v" + version:
    raise SystemExit(f"Expected stable workspace tag v{version}, got {tag!r}")

packages = [load(path)["package"] for path in Path("crates").glob("*/Cargo.toml")]
public = {p["name"] for p in packages if "publish" not in p}
private = {p["name"] for p in packages if p.get("publish") is False}
if public != EXPECTED or private != PRIVATE or len(packages) != len(EXPECTED | PRIVATE):
    raise SystemExit(f"Review changed publication set: {public=}, {private=}")
for package in packages:
    if package["version"] != {"workspace": True}:
        raise SystemExit(f'{package["name"]} must inherit the workspace version')

sdk = [p for p in load("Cargo.lock")["package"] if p["name"].startswith("neurust-")]
required = {name for name in workspace["dependencies"] if name.startswith("neurust-")}
if not required.issubset({p["name"] for p in sdk}) or any(
    p.get("source") != "registry+https://github.com/rust-lang/crates.io-index"
    or not p.get("checksum") for p in sdk
):
    raise SystemExit("Publish Neurust first, then commit a crates.io Cargo.lock without path patches")

revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
    print(f"revision={revision}\nversion={version}", file=output)
