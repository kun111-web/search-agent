"""Join verified platform artifacts and compare their names with both download tables."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def version():
    output = subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT)
    name = next(p["version"] for p in json.loads(output)["packages"] if p["name"] == "search-agent")
    assert re.fullmatch(r"\d+\.\d+\.\d+(?:-(?:alpha|beta|rc)\.\d+)?", name)
    if os.getenv("GITHUB_REF_TYPE") == "tag":
        assert "v" + name == os.environ["GITHUB_REF_NAME"]
    return name


def sha(path):
    with path.open("rb") as stream:
        h = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
        return h.hexdigest()


def files(ver):
    prefix = "Search-Agent-" + ver
    return (prefix + "-Windows-x64-Setup.exe", prefix + "-Windows-x64-Portable.exe",
            prefix + "-macOS-Universal.dmg")


def check_links(text, ver):
    base = "https://github.com/kun111-web/search-agent/releases/download/v" + ver + "/"
    anchor = -1
    for name in (*files(ver), "SHA256SUMS.txt"):
        position = text.index("](" + base + name + ")")
        assert anchor < position < 3500, "Missing or misplaced download link"
        anchor = position


def machine(path):
    with path.open("rb") as stream:
        assert stream.read(2) == b"MZ"
        stream.seek(60)
        stream.seek(struct.unpack("<I", stream.read(4))[0])
        assert stream.read(4) == b"PE\0\0"
        return struct.unpack("<H", stream.read(2))[0]


def verify(folder, windows, ver, create=False):
    setup, app, mac = files(ver)
    sums = folder / "SHA256SUMS.txt"
    expected = {setup, app, mac}
    if not create:
        expected.add(sums.name)
    assert {p.name for p in folder.iterdir()} == expected, "Unexpected release contents"
    assert all(p.is_file() and not p.is_symlink() for p in folder.iterdir())
    record = json.loads(windows.read_text(encoding="utf-8-sig"))
    assert record["version"] == ver and record["fresh"] and record["kind"] == "online"
    assert not record.get("personal") and not record.get("apiDigest")
    assert record["publisher"].startswith("CN=Microsoft Corporation,")
    assert machine(folder / setup) == 0x14C  # NSIS bootstrap stub
    assert machine(folder / app) == 0x8664
    with (folder / mac).open("rb") as stream:
        stream.seek(-512, 2)
        assert stream.read(4) == b"koly"
    digests = {name: sha(folder / name) for name in files(ver)}
    assert digests[setup] == record["package"] and digests[app] == record["app"]
    body = "".join(value + "  " + name + "\n" for name, value in digests.items())
    if create:
        with sums.open("xb") as target:
            target.write(body.encode("ascii"))
    assert sums.read_bytes() == body.encode("ascii")
    print(body, end="")
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            summary.write(f"### Search Agent {ver}\n\nVerified downloads from commit ")
            summary.write(subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True))
            summary.write("\n~~~\n" + body + "~~~\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("folder", type=Path)
    parser.add_argument("windows_record", type=Path)
    parser.add_argument("--create", action="store_true")
    parser.add_argument("--notes", type=Path)
    args = parser.parse_args()
    if not __debug__:
        raise RuntimeError("Python assertions must be enabled")
    ver = version()
    check_links((ROOT / "README.md").read_text(encoding="utf-8"), ver)
    if args.notes:
        check_links(args.notes.read_text(encoding="utf-8"), ver)
    verify(args.folder, args.windows_record, ver, args.create)
