"""Hidden, disposable WebView2 QA. No host browser automation or production profile."""
from __future__ import annotations
import hashlib
import json
import os
import queue
import subprocess
import threading
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "out" / "qa-rust"
APP = OUT / "app" / "qa.exe"
NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def case(name):
    path = OUT / "cases" / (name + "-" + uuid.uuid4().hex[:12])
    path.mkdir(parents=True)
    return path


def wait(test, title, timeout=12, interval=0.065):
    start = time.perf_counter()
    while time.perf_counter() - start < timeout:
        result = test()
        if result:
            return result
        time.sleep(interval)
    raise AssertionError(title)


def dump(v):
    return json.dumps(v, ensure_ascii=False, separators=(",", ":"))


def save(file, obj):
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(json.dumps(obj, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


class Driver:
    def __init__(self, path, executable=APP, station=False, desktop=False):
        self.start = time.perf_counter()
        self.path = path
        self.user = path / "Roaming" / "Search Agent"
        self.downloads = path / "Downloads" / "Search Agent"
        self.serial = 0
        self.output = queue.Queue()
        assert path.parent == OUT / "cases" and path.is_dir()
        # Dedicated IPC harness compiled with desktop-qa. Never launch the
        # production binary with a QA flag (it does not accept a profile).
        assert executable.parent == OUT / "app" and executable.name.startswith("qa")
        binary = executable.read_bytes()
        if rb"out\qa-rust\cases" not in binary or b"--qa" not in binary:
            raise RuntimeError("预期 desktop-qa 隔离程序，拒绝启动")
        del binary
        self.start = time.perf_counter()
        self.exe = executable
        self.station=station
        self.desktop=desktop
        assert not (desktop and station)
        args=[str(executable), "--qa", path.name]
        if desktop:
            from hidden_process import Desktop
            desk = desktop if isinstance(desktop, Desktop) else Desktop(path.name)
            assert desk.name == "SearchAgent-" + path.name
            self.start = time.perf_counter()
            self.process = desk.launch(args+["--hidden-desktop"], ROOT)
        else:
            self.process = subprocess.Popen(
                args + (["--station"] if station else []),
                cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, creationflags=NO_WINDOW,
            )
        threading.Thread(target=self._read, daemon=True).start()
        try:
            self.ready = self._receive(50)
            assert self.ready["ready"]
            name = self.ready.get("profileName","Search Agent")
            assert name in ("Search Agent", "Search Agent Rust")
            self.user = path / "Roaming" / name
            self.downloads = path / "Downloads" / name
            self.elapsed = time.perf_counter() - self.start
        except BaseException:
            self._abort()
            raise

    def _read(self):
        for line in self.process.stdout:
            self.output.put(line)
        self.output.put(None)

    def _receive(self, timeout):
        msg = self.output.get(timeout=timeout)
        if msg is None:
            raise RuntimeError(self.process.stderr.read().decode(errors="replace") or "驱动已退出")
        return json.loads(msg)

    def call(self, cmd, timeout=15, **kwargs):
        self.serial += 1
        message = dump(dict(cmd=cmd, id=self.serial, **kwargs))
        self.process.stdin.write(message.encode("utf-8") + b"\n")
        self.process.stdin.flush()
        response = self._receive(timeout)
        assert response["id"] == self.serial, response
        if response.get("error"):
            raise AssertionError(response["error"])
        return response["result"]

    def info(self):
        state = self.call("info")
        if self.station:
            assert state.get("privateStation") is True, "未使用独立窗口站"
        elif self.desktop:
            assert state.get("offInput") is True and not state.get("privateStation"), "必须使用独立后台桌面"
        else:
            assert not state["visible"], "测试窗口意外显示"
        return state

    def js(self, script, target="collector"):
        return self.call("eval", target=target, js=script)

    def check(self, script, target="collector", timeout=12):
        return wait(lambda: self.js(script, target), target + " 等待超时 " + script[:170], timeout)

    def click(self, selector, target="collector"):
        code = "(()=>{const b=document.querySelector(" + dump(selector) + ");if(!b||b.disabled)return false;b.click();return true})()"
        assert self.js(code, target), "找不到可用按钮 " + target + "/" + selector

    def point(self, selector, target="page", modifiers=0):
        code = "(()=>{const b=document.querySelector(" + dump(selector) + ");if(!b)return false;b.scrollIntoView({block:'center'});const r=b.getBoundingClientRect();return [r.left+r.width/2,r.top+r.height/2]})()"
        x, y = self.check(code, target)
        for event in ("mouseMoved", "mousePressed", "mouseReleased"):
            self.call("mouse", target=target, x=x, y=y, event=event, modifiers=modifiers)

    def fill(self, values, target="collector"):
        script = "(()=>{for(const [id,v] of Object.entries(" + dump(values) + ")){const e=document.getElementById(id);e.value=v;e.dispatchEvent(new Event('input',{bubbles:true}))}return true})()"
        assert self.js(script, target), "表单输入失败"

    def tab(self, address, new=False, timeout=12):
        if new:
            before = len(self.info()["tabs"])
            self.click("#new-tab", "toolbar")
            wait(lambda: len(self.info()["tabs"]) > before and self.info()["tabs"][-1]["ready"], "新标签未就绪")
        # A restored tab may still be creating its controller. Type into a
        # focused omnibox as a user would so history updates cannot overwrite it.
        def has_controller():
            info = self.info()
            return any(t["id"] == info["activeTabId"] and t.get("layout",t["ready"]) for t in info["tabs"])
        wait(has_controller, "活动标签尚未创建")
        self.js("(()=>{const field=document.querySelector('#url');field.focus();field.value=" +
                dump(address) + ";field.dispatchEvent(new Event('input',{bubbles:true}));" +
                "document.querySelector('#omnibox').requestSubmit()})()", "toolbar")
        wait(lambda: self.info()["displayUrl"] == address and not self.info()["loading"], "导航失败 " + address, timeout)
        return self.info()["activeTabId"]

    def shot(self, target, name=None):
        time.sleep(0.12)
        return Path(self.call("shot", target=target, name=name or target))

    def errors(self):
        return {name: self.js("document.getElementById('app-issue')?.textContent||''", name)
                for name in ("toolbar", "collector")}

    def _abort(self):
        if self.process.poll() is None:
            self.process.stdin.close()
            try:
                self.process.wait(timeout=12)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()

    def stopped(self,expected=0):
        assert self.process.wait(timeout=30) == expected, self.process.stderr.read().decode(errors="replace")
        try:
            import psutil
        except ImportError:
            return
        pid = self.ready["webPid"]
        wait(lambda: not psutil.pid_exists(pid), "WebView2 主进程未释放", timeout=8)
        # Only processes launched on this case's private UDF are considered.
        def no_runtime():
            for proc in psutil.process_iter(["name"]):
                if (proc.info["name"] or "").lower() != "msedgewebview2.exe":
                    continue
                try:
                    if any(self.path.name in part for part in proc.cmdline()):
                        return False
                except (psutil.NoSuchProcess, psutil.AccessDenied):
                    continue
            return True
        wait(no_runtime, "WebView2 子进程未释放", timeout=8)

    def close(self):
        try:
            if self.process.poll() is None:
                self.call("quit")
            self.stopped()
        finally:
            self._abort()

    def __enter__(self):
        return self

    def __exit__(self, kind, error, *_):
        if kind and self.process.poll() is None:
            try:
                save(self.path / "failed.json", {"errors": self.errors(), "state": self.info(),
                                                "events": self.call("events")})
            except Exception:
                pass
        self.close()
