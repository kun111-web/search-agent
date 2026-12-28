"""Audit a local production package. The only invocation is /S /VERIFY.

The independent SEARCH_AGENT_SETUP_CASE guard in the NSIS stub and Rust
helper blocks every normal install/probe in case a self-test switch is lost.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import time
import winreg

import pefile


ROOT = Path(__file__).resolve().parents[1]
GUID = "8ebf2603-4df6-548c-811b-57ee8f332d23"
FRESH_GUID = "512246b6-27f9-4a77-ab66-748d66b28e6e"
OUT = ROOT/"out"/"qa-setup"
NO_WINDOW = subprocess.CREATE_NO_WINDOW


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream,"sha256").hexdigest()


def current_install(guid=GUID):
    # Read only installation identity. No profile, settings or browser data.
    rows = []
    for view in (winreg.KEY_WOW64_32KEY,winreg.KEY_WOW64_64KEY):
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER,
                    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\"+guid,
                    0, winreg.KEY_READ|view) as key:
                version=winreg.QueryValueEx(key,"DisplayVersion")[0]
                command=winreg.QueryValueEx(key,"UninstallString")[0]
                assert command.startswith('"')
                path=Path(command.split('"')[1])
                assert path.name=="Uninstall Search Agent.exe" and path.is_absolute()
                rows.append((version,digest(path),digest(path.parent/"Search Agent.exe")))
        except FileNotFoundError:
            rows.append(None)
    return rows


def arch(path):
    with path.open("rb") as f:
        assert f.read(2)==b"MZ"
        f.seek(60)
        f.seek(struct.unpack("<I", f.read(4))[0])
        assert f.read(4)==b"PE\0\0"
        return hex(struct.unpack("<H", f.read(2))[0])


def portable_pe(path, version):
    with pefile.PE(str(path), fast_load=True) as pe:
        pe.parse_data_directories(directories=[1, 2, 13])  # imports, resources, delay-load imports
        dlls = sorted({lib.dll.decode("ascii").lower()
                       for field in ("DIRECTORY_ENTRY_IMPORT", "DIRECTORY_ENTRY_DELAY_IMPORT")
                       for lib in getattr(pe, field, [])})
        assert dlls
        for dll in dlls:
            assert not re.search(r"^(?:vcruntime|msvcp\d|concrt|node|electron|chrome|libssl|webview2loader)",dll),dll
        meta = [table.entries for group in pe.FileInfo for node in group
                for table in getattr(node,"StringTable",[])]
        assert meta and all(entry[b"ProductName"] == b"Search Agent" and
                            entry[b"ProductVersion"].decode("ascii") == version and
                            entry[b"FileVersion"].decode("ascii") == version for entry in meta)
        resources = {e.id:e for e in pe.DIRECTORY_ENTRY_RESOURCE.entries}
        assert {3,14,16} <= resources.keys()
        icon=(ROOT/"assets/icon.ico").read_bytes()
        count=struct.unpack_from("<H",icon,4)[0]
        assert 0 < count <= 256
        pictures={pe.get_data(lang.data.struct.OffsetToData,lang.data.struct.Size)
                  for node in resources[3].directory.entries for lang in node.directory.entries}
        for index in range(count):
            size,offset=struct.unpack_from("<II",icon,14+16*index)
            assert size and icon[offset:offset+size] in pictures,"original icon missing"
        return dict(imports=dlls,product="Search Agent",version=version,matchedIconImages=count)


def check_contents(content):
    # Reject build-time provider payloads and configuration embedding support.
    for marker in (b"api.bundle", b"SEARCH_AGENT_API_DIGEST", b"sa-private-"):
        assert marker not in content and marker.decode().encode("utf-16le") not in content
    # Decode only consecutive UTF-16 code units. Globally stripping NULs
    # joins unrelated CRT locale strings (e.g. "sk-SK" and its neighbours).
    wide = b"\n".join(m.group()[::2] for m in re.finditer(rb"(?:[\x20-\x7e]\0){5,}",content))
    for encoded in (content,wide):
        assert not re.search(rb"(?i)[a-z]:[\\/]Users[\\/]",encoded), "build profile leaked"
        assert not re.search(rb"(?:sk-|gh[pousr]_)[A-Za-z0-9_\-]{18,}",encoded), "possible credential"
    for marker in (b"out/qa-rust/cases",rb"out\qa-rust\cases",b"SEARCH_AGENT_SETUP_FAULT",b"qa-window",
                   b"qa-temporary",b"node_modules/electron",b"legacy_driver.cjs",b"-----BEGIN PRIVATE KEY"):
        assert marker not in content,marker


def signatures(paths):
    script = r"""
$ErrorActionPreference='Stop'
$env:PSModulePath = Join-Path $PSHOME 'Modules'
$paths = ConvertFrom-Json $env:SA_AUDIT_PATHS
foreach($p in $paths) {
    $s = Get-AuthenticodeSignature -LiteralPath $p
    [ordered]@{status=[string]$s.Status; microsoft=[bool]($s.SignerCertificate.Subject -match '^CN=Microsoft Corporation,')} | ConvertTo-Json -Compress
}
"""
    powershell = Path(os.environ["SystemRoot"])/"System32/WindowsPowerShell/v1.0/powershell.exe"
    output = subprocess.check_output([str(powershell),"-NoProfile","-NonInteractive","-Command",script],
                env=dict(os.environ,SA_AUDIT_PATHS=json.dumps([str(p) for p in paths])),
                creationflags=NO_WINDOW,timeout=100)
    rows = [json.loads(line) for line in output.splitlines() if line.strip()]
    assert len(rows)==len(paths) and rows[-1]=={"status":"Valid","microsoft":True}
    assert all(r["status"] in ("Valid","NotSigned") for r in rows)
    return dict(zip((p.name for p in paths),rows))


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path)
    parser.add_argument("--seven", default=str(Path(os.environ["ProgramFiles"])/"7-Zip/7z.exe"))
    args=parser.parse_args()
    if not __debug__ or not (ROOT/"Cargo.toml").is_file():
        raise RuntimeError("Requires project root and Python assertions")
    meta=json.loads(subprocess.check_output(["cargo","metadata","--locked","--no-deps","--format-version","1"],cwd=ROOT))
    version=next(pkg["version"] for pkg in meta["packages"] if pkg["name"]=="search-agent")
    target=Path(meta["target_directory"])
    display="Search Agent Rust"
    name="Search.Agent.Setup.exe"
    component="MicrosoftEdgeWebview2Setup.exe"
    manifest=json.loads((target/(name+".json")).read_text(encoding="utf-8-sig"))
    assert manifest["kind"]=="online"
    assert manifest["version"]==version and manifest["component"]==component
    assert manifest["publisher"].startswith("CN=Microsoft Corporation,")
    built=ROOT/"dist"/"rust"/name
    exe=(args.package or built).resolve(strict=True)
    assert name==exe.name and digest(exe)==manifest["package"]
    assert manifest["fresh"] and not manifest.get("personal") and not manifest.get("apiDigest")
    assert digest(built)==manifest["package"]
    assert digest(built.with_name("Search.Agent.exe"))==manifest["app"]
    assert "verify-package" in (ROOT/"installer/search-agent.nsi").read_text(encoding="utf-8")
    OUT.mkdir(parents=True,exist_ok=True)
    folder=Path(tempfile.mkdtemp(prefix="verify-",dir=OUT))
    print(folder,flush=True)
    # A hosted Windows account can have a short (8.3) TEMP alias. A shell
    # link resolves its target to the long name. Use the same spelling at
    # creation and validation time without weakening the installer's checks.
    base = Path(tempfile.gettempdir()).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="sa-verify-", dir=base) as scratch:
        audit(args,version,manifest,display,component,target,exe,folder,Path(scratch))


def audit(args,version,manifest,display,component,target,exe,folder,scratch):
    tmp=scratch/"tmp"
    tmp.mkdir()
    dest=scratch/"unpacked"
    subprocess.run([args.seven,"x","-y",str(exe),"-o"+str(dest)],cwd=folder,
                   check=True,creationflags=NO_WINDOW,stdout=subprocess.PIPE)
    names={"modern-wizard.bmp","System.dll","nsDialogs.dll","Search Agent.exe","search-agent-setup.exe",
           "Uninstall Search Agent.exe",component}
    files=[p for p in dest.rglob("*") if p.is_file()]
    assert {p.name for p in files}==names and len(files)==len(names),files
    assert all(p.parent==dest/"$PLUGINSDIR" for p in files)
    details={p.name: {"size":p.stat().st_size, "sha256":digest(p)} for p in files}
    assert digest(target/component)==manifest["runtime"]
    for n,key in [("Search Agent.exe","app"),("search-agent-setup.exe","helper"),(component,"runtime")]:
        member=dest/"$PLUGINSDIR"/n
        assert digest(member)==manifest[key],n
        details[n]["machine"]=arch(member)
        if n!=component:
            assert arch(member)=="0x8664"
            check_contents(member.read_bytes())
    members = [dest/"$PLUGINSDIR"/n for n in ("Search Agent.exe","search-agent-setup.exe","Uninstall Search Agent.exe")]
    pe_info = {p.name:portable_pe(p,version) for p in [exe,*members]}
    signed = signatures([exe,*members,dest/"$PLUGINSDIR"/component])
    helper=(dest/"$PLUGINSDIR"/"search-agent-setup.exe").read_bytes()
    assert b"Verified=1" in helper and b"SEARCH_AGENT_SETUP_CASE" in helper
    assert component.encode() in helper
    assert "公开版包含非空 API 默认值".encode() in helper
    assert "自检备份缺失".encode() in helper and "隔离测试不能使用交付版安装助手".encode() in helper
    environment=dict(os.environ,TEMP=str(tmp),TMP=str(tmp),SEARCH_AGENT_SETUP_CASE="verify-production")
    before=(current_install(),current_install(FRESH_GUID))
    # Verify that the exact extracted helper rejects its normal detection
    # path in this environment, before allowing any invocation of the stub.
    guard=dest/"$PLUGINSDIR"/"search-agent-setup.exe"
    blocked=subprocess.run([str(guard),"probe"],cwd=folder,env=environment,creationflags=NO_WINDOW,timeout=10)
    assert blocked.returncode==1 and "隔离测试不能使用交付版安装助手" in (guard.parent/"result.ini").read_text(encoding="utf-16")
    started=time.perf_counter()
    process=subprocess.Popen([str(exe),"/S","/VERIFY"],cwd=folder,env=environment,creationflags=NO_WINDOW)
    smoke_pids=set()
    observed=set()
    installed=None
    try:
        import psutil
        parent=psutil.Process(process.pid)
        while process.poll() is None:
            assert time.perf_counter()-started<180, "self-check timed out"
            try:
                for child in parent.children(True):
                    try:
                        if child.name().lower()=="search agent.exe":
                            assert "--setup-smoke" in child.cmdline()
                            smoke_pids.add(child.pid)
                            path=Path(child.exe())
                            assert tmp in path.parents
                            observed.add("smoke")
                            if installed is None:
                                installed=sum(f.stat().st_size for f in path.parent.glob("*.exe"))
                                assert digest(path)==details["Search Agent.exe"]["sha256"]
                    except (psutil.NoSuchProcess, FileNotFoundError):
                        pass
            except psutil.NoSuchProcess:
                pass
            for root in tmp.glob("*/check-*"):
                for relative,label in [(f"Desktop/{display}.lnk","desktop"),(f"Menu/{display}.lnk","menu"),
                        (f"Roaming/{display} Backups","backup"),(f"Local/{display} Setup/user.dat","registry")]:
                    if (root/relative).exists():
                        observed.add(label)
            time.sleep(.025)
    finally:
        status=process.wait(timeout=140)
        assert (current_install(),current_install(FRESH_GUID))==before, "host registration or program fingerprint changed"
    data=dict(version=version,kind=manifest["kind"],publicDefaultsChecked=True,packageSHA256=digest(exe),size=exe.stat().st_size,stub=arch(exe),
              contents=details,pe=pe_info,authenticode=signed,exitCode=status,smokePids=sorted(smoke_pids),observed=sorted(observed),
              installedExeBytes=installed,seconds=round(time.perf_counter()-started,2),
              hostRegistrationAndExecutableDigestsUnchanged=True)
    print({k:v for k,v in data.items() if k not in ("contents","pe","authenticode")})
    assert status==0 and len(smoke_pids)==2
    assert {"desktop","menu","registry","backup"} <= observed
    assert not list(tmp.glob("*/check-*"))
    data["verified"]=True
    (folder/"report.json").write_text(json.dumps(data,ensure_ascii=False,indent=2)+"\n",encoding="utf-8")
    print("PASS",folder/"report.json",flush=True)


if __name__=="__main__":
    main()
