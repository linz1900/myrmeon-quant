"""Verify disjoint Windows CPU masks on a PAPER service and desktop stdio bridge."""
import argparse
import ctypes
import json
import os
from pathlib import Path
from queue import Empty, Queue
import socket
import subprocess
import time
from threading import Thread


def windows():
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
    api.OpenProcess.restype = ctypes.c_void_p
    api.GetCurrentProcess.restype = ctypes.c_void_p
    api.GetProcessAffinityMask.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_size_t), ctypes.POINTER(ctypes.c_size_t)]
    api.GetProcessGroupAffinity.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint16), ctypes.POINTER(ctypes.c_uint16)]
    api.SetProcessAffinityMask.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    api.CloseHandle.argtypes = [ctypes.c_void_p]
    return api


def current(pid=None):
    if os.name != "nt":
        return {f"g0:{cpu}" for cpu in os.sched_getaffinity(pid or 0)}
    api = windows()
    handle = api.OpenProcess(0x0400, 0, pid) if pid else api.GetCurrentProcess()
    assert handle, ctypes.get_last_error()
    try:
        mask, system = ctypes.c_size_t(), ctypes.c_size_t()
        count, group = ctypes.c_uint16(1), ctypes.c_uint16()
        assert api.GetProcessGroupAffinity(handle, ctypes.byref(count), ctypes.byref(group))
        assert count.value == 1 and api.GetProcessAffinityMask(handle, ctypes.byref(mask), ctypes.byref(system))
        return {f"g{group.value}:{cpu}" for cpu in range(ctypes.sizeof(mask) * 8) if mask.value & (1 << cpu)}
    finally:
        if pid:
            api.CloseHandle(handle)


def restrict(cpus):
    indexes = {int(cpu.split(":")[1]) for cpu in cpus}
    if os.name != "nt":
        os.sched_setaffinity(0, indexes)
    else:
        api = windows()
        assert api.SetProcessAffinityMask(api.GetCurrentProcess(), sum(1 << cpu for cpu in indexes)), ctypes.get_last_error()
    assert current() == cpus


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def write(path, obj):
    path.write_text(json.dumps(obj, indent=2) + "\n", encoding="utf-8")
    return path


def until(predicate, seconds=12):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            result = predicate()
            if result:
                return result
        except (OSError, ValueError):
            pass
        time.sleep(0.05)
    raise RuntimeError("observable process evidence did not arrive")


def stop(process):
    if process.poll() is None:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(process.pid)],
                       capture_output=True, check=True, timeout=10)
    process.wait(10)


def bridge_env(out):
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("MYRMEON_")}
    env.update(MYRMEON_DESKTOP_STATE=str(out / "desktop-state"),
               MYRMEON_UI_CAPTURE_ROOTS=str(out / "raw"), PYTHONDONTWRITEBYTECODE="1")
    return env


def bridge_pid(process, seconds=20):
    # Windows select() cannot wait for anonymous pipes. Bound both the number
    # and size of frames and share one deadline across startup and hello.
    frames = Queue()

    def receive():
        try:
            for _ in range(2):
                frames.put(process.stdout.readline(1 << 20))
        except OSError as error:
            frames.put(error)

    deadline = time.monotonic() + seconds
    Thread(target=receive, daemon=True).start()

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

    ready = frame()
    schema = "workbench-api/1"
    if ready.get("event") != "ready" or ready.get("schema") != schema:
        raise RuntimeError("invalid desktop bridge ready event")
    process.stdin.write(b'{"id":"cpu-fixture","method":"hello","params":{}}\n')
    process.stdin.flush()
    reply = frame()
    result = reply.get("result")
    if reply.get("id") != "cpu-fixture" or not isinstance(result, dict) or result.get("schema") != schema:
        raise RuntimeError("invalid desktop bridge hello reply")
    # A Windows venv redirector may have a different PID from its interpreter.
    pid = result.get("pid")
    if type(pid) is not int or not 0 < pid <= 0xffffffff:
        raise RuntimeError("invalid desktop bridge PID")
    return pid


def bind_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def verify(args):
    if os.name != "nt":
        raise RuntimeError("the desktop affinity witness requires Windows")
    if not __debug__:
        raise RuntimeError("verification requires Python assertions")
    if not args.bridge.is_file():
        raise FileNotFoundError(args.bridge)
    out = args.output
    out.mkdir(parents=True)
    env = bridge_env(out)
    supervisor = args.bin / "myrmeon-supervisor.exe"
    service = args.bin / "myrmeon-trading-service.exe"
    baseline = current()

    def query(*argv, error=None):
        result = subprocess.run([supervisor, *argv], capture_output=True, timeout=12, env=env)
        if error:
            assert result.returncode and error.encode() in result.stderr, result.stderr
            return
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    topology = query("--cpu-topology")
    write(out / "topology.json", topology)
    eligible = [core for core in topology["cores"] if core["complete_in_allowed_set"]]
    assert len(eligible) >= 2
    config_test = out / "preview.json"
    assert query("--cpu-plan", write(config_test, {}))["policy"] == "OS_DEFAULT"
    service_pick = {"count": 1}
    if any(core["kind"] == "performance" for core in eligible):
        service_pick["kind"] = "performance"
    preview = query("--cpu-plan", write(config_test, {"cpu_affinity": service_pick}))
    assert query("--cpu-plan", write(config_test, {"cpu_affinity": {"cores": preview["placements"]["backend"]["core_ids"]}}))["placements"] == preview["placements"]
    if sum(len(core["logical_siblings"]) for core in eligible) == len(topology["allowed_processors"]):
        query("--cpu-plan", write(config_test, {"cpu_affinity": {"count": len(eligible)}}),
              error="CPU_AFFINITY_REQUIRES_UI_PROCESSORS")
    smt = next(core for core in eligible if len(core["logical_siblings"]) > 1)
    query("--cpu-plan", write(config_test, {"cpu_affinity": {"cores": [smt["logical_siblings"][1]]}}),
          error="CPU_AFFINITY_COMPLETE_CORE_UNAVAILABLE")
    limited_mask = baseline - {smt["logical_siblings"][1]}
    try:
        restrict(limited_mask)
        limited = query("--cpu-topology")
        assert set(limited["allowed_processors"]) <= limited_mask
        assert not next(core for core in limited["cores"] if core["core_id"] == smt["core_id"])["complete_in_allowed_set"]
        query("--cpu-plan", write(config_test, {"cpu_affinity": {"cores": [smt["core_id"]]}}),
              error="CPU_AFFINITY_COMPLETE_CORE_UNAVAILABLE")
    finally:
        restrict(baseline)

    backend_port = bind_port()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(12)
        bind = f"127.0.0.1:{backend_port}"
        service_cfg = write(out/"service.json", {
            "mode": "PAPER", "bind": bind, "token": "cpu-fixture", "control_token": "cpu-fixture",
            "boot_file": str(out/"boot"), "logical_run": "cpu-fixture", "timeline": "cpu-fixture",
            "domain": {"venue":"binance", "account":"cpu-fixture", "instrument":"BTCUSDT",
                       "domain_id":"cpu-fixture","risk_domain":"cpu-fixture","product":"SPOT"},
            "base": "BTC", "quote": "USDT", "fee_bps": 10,
            "limits": {"max_order_notional":"1000","min_order_notional":"1","max_in_flight_notional":"2000",
                       "max_open_orders":4,"price_band_bps":500},
            "capital": {"policy":"FIXED_CAPITAL","cap":"1000"},
            "client_namespace":"cpu-fixture","order_deadline_ns":1_000_000_000,"risk_contract_version":"risk/1",
            "balances":{"USDT":"1000"}, "allocations":[],
            "venue":{"addr":"127.0.0.1:1","token":"cpu-fixture"},
            "journal":{"addr":f"127.0.0.1:{listener.getsockname()[1]}","token":"cpu-fixture"},
            "ready_file":str(out/"service-ready.json"), "status_file":str(out/"service-status.json"),
            "stop_file":str(out/"service-stop.json"),
        })
        sup_cfg = write(out/"supervisor.json", {
            "work_dir": str(out), "boot_file":str(out/"boot"), "report_path":str(out/"supervisor-report.json"),
            "components":{"service":{"program":str(service),"config":str(service_cfg),"log":str(out/"service.log")}},
            "scenario":[], "control_addr":bind, "token":"cpu-fixture","control_token":"cpu-fixture",
            "mode":"PAPER","scope":"binance-BTCUSDT","cpu_affinity":service_pick,
        })
        children = []
        try:
            with (out/"supervisor.log").open("wb") as logfile:
                backend = subprocess.Popen([supervisor,"--config",sup_cfg],stdout=logfile,stderr=logfile,env=env)
            children.append(backend)
            conn, _ = listener.accept()
            with conn:
                plan = until(lambda: read(sup_cfg.with_suffix(".cpu-affinity-plan.json")))
                back_receipt = until(lambda: read(service_cfg.with_suffix(".cpu-affinity.json")))
                argv = [supervisor, "--cpu-bridge", sup_cfg, args.python, args.bridge]
                with (out / "bridge.log").open("wb") as logfile:
                    ui = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                          stderr=logfile, env=env)
                children.append(ui)
                ui_pid = bridge_pid(ui)
                ui_receipt = until(lambda: read(out / "supervisor.ui.cpu-affinity.json"))
                assert ui_receipt["deployment_id"] == back_receipt["deployment_id"] == plan["deployment_id"]
                assert ui_receipt["role"] == "ui" and ui_receipt["status"] == "AFFINITY_VERIFIED"
                actual_ui = current(ui_pid)
                actual_service = current(back_receipt["pid"])
                assert actual_ui == set(plan["placements"]["ui"]["processors"]) == set(ui_receipt["effective_processors"])
                assert actual_service == set(plan["placements"]["backend"]["processors"]) == set(back_receipt["effective_processors"])
                assert actual_ui.isdisjoint(actual_service)
                assert current() == baseline
                ui.stdin.close()
                if ui.wait(timeout=10) != 0:
                    raise RuntimeError("desktop bridge failed on EOF")
                ui.stdout.close()
                children.remove(ui)
                assert current(back_receipt["pid"]) == actual_service
                result = {
                    "platform":topology["platform"], "locality":topology["locality"],
                    "visible_physical_cores":len(topology["cores"]), "initial_allowed_logical":len(baseline),
                    "ui_pid":ui_pid, "ui_launch_child_pid":ui_receipt["pid"], "service_pid":back_receipt["pid"],
                    "ui_processors":sorted(actual_ui), "service_processors":sorted(actual_service),
                    "desktop_bridge_stdio_ready_hello_ok":True, "actual_os_masks_disjoint":True,
                    "backend_mask_unchanged_after_ui_exit":True, "incomplete_smt_core_rejected":True,
                    "witness_parent_mask_restored":True,
                }
                write(out/"result.json",result)
                print(json.dumps(result))
        finally:
            for process in reversed(children):
                stop(process)


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bin", "output", "python"):
        parser.add_argument("--" + name, type=Path, required=True)
    paths = parser.add_mutually_exclusive_group()
    paths.add_argument("--bridge", type=Path, help="Path to desktop/bridge/workbench_bridge.py")
    paths.add_argument("--ui", type=Path, help="Legacy ui directory adjacent to desktop")
    args = parser.parse_args(argv)
    root = args.ui.resolve().parent if args.ui else Path(__file__).resolve().parents[1]
    args.bridge = (args.bridge or root / "desktop/bridge/workbench_bridge.py").resolve()
    args.bin, args.output = args.bin.resolve(), args.output.resolve()
    return args


if __name__ == "__main__":
    verify(parse_args())
