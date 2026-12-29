"""Verify both slices in a mounted disk image. Launch only on a clean CI Mac."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
BINARY = "Contents/MacOS/SearchAgent"
INFO = "Contents/Info.plist"
ICON = "Contents/Resources/SearchAgent.icns"


def output(*args):
    return subprocess.check_output(args, text=True, stderr=subprocess.STDOUT).strip()


def run(*args):
    subprocess.run(args, check=True)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def audit(app, version):
    assert not any(p.is_symlink() for p in app.rglob("*"))
    files = {str(p.relative_to(app)): sha(p) for p in app.rglob("*") if p.is_file()}
    assert set(files) == {INFO, BINARY, ICON, "Contents/_CodeSignature/CodeResources"}, set(files)
    props = plistlib.loads((app / INFO).read_bytes())
    for key, value in {
        "CFBundleIdentifier": "com.searchagent.desktop", "CFBundleExecutable": "SearchAgent",
        "CFBundlePackageType": "APPL", "CFBundleName": "Search Agent", "SearchAgentVersion": version,
        "CFBundleShortVersionString": version.split("-")[0], "LSMinimumSystemVersion": "14.0",
        "CFBundleIconFile": "SearchAgent.icns",
    }.items():
        assert props[key] == value, key
    major, minor, patch = map(int, version.split("-")[0].split("."))
    suffix = int(version.rsplit(".", 1)[1]) if "-" in version else 999
    assert props["CFBundleVersion"] == f"{major * 1000 + minor}.{patch}.{suffix}"
    assert props["NSHighResolutionCapable"] is True and "zh_CN" in props["CFBundleLocalizations"]
    assert (app / ICON).read_bytes()[:4] == b"icns"
    run("codesign", "--verify", "--deep", "--strict", "--verbose=2", app)
    signing = output("codesign", "-dvvv", app)
    assert "Signature=adhoc" in signing and "runtime" in signing
    binary = app / BINARY
    assert os.access(binary, os.X_OK)
    assert set(output("lipo", "-archs", binary).split()) == {"arm64", "x86_64"}
    for cpu in ("arm64", "x86_64"):
        commands = output("otool", "-arch", cpu, "-l", binary)
        assert re.search(r"^\s*minos 14\.0(?:\.0)?\s*$", commands, re.M)
        paths = re.findall(r"\bcmd LC_RPATH\b.*?\bpath (\S+)", commands, re.S)
        assert all(p in ("/usr/lib/swift", "@executable_path/../Frameworks") for p in paths)
        names = [line.strip().split(" (compatibility version")[0]
                 for line in output("otool", "-arch", cpu, "-L", binary).splitlines()[1:]]
        for name in names:
            assert name.startswith(("/System/Library/", "/usr/lib/")), name
        assert any("WebKit.framework" in n for n in names) and any("AppKit.framework" in n for n in names)
        print(f"{cpu} minos=14.0 system dependencies={len(names)}")
    print(f"Search Agent {version} ({props['CFBundleVersion']}) ad hoc, runtime, executable SHA-256 {files[BINARY]}")
    body = binary.read_bytes()
    for i, marker in enumerate((b"SEARCH_AGENT_QA_", b"MACOS_QA", b"search-agent.keychain",
                                b"com.searchagent.desktop.qa", b"/Users/", b"/private/var/folders/",
                                b"/Applications/Xcode", str(ROOT).encode(), b"node_modules/",
                                b"/.cargo/", b"/.rustup/", b"SEARCH_AGENT_API_DIGEST", b"sa-private-")):
        assert marker not in body, f"Unexpected test or developer path marker {i}"
    assert not re.search(rb"(?:gh[pousr]_|github_pat_|sk-)[A-Za-z0-9_-]{18,}", body), "Unexpected credential marker"
    return files


def launch(app, temp):
    assert os.environ.get("GITHUB_ACTIONS") == "true" and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted"
    home = Path.home() / "Library/Application Support"
    profile = home / "Search Agent"
    assert all(not (home / name).exists() for name in ("Search Agent", "Search Agent Backups"))
    helper = temp / "check-window"
    run("xcrun", "swiftc", "tests/macos/Launch.swift", "-o", helper)
    for _ in range(2):
        with subprocess.Popen([app / BINARY], env=dict(os.environ, SEARCH_AGENT_NO_UPDATE_CHECK="1"),
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
            try:
                subprocess.run([helper, str(process.pid)], check=True, timeout=70)
                assert process.wait(timeout=30) == 0
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
        assert json.loads((profile / "migration/state.json").read_bytes())["status"] == "fresh"
        assert json.loads((profile / "browser-session.json").read_bytes())["tabs"] == []
        assert not (profile / "agent-settings.json").exists()
        assert not any(profile.rglob("*.jsonl"))
    print("Copied app launched, quit and relaunched with empty settings on", platform.machine(), platform.mac_ver()[0])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--launch", action="store_true")
    parser.add_argument("--image", type=Path)
    args = parser.parse_args()
    os.chdir(ROOT)
    meta = json.loads(output("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"))
    version = next(p["version"] for p in meta["packages"] if p["name"] == "search-agent")
    name = f"Search-Agent-{version}-macOS-Universal.dmg"
    image = args.image or ROOT / "dist/artifacts" / name
    assert __debug__ and image.name == name and image.is_file()
    print(sha(image), name, flush=True)
    run("hdiutil", "verify", "-quiet", image)
    with tempfile.TemporaryDirectory() as tmp:
        temp = Path(tmp)
        mount = temp / "volume"
        mount.mkdir()
        copy = temp / "Search Agent.app"
        run("hdiutil", "attach", "-readonly", "-nobrowse", "-noautoopen", "-quiet", "-mountpoint", mount, image)
        try:
            names = {p.name for p in mount.iterdir()}
            assert not names - {copy.name, "Applications", ".fseventsd", ".Trashes", ".HFS+ Private Directory Data\r",
                                ".Spotlight-V100", ".metadata_never_index", ".VolumeIcon.icns"}, names
            assert os.readlink(mount / "Applications") == "/Applications"
            actual = mount / copy.name
            assert actual.is_dir() and not actual.is_symlink()
            manifest = audit(actual, version)
            run("ditto", actual, copy)
        finally:
            run("hdiutil", "detach", "-quiet", mount)
        update_test = temp / "update-test"
        run("xcrun", "swiftc", "-parse-as-library", "macos/Update.swift", "tests/macos/UpdateTests.swift",
            "-o", update_test)
        run(update_test, copy, image, version)
        assert {str(p.relative_to(copy)): sha(p) for p in copy.rglob("*") if p.is_file()} == manifest
        run("codesign", "--verify", "--deep", "--strict", copy)
        if args.launch:
            launch(copy, temp)


if __name__ == "__main__":
    main()
