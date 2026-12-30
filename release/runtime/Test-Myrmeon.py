"""Check local runtime identity, desktop bridge readiness, and real MCP stdio discovery."""
import argparse
import asyncio
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
from queue import Empty, Queue
import secrets
import subprocess
import sys
from threading import Thread
import time

from mcp import Client, StdioServerParameters


@contextmanager
def windows_job():
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.argtypes = (wintypes.LPVOID, wintypes.LPCWSTR)
    kernel.CreateJobObjectW.restype = wintypes.HANDLE
    kernel.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    kernel.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    job = kernel.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())

    def issue(operation, *arguments):
        if not operation(job, *arguments):
            raise ctypes.WinError(ctypes.get_last_error())

    try:
        yield (lambda child: issue(kernel.AssignProcessToJobObject, int(child._handle)),
               lambda: issue(kernel.TerminateJobObject, 42))
    finally:
        kernel.TerminateJobObject(job, 42)
        kernel.CloseHandle(job)


SCHEMA = "workbench-api/1"


def handshake(child, seconds):
    # Anonymous Windows pipes cannot be polled with select. A single deadline
    # covers both frames and a malformed bridge cannot buffer unbounded output.
    deadline = time.monotonic() + seconds
    frames = Queue()

    def receive():
        try:
            for _ in range(2):
                frames.put(child.stdout.readline(1 << 20))
        except OSError as error:
            frames.put(error)

    def frame():
        try:
            line = frames.get(timeout=max(0, deadline - time.monotonic()))
        except Empty as error:
            raise TimeoutError("desktop bridge handshake timed out") from error
        if isinstance(line, OSError):
            raise line
        if not line.endswith(b"\n"):
            raise RuntimeError("missing or oversized desktop bridge frame")
        message = json.loads(line.decode("utf-8"))
        if not isinstance(message, dict) or message.get("ok") is not True:
            raise RuntimeError("desktop bridge rejected handshake")
        return message

    Thread(target=receive, daemon=True).start()
    ready = frame()
    if ready.get("event") != "ready" or ready.get("schema") != SCHEMA:
        raise RuntimeError("invalid desktop bridge ready event")
    request = {"id": secrets.token_hex(16), "method": "hello", "params": {}}
    child.stdin.write(json.dumps(request).encode() + b"\n")
    child.stdin.flush()
    reply = frame()
    result = reply.get("result")
    if reply.get("id") != request["id"] or not isinstance(result, dict) or result.get("schema") != SCHEMA:
        raise RuntimeError("invalid desktop bridge hello reply")
    pid, methods = result.get("pid"), result.get("methods")
    if type(pid) is not int or not 0 < pid <= 0xffffffff:
        raise RuntimeError("invalid desktop bridge PID")
    if not isinstance(methods, list) or not {"captures.list", "research.runs"}.issubset(methods):
        raise RuntimeError("missing desktop bridge methods")
    return {"executable_present": True, "ready": True, "hello": True, "schema": SCHEMA,
            "bridge_pid": pid, "method_count": len(methods)}


@contextmanager
def desktop_bridge(root, env, seconds=15):
    bridge = root / "desktop/bridge/workbench_bridge.py"
    for path in (root / "desktop/Myrmeon.exe", bridge):
        if not path.is_file():
            raise FileNotFoundError(path)
    settings = {**env, "MYRMEON_DESKTOP_ROOT": str(root), "PYTHONDONTWRITEBYTECODE": "1"}
    settings.pop("MYRMEON_MCP_APPROVAL_FILE", None)
    # Gate the base interpreter before launching the venv redirector, so the
    # actual bridge and all its descendants are born inside our Windows Job.
    gate = ("import subprocess, sys\n"
            "if sys.stdin.buffer.read(1) != b'\\n': sys.exit(1)\n"
            "sys.exit(subprocess.call(sys.argv[1:]))")
    args = [sys._base_executable, "-I", "-B", "-S", "-c", gate, sys.executable, "-I", "-B", bridge]
    with windows_job() as (attach, terminate):
        with subprocess.Popen(args, cwd=root, env=settings, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
            try:
                attach(child)
                child.stdin.write(b"\n")
                child.stdin.flush()
                yield handshake(child, seconds)
                if child.poll() is not None:
                    raise RuntimeError("desktop bridge exited before disconnect")
                child.stdin.close()
                if child.wait(5) != 0:
                    raise RuntimeError("desktop bridge failed at disconnect")
            finally:
                try:
                    terminate()
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.wait(5)


def server_parameters(root, settings=None):
    settings = settings if settings is not None else {
        key: value for key, value in os.environ.items()
        if key.startswith("MYRMEON_") or key.upper() in (
            "PATH", "LOCALAPPDATA", "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY", "SSL_CERT_FILE"
        )
    }
    return StdioServerParameters(command=sys.executable,
        args=[str(root / "src/myrmeon/runtime/mcp_server.py")],
        env={**settings, "PYTHONUTF8": "1", "PYTHONDONTWRITEBYTECODE": "1"}, cwd=str(root))


async def diagnose(root):
    with desktop_bridge(root, os.environ) as desktop:
        pass
    version = subprocess.check_output([root / "bin/myrmeon-control.exe", "--version"],
                                      text=True, encoding="utf-8", timeout=15).strip()
    async with Client(server_parameters(root), mode="legacy", read_timeout_seconds=15) as client:
        tools = [tool.name for tool in (await client.list_tools()).tools]
        reply = await client.call_tool("get_session_context", {})
        activity = dict(reply.structured_content or {})
        activity.pop("documents", None)
        if not activity.get("ok") and activity.get("error") != "PERMISSION_DENIED":
            raise RuntimeError(f"get_session_context failed: {activity.get('error', 'INVALID_REPLY')}")
    return {"control": version, "tool_count": len(tools), "tools": sorted(tools),
            "activity": activity, "desktop": desktop}


def main():
    argparse.ArgumentParser(description=__doc__).parse_args()
    print(json.dumps(asyncio.run(diagnose(Path(__file__).resolve().parents[1])), indent=2))


if __name__ == "__main__":
    main()
