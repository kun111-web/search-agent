"""Exercise the Chinese NSIS wizard on an isolated Windows desktop.

Only the installer compiled with -Qa, with its separately scoped Rust helper,
can pass the case guard. No calls send input to the user's desktop.
"""
import ctypes
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib
from uuid import uuid4

import win32api
import pywintypes
import win32con
import win32gui
import win32process
import win32service

from driver import ROOT, save, sha256, wait
from hidden_process import Desktop

sys.path.insert(0, str(ROOT/"tests"))
from package_verify import current_install, FRESH_GUID

BASE = ROOT/"out"/"qa-setup"
send = ctypes.windll.user32.SendMessageTimeoutW
send.argtypes = [w.HWND,w.UINT,w.WPARAM,w.LPARAM,w.UINT,w.UINT,ctypes.POINTER(ctypes.c_size_t)]
send.restype = w.LPARAM


def message(hwnd, code, param=0, data=0):
    result=ctypes.c_size_t()
    if not send(int(hwnd),code,param,data,0x0002,1200,ctypes.byref(result)):
        raise TimeoutError("隔离安装器窗口没有响应")
    return result.value


def label(hwnd):
    buf=ctypes.create_unicode_buffer(1500)
    message(hwnd,win32con.WM_GETTEXT,len(buf),ctypes.addressof(buf))
    return buf.value


def wizard(root, setup, version, destination, repair, hosted):
    assert __debug__
    display="Search Agent Rust"
    package=BASE/"package"
    assert setup==package/("Isolated Setup "+version+" x64.exe")
    assert setup==setup.resolve(strict=True)
    assert sha256(setup)==(package/"isolated.sha256").read_text(encoding="ascii").strip()
    assert root.resolve(strict=True)==root and destination.is_relative_to(root)
    assert root.name.startswith("case-ui-") and root.parent==BASE
    env=dict(os.environ,TEMP=str(root/"Temp"),TMP=str(root/"Temp"),LOCALAPPDATA=str(root/"Local"),
             APPDATA=str(root/"Roaming"),SEARCH_AGENT_SETUP_CASE=root.name)
    env.pop("SEARCH_AGENT_SETUP_FAULT",None)
    if hosted:
        # WebView2 on hosted Windows Server can reject a secondary desktop
        # with ERROR_INVALID_WINDOW_HANDLE. Use the disposable VM's own
        # desktop. All messages below are still scoped to the QA stub PID.
        assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
        assert os.environ.get("GITHUB_ACTIONS") == "true" and os.environ.get("RUNNER_OS") == "Windows"
        assert Path(os.environ["GITHUB_WORKSPACE"]).resolve(strict=True) == ROOT
        handle=win32service.GetThreadDesktop(win32api.GetCurrentThreadId())
        proc=subprocess.Popen([str(setup)],cwd=root,env=env,creationflags=subprocess.CREATE_NO_WINDOW)
    else:
        desk=Desktop(root.name+("-repair" if repair else "-fresh"))
        handle=desk.handle
        proc=desk.launch([str(setup)],root,env)
    def elements():
        assert proc.poll() is None, proc.returncode
        rows=[]
        def add(hwnd,_=None):
            if win32process.GetWindowThreadProcessId(hwnd)[1]==proc.pid and win32gui.IsWindowVisible(hwnd):
                cls=win32gui.GetClassName(hwnd)
                if cls in ("Static","Button","Edit","#32770"):
                    rows.append((hwnd,cls,win32gui.GetDlgCtrlID(hwnd),label(hwnd)))
            return True
        try:
            for hwnd in handle.EnumDesktopWindows():
                if win32process.GetWindowThreadProcessId(hwnd)[1]==proc.pid and win32gui.IsWindowVisible(hwnd):
                    add(hwnd)
                    win32gui.EnumChildWindows(hwnd,add,None)
        except pywintypes.error as error:
            # Before the first dialog is created there may be no top-level
            # window at all. A transition may destroy its controls mid-read.
            if error.winerror in (0,1400):
                return []
            raise
        return rows
    def containing(text):
        rows=elements()
        return rows if any(text in r[3] for r in rows) else None
    def advance(rows):
        buttons=[r for r in rows if r[1]=="Button" and r[2]==win32con.IDOK]
        assert len(buttons)==1 and win32gui.IsWindowEnabled(buttons[0][0]),buttons
        win32gui.PostMessage(buttons[0][0],win32con.BM_CLICK,0,0)
        return buttons[0][3]
    result=[]
    try:
        welcome="已安装相同版本" if repair else "将为当前用户安装"
        rows=wait(lambda:containing(welcome),"欢迎页",15)
        assert any(display+" "+version in r[3] for r in rows)
        if repair:
            assert any(str(destination) in r[3] for r in rows)
        result.append(advance(rows))
        if not repair:
            rows=wait(lambda:containing("浏览"),"选择目录页",5)
            edit,=[r for r in rows if r[1]=="Edit" and r[3]==str(root/"Programs"/display)]
            choice=ctypes.create_unicode_buffer(str(destination))
            assert message(edit[0],win32con.WM_SETTEXT,0,ctypes.addressof(choice))
            assert label(edit[0])==str(destination)
            result.append(advance(rows))
        rows=wait(lambda:containing("已完成程序安装和启动检查"),"安装或启动检查未完成",50,.2)
        assert any("登录" in r[3] for r in rows)
        result.append(advance(rows))
        assert proc.wait(8)==0
        return result
    except BaseException:
        if proc.poll() is None:
            try:
                print("Isolated wizard diagnostics",[(r[1],r[2],r[3][:140]) for r in elements()],flush=True)
            finally:
                # Only this script's private -Qa stub, never a dependent app.
                if proc.poll() is None:
                    if hosted:
                        proc.terminate()
                    else:
                        win32api.TerminateProcess(proc.handle,3)
                    proc.wait(8)
        raise


def main():
    if not __debug__:
        raise RuntimeError("Requires Python assertions")
    version=tomllib.loads((ROOT/"Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    package=BASE/"package"/("Isolated Setup "+version+" x64.exe")
    assert package.resolve(strict=True)==package
    assert sha256(package)==(BASE/"package/isolated.sha256").read_text(encoding="ascii").strip()
    host=(current_install(),current_install(FRESH_GUID))
    folder=BASE/("case-ui-"+uuid4().hex[:12])
    folder.mkdir()
    assert folder.resolve()==folder and folder.parent==BASE
    for sub in ("Temp","Desktop","Local","Roaming","Menu","Programs"):
        (folder/sub).mkdir()
    old=folder/"Roaming/Search Agent/agent-settings.json"
    old.parent.mkdir()
    old.write_text("{}",encoding="utf-8")
    destination=folder/"中文 自选目录"/"Search Agent Rust"
    hosted=sys.argv[1:]==["--hosted-runner"]
    assert hosted or not sys.argv[1:]
    data={"case":folder.name,"package":sha256(package),"version":version,
          "desktop":"ephemeral-vm" if hosted else "off-input"}
    try:
        for mode in ("fresh","repair"):
            data[mode]=wizard(folder,package,version,destination,mode=="repair",hosted)
            for p in [destination/"Search Agent.exe",destination/"Uninstall Search Agent.exe",
                      folder/"Desktop/Search Agent Rust.lnk",folder/"Menu/Search Agent Rust.lnk"]:
                assert p.is_file() and p.stat().st_size>0 and p.resolve()==p
            assert not (folder/"Programs/Search Agent Rust/Search Agent.exe").exists()
            assert old.read_text(encoding="utf-8")=="{}"
            assert not (folder/"Roaming/Search Agent Rust/agent-settings.json").exists()
        data["installedBytes"]=sum(p.stat().st_size for p in destination.rglob("*") if p.is_file())
        data["customDirectory"]=True
        data["installedApp"]=sha256(destination/"Search Agent.exe")
    finally:
        assert (current_install(),current_install(FRESH_GUID))==host,"宿主安装记录变化"
    save(BASE/("wizard-"+version+".json"),data)
    print(json.dumps(data,ensure_ascii=False),flush=True)


if __name__=="__main__":
    main()
