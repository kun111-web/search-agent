"""Pipe driver for a QA-only .app and a generated WebKit data store."""
import json
import os
from pathlib import Path
import platform
import select
import statistics
import subprocess
import time

ROOT = Path(__file__).resolve().parents[2]
APP = ROOT / "out/macos-qa/Search Agent QA.app/Contents/MacOS/SearchAgent"


def wait(condition, context, seconds=24):
    deadline = time.monotonic() + seconds
    while True:
        value = condition()
        if value:
            return value
        if time.monotonic() >= deadline:
            raise AssertionError(context)
        time.sleep(0.16)


def processes():
    result = {}
    for line in subprocess.check_output(["ps", "-axo", "pid=,%cpu=,rss=,comm="], text=True).splitlines():
        cols = line.strip().split(None, 3)
        if len(cols) == 4:
            pid, cpu, rss, name = cols
            result[int(pid)] = (float(cpu), int(rss) / 1024, "WebKit" in name)
    return result


class App:
    def __init__(self, temp):
        assert __debug__ and platform.system() == "Darwin" and b"SEARCH_AGENT_QA_KEYCHAIN_DIR" in APP.read_bytes()
        self.dir = temp
        self.profile = temp / "Search Agent"
        self.args = [APP, temp, (temp / "id").read_text()]
        self.env = dict(os.environ, SEARCH_AGENT_QA_KEYCHAIN_DIR=str(temp / "keys"),
                        TMPDIR=str(temp.parent) + "/")
        self.baseline = set(processes())
        self.proc = subprocess.Popen(self.args, env=self.env, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)
        self.pending = b""
        self.finished = False
        try:
            info = self.receive(70)
            machine = platform.machine()
            assert info.get("ready") and info.get("cpu") == {"arm64":0x0100000C, "x86_64":0x01000007}[machine]
            print("Native QA window ready on", machine, platform.mac_ver()[0], flush=True)
        except BaseException:
            self.kill()
            raise

    def __enter__(self):
        return self

    def kill(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait(timeout=8)
        self.finished = True

    def __exit__(self, kind, *_):
        if self.proc.poll() is not None:
            if not kind and not self.finished:
                raise RuntimeError("Unexpected exit from the QA application")
            return
        try:
            if not kind:
                self.send("quit")
                self.ended()
        finally:
            self.kill()

    def send(self, op, name="", **args):
        line = json.dumps(dict(op=op, name=name, **args), ensure_ascii=False)
        self.proc.stdin.write(line.encode() + b"\n")

    def receive(self, timeout=32):
        deadline = time.monotonic() + timeout
        while b"\n" not in self.pending:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not select.select([self.proc.stdout], [], [], remaining)[0]:
                raise TimeoutError("No reply from AppKit")
            part = os.read(self.proc.stdout.fileno(), 65536)
            if not part:
                raise RuntimeError("AppKit stopped with code " + str(self.proc.wait(timeout=4)))
            self.pending += part
        raw, self.pending = self.pending.split(b"\n", 1)
        data = json.loads(raw)
        if "fatal" in data:
            print("Panel initialization checks", data.get("toolbar"), data.get("collector"))
        if "fatal" in data or "error" in data:
            raise AssertionError("Native protocol error " + str(data.get("error", "startup")) +
                                 " line " + str(data.get("line", 0)))
        return data

    def call(self, op, name="", **args):
        self.send(op, name, **args)
        result = self.receive()
        return json.loads(result["json"]) if "json" in result else result["value"]

    def ended(self):
        assert self.receive().get("terminating")
        assert self.receive().get("ended")
        assert self.proc.wait(timeout=12) == 0
        self.finished = True

    def js(self, expression, name="collector"):
        return self.call("js", name, source=expression)

    def state(self):
        return self.call("state")

    def check(self, expr, name="collector", seconds=25):
        try:
            return wait(lambda: self.js(expr, name), "Expected " + expr, seconds)
        except AssertionError:
            print("Panel counters", self.js("[rawTotal,screenedCount,collectRunning,agentOn,"
                                            "document.querySelectorAll('#articles article').length,"
                                            "!!document.querySelector('#app-issue')]"))
            raise

    def api(self, method, *args, name="collector"):
        return self.js("window.browser." + method + "(..." + json.dumps(args) + ")", name)

    def click(self, selector, name="collector"):
        self.js("document.querySelector(" + json.dumps(selector) + ").click()", name)

    def tab(self, url, new=False):
        before = self.state()["activeTabId"]
        self.api("createTab" if new else "navigate", url, name="toolbar")

        def current():
            state = self.state()
            if (not state["loading"] and state["displayUrl"] == url
                    and (not new or before != state["activeTabId"])):
                return state["activeTabId"]
        return wait(current, "Tab did not load")

    def sample(self, stage, count=6):
        # The exclusive CI runner may reparent XPC processes to launchd.
        # Include WebKit processes born after the baseline, regardless of PPID.
        rows = []
        for _ in range(count):
            time.sleep(1)
            table = processes()
            group = [table[self.proc.pid]]
            group.extend(row for pid, row in table.items() if pid not in self.baseline and row[2])
            rows.append([sum(t[i] for t in group) for i in (0, 1)] + [len(group)-1])
        metrics = {"stage": stage, "cpu": platform.machine(), "samples": count,
                   "meanCPU": round(statistics.mean(r[0] for r in rows), 1),
                   "peakCPU": round(max(r[0] for r in rows), 1),
                   "meanMiB": round(statistics.mean(r[1] for r in rows), 1),
                   "peakMiB": round(max(r[1] for r in rows), 1),
                   "peakWebKit": max(r[2] for r in rows)}
        print("Sample", json.dumps(metrics), flush=True)
        assert metrics["peakWebKit"] > 0
        if os.environ.get("GITHUB_ACTIONS") == "true" and os.environ.get("GITHUB_STEP_SUMMARY"):
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
                if stage == "idle":
                    summary.write(f"### Native app and WebKit on {metrics['cpu']} · macOS {platform.mac_ver()[0]}\n\n")
                    summary.write(f"Each state has {count} one-second observations. "
                                  "CPU is summed across cores. RSS includes shared memory. "
                                  "WebKit includes new processes since the app launch baseline.\n\n")
                    summary.write("| State | Mean CPU | Peak CPU | Mean RSS (MiB) | Peak RSS (MiB) | Peak WebKit processes |\n")
                    summary.write("| --- | ---: | ---: | ---: | ---: | ---: |\n")
                summary.write(f"| {stage} | {metrics['meanCPU']}% | {metrics['peakCPU']}% | "
                              f"{metrics['meanMiB']} | {metrics['peakMiB']} | {metrics['peakWebKit']} |\n")
        return metrics
