"""Build a self-contained app from Cargo's version, the icon and native sources."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
MINIMUM = "14.0"
BUNDLE_ID = "com.searchagent.desktop"
CHIPS = {"arm64": "aarch64-apple-darwin", "x86_64": "x86_64-apple-darwin"}


def output(*args):
    return subprocess.check_output(args, text=True, cwd=ROOT).strip()


def run(*args, env=None):
    subprocess.run(args, check=True, cwd=ROOT, env=env)


def prepare(qa):
    host = platform.machine()
    if sys.platform != "darwin" or host not in CHIPS:
        raise SystemExit("Use native macOS on Apple Silicon or Intel. On Windows use cargo xtask dist.")
    if output("sysctl", "-in", "sysctl.proc_translated") == "1":
        raise SystemExit("Run in a native arm64 terminal with the arm64 Rust toolchain.")
    if not ("host: " + CHIPS[host]) in output("rustc", "-Vv"):
        raise SystemExit("Rust does not match this Mac. Install the native stable toolchain with rustup.")
    if sys.version_info < (3, 9):
        raise SystemExit("Python 3.9 or later is required. Install Xcode and its command line tools.")
    for tool in ("swiftc", "lipo", "iconutil", "codesign", "hdiutil", "sips", "strip"):
        if not shutil.which(tool):
            raise SystemExit("Missing " + tool + ". Install Xcode and select its Developer directory using xcode-select.")
    sdk = output("xcrun", "--sdk", "macosx", "--show-sdk-version")
    if int(sdk.split(".")[0]) < 14:
        raise SystemExit("Select an Xcode installation with the macOS 14 SDK or later.")
    meta = json.loads(output("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"))
    version = next(p["version"] for p in meta["packages"] if p["name"] == "search-agent")
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-(?:alpha|beta|rc)\.\d+)?", version):
        raise SystemExit("Invalid Search Agent version in Cargo.toml")
    cpus = [host] if qa else list(CHIPS)
    print(f"Search Agent {version} | macOS {platform.mac_ver()[0]} | SDK {sdk} | host {host} | targets {cpus}", flush=True)
    for cpu in cpus:
        target = CHIPS[cpu]
        lib = Path(output("rustc", "--print", "target-libdir", "--target", target))
        if not any(lib.glob("libstd-*.rlib")):
            if not shutil.which("rustup"):
                raise SystemExit(f"Install rustup and run rustup target add {target}")
            run("rustup", "target", "add", target)
    return version, cpus, Path(meta["target_directory"])


def path_counts(file):
    # Only expose counts and categories in diagnostics, never host path values.
    body = file.read_bytes()
    return {key: body.count(prefix) for key, prefix in {
        "home":b"/Users/", "project":os.fsencode(ROOT),
        "dependencies":b"/.cargo/", "toolchain":b"/.rustup/",
        "temp":b"/private/var/folders/", "sdk":b"/Applications/Xcode",
    }.items() if prefix in body}


def compile_slice(temp, cpu, target_dir, qa):
    target = CHIPS[cpu]
    env = dict(os.environ, MACOSX_DEPLOYMENT_TARGET=MINIMUM)
    flags = []
    remap = []
    for prefix in [Path.home(), ROOT, temp, os.getenv("CARGO_HOME"), os.getenv("RUSTUP_HOME")]:
        if prefix:
            if prefix != temp:
                flags.append(f"--remap-path-prefix={prefix}=/build")
            remap.extend(["-file-prefix-map", f"{prefix}=/build", "-debug-prefix-map", f"{prefix}=/build"])
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    env.pop("RUSTFLAGS", None)
    mode = ["--features", "macos-qa"] if qa else ["--release"]
    run("cargo", "rustc", "--locked", "--lib", "--crate-type", "staticlib", "--target", target, *mode, env=env)
    library = target_dir / target / ("debug" if qa else "release") / "libsearch_agent.a"
    if not library.is_file():
        raise SystemExit("Cargo did not produce the requested static library for " + target)
    sources = sorted(Path("macos").glob("*.swift"))
    options = ["-O", "-whole-module-optimization"]
    if not qa:
        # The final linker, not Cargo, emits the Mach-O. Remove its OSO paths
        # and local symbols before signing the two slices together.
        options.extend(["-Xlinker", "-S"])
    if qa:
        sources.append(Path("tests/macos/Scenario.swift"))
        options = ["-D", "MACOS_QA"]
    binary = temp / ("SearchAgent-" + cpu)
    run("xcrun", "swiftc", "-swift-version", "5", "-target", f"{cpu}-apple-macos{MINIMUM}",
        "-parse-as-library", *options, *remap, "-import-objc-header", "macos/Core.h", *sources, library,
        "-framework", "Security", "-framework", "SystemConfiguration", "-framework", "CoreFoundation",
        "-framework", "CoreServices", "-liconv", "-lresolv", "-Xlinker", "-dead_strip", "-o", binary, env=env)
    if not qa:
        before = path_counts(binary)
        run("xcrun", "strip", "-S", "-x", binary)
        after = path_counts(binary)
        print(f"{cpu} build path counts before strip={before}, after={after}", flush=True)
        if after:
            print("Rust archive path counts:", path_counts(library), flush=True)
            raise SystemExit("The executable contains development paths. Inspect the path mappings before signing.")
    if output("lipo", "-archs", binary) != cpu:
        raise SystemExit("The Mach-O slice has an unexpected architecture")
    return binary


def icon(temp, destination):
    folder = temp / "SearchAgent.iconset"
    folder.mkdir()
    for points in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            name = f"icon_{points}x{points}" + ("@2x" if scale == 2 else "") + ".png"
            pixels = str(points * scale)
            output("sips", "-z", pixels, pixels, "assets/icon.png", "--out", folder / name)
    run("iconutil", "-c", "icns", "-o", destination, folder)


def package(temp, app, version, slices, qa):
    mac = app / "Contents/MacOS"
    resources = app / "Contents/Resources"
    mac.mkdir(parents=True)
    resources.mkdir()
    icon(temp, resources / "SearchAgent.icns")
    binary = mac / "SearchAgent"
    if qa:
        shutil.copy2(slices[0], binary)
    else:
        run("lipo", "-create", *slices, "-output", binary)
    binary.chmod(0o755)
    short = version.split("-")[0]
    major, minor, patch = map(int, short.split("."))
    suffix = int(version.rsplit(".", 1)[1]) if "-" in version else 999
    info = {
        "CFBundleDevelopmentRegion": "zh_CN", "CFBundleLocalizations": ["zh_CN"],
        "CFBundleDisplayName": app.stem, "CFBundleName": app.stem,
        "CFBundleIdentifier": BUNDLE_ID + (".qa" if qa else ""),
        "CFBundleExecutable": binary.name, "CFBundleIconFile": "SearchAgent.icns",
        "CFBundleInfoDictionaryVersion": "6.0", "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": short,
        "CFBundleVersion": f"{major * 1000 + minor}.{patch}.{suffix}",
        "SearchAgentVersion": version, "LSMinimumSystemVersion": MINIMUM,
        "NSHighResolutionCapable": True, "NSPrincipalClass": "NSApplication",
        "NSAppTransportSecurity": {"NSAllowsArbitraryLoadsInWebContent": True, "NSAllowsLocalNetworking": True},
        "NSSupportsAutomaticTermination": False, "NSSupportsSuddenTermination": False,
    }
    (app / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
    run("codesign", "--force", "--sign", "-", "--timestamp=none", "--options", "runtime", app)
    run("codesign", "--verify", "--strict", "--deep", "--verbose=2", app)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--qa", action="store_true", help="Build a separate native test host only")
    qa = parser.parse_args().qa
    os.chdir(ROOT)
    version, cpus, target = prepare(qa)
    out = ROOT / ("out/macos-qa" if qa else "dist/macos")
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="build-", dir=out) as scratch:
        temp = Path(scratch)
        slices = [compile_slice(temp, cpu, target, qa) for cpu in cpus]
        stage = temp / "volume"
        app = stage / ("Search Agent QA.app" if qa else "Search Agent.app")
        package(temp, app, version, slices, qa)
        destination = out / app.name
        if destination.exists() or destination.is_symlink():
            # Never recursively replace an unrelated application at a build path.
            if destination.is_symlink():
                raise SystemExit("Refusing to replace a symlink at the output path.")
            old = plistlib.loads((destination / "Contents/Info.plist").read_bytes())
            if old.get("CFBundleIdentifier") != BUNDLE_ID + (".qa" if qa else ""):
                raise SystemExit("The output directory belongs to another application.")
            destination.rename(temp / "previous.app")
        app.rename(destination)
        if qa:
            print("Native test host built in out/macos-qa")
            return
        run("ditto", destination, app)
        (stage / "Applications").symlink_to("/Applications")
        filename = f"Search-Agent-{version}-macOS-Universal.dmg"
        image = temp / filename
        run("hdiutil", "create", "-quiet", "-volname", "Search Agent", "-format", "UDZO",
            "-fs", "HFS+", "-srcfolder", stage, image)
        run("hdiutil", "verify", "-quiet", image)
        public = ROOT / "dist/artifacts"
        public.mkdir(parents=True, exist_ok=True)
        image.replace(public / filename)
        print(hashlib.sha256((public / filename).read_bytes()).hexdigest(), filename)


if __name__ == "__main__":
    main()
