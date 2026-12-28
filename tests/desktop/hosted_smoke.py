"""Compare isolated WebView2 startup conditions on an ephemeral Windows runner."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import uuid

from driver import APP, ROOT
from hidden_process import Desktop


def main():
    assert __debug__ and sys.platform == "win32" and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted"
    assert APP.name == "qa.exe" and rb"out\qa-rust\cases" in APP.read_bytes()
    base = ROOT / "out/qa-setup"
    key = "case-ui-" + uuid.uuid4().hex[:12]
    root = base / key
    root.mkdir(parents=True)
    assert root == root.resolve()
    for name in ("Local", "Roaming", "Temp"):
        (root / name).mkdir()
    custom = root / "中文 自选目录/Search Agent Rust/qa.exe"
    custom.parent.mkdir(parents=True)
    shutil.copyfile(APP, custom)
    for name, redirect, short, gpu, ascii_name, private in [
        ("wizard", True, False, True, False, True),
        ("short", True, True, True, False, True),
        ("host-folders", False, False, True, False, True),
        ("software", True, False, False, False, True),
        ("ascii", True, False, True, True, True),
        ("hidden", True, False, True, False, False),
    ]:
        temp = root / ("Temp" if short else "Local/Search Agent Rust Setup/ui-probe")
        temp.mkdir(exist_ok=True, parents=True)
        env = dict(os.environ, TEMP=str(temp), TMP=str(temp), SEARCH_AGENT_SETUP_CASE=key)
        if redirect:
            env.update(LOCALAPPDATA=str(root / "Local"), APPDATA=str(root / "Roaming"))
        if not gpu:
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = "--disable-gpu"
        exe = APP if ascii_name else custom
        args = [str(exe), "--setup-smoke"]
        if private:
            desk = Desktop(key + "-" + name)
            proc = desk.launch(args, exe.parent, env)
            code = proc.wait(70)
            raw = proc.stderr.read(8192)
        else:
            result = subprocess.run(args, cwd=exe.parent, env=env, capture_output=True,
                                    creationflags=subprocess.CREATE_NO_WINDOW, timeout=70)
            code, raw = result.returncode, result.stderr
        text = raw.decode("utf-8", errors="replace")
        stages = [s for s in ("创建 WebView2 环境失败", "加载工具栏失败", "加载采集助手失败") if s in text]
        print(name, "exit", code, stages, re.findall(r"0x[0-9a-fA-F]+", text), flush=True)


if __name__ == "__main__":
    main()
