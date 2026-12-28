"""Launch tests on an additional, never switched-to Windows desktop (pywin32)."""
import msvcrt
import os
import subprocess
from pathlib import Path

import win32api
import win32con
import win32event
import win32process
import win32service


class Desktop:
    def __init__(self, name):
        assert name.replace("-", "").replace("_","").isascii()
        assert name.replace("-", "").replace("_","").isalnum()
        self.name = "SearchAgent-" + name
        self.handle = win32service.CreateDesktop(self.name,0,win32con.GENERIC_ALL,None)

    def launch(self, argv, cwd, env=None):
        return Process(self, argv, cwd, env)


class Process:
    def __init__(self, desktop, argv, cwd, env):
        self.desktop = desktop
        self.argv = list(map(str,argv))
        exe = Path(self.argv[0]).resolve(strict=True)
        out = Path(__file__).resolve().parents[2]/"out"
        assert out in exe.parents and Path(self.argv[0]) == exe
        self.returncode = None
        si = win32process.STARTUPINFO()
        si.lpDesktop = "WinSta0\\" + desktop.name
        si.dwFlags=win32con.STARTF_USESTDHANDLES
        incoming, parent_in = os.pipe()
        parent_out, outgoing = os.pipe()
        parent_err, errors = os.pipe()
        self.stdin = os.fdopen(parent_in,"wb")
        self.stdout = os.fdopen(parent_out,"rb")
        self.stderr = os.fdopen(parent_err,"rb")
        try:
            streams = [msvcrt.get_osfhandle(v) for v in (incoming, outgoing, errors)]
            for handle in streams:
                os.set_handle_inheritable(handle,True)
            si.hStdInput, si.hStdOutput, si.hStdError = streams
            self.handle, thread, self.pid, _ = win32process.CreateProcess(
                str(exe),subprocess.list2cmdline(self.argv),None,None,True,
                subprocess.CREATE_NO_WINDOW|win32con.CREATE_UNICODE_ENVIRONMENT,env,str(cwd),si)
            thread.Close()
        finally:
            for fd in (incoming,outgoing,errors):
                os.close(fd)

    def poll(self):
        if self.returncode is None and win32event.WaitForSingleObject(self.handle,0)==win32event.WAIT_OBJECT_0:
            self.returncode = win32process.GetExitCodeProcess(self.handle)
        return self.returncode

    def wait(self,timeout=None):
        milliseconds = win32event.INFINITE if timeout is None else int(timeout*1000)
        if win32event.WaitForSingleObject(self.handle,milliseconds)!=win32event.WAIT_OBJECT_0:
            raise subprocess.TimeoutExpired(self.argv,timeout)
        return self.poll()

    def kill(self):
        # Only the dedicated stdin-driven desktop QA executable.
        assert Path(self.argv[0]).name.startswith("qa") and self.argv[1]=="--qa"
        win32api.TerminateProcess(self.handle,1)
