"""Verify disjoint masks on an actual Myrmeon Service and Streamlit UI."""
import argparse
import ctypes
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import time
from urllib.request import urlopen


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
        if os.name == "nt":
            subprocess.run(["taskkill", "/T", "/F", "/PID", str(process.pid)], capture_output=True, check=True)
        else:
            os.killpg(process.pid, signal.SIGTERM)
    process.wait(10)


def ui_owner(port, receipt):
    if os.name == "nt":
        command = f"(Get-NetTCPConnection -State Listen -LocalAddress 127.0.0.1 -LocalPort {port}).OwningProcess"
        output = subprocess.check_output(["powershell.exe", "-NoProfile", "-Command", command], timeout=12)
        return int(output.decode().strip())
    pid = receipt["pid"]
    socket_inodes = set()
    for path in Path(f"/proc/{pid}/fd").iterdir():
        try:
            socket_inodes.add(os.readlink(path))
        except FileNotFoundError:
            pass
    for row in Path("/proc/net/tcp").read_text().splitlines()[1:]:
        values = row.split()
        if values[1] == f"0100007F:{port:04X}" and values[3] == "0A" and f"socket:[{values[9]}]" in socket_inodes:
            return pid
    raise RuntimeError("UI PID receipt is not the loopback listener owner")


def bind_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def verify(args):
    out = args.output
    out.mkdir(parents=True)
    suffix = ".exe" if os.name == "nt" else ""
    supervisor = args.bin / ("myrmeon-supervisor" + suffix)
    service = args.bin / ("myrmeon-trading-service" + suffix)
    baseline = current()

    def query(*argv, error=None):
        result = subprocess.run([supervisor, *argv], capture_output=True, timeout=12)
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
    restrict(limited_mask)
    try:
        limited = query("--cpu-topology")
        assert set(limited["allowed_processors"]) <= limited_mask
        assert not next(core for core in limited["cores"] if core["core_id"] == smt["core_id"])["complete_in_allowed_set"]
        query("--cpu-plan", write(config_test, {"cpu_affinity": {"cores": [smt["core_id"]]}}),
              error="CPU_AFFINITY_COMPLETE_CORE_UNAVAILABLE")
    finally:
        restrict(baseline)

    port = bind_port()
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
        options = {"start_new_session": True} if os.name != "nt" else {}
        children = []
        try:
            with (out/"supervisor.log").open("wb") as logfile:
                backend = subprocess.Popen([supervisor,"--config",sup_cfg],stdout=logfile,stderr=logfile,**options)
            children.append(backend)
            conn, _ = listener.accept()
            with conn:
                plan = until(lambda: read(sup_cfg.with_suffix(".cpu-affinity-plan.json")))
                back_receipt = until(lambda: read(service_cfg.with_suffix(".cpu-affinity.json")))
                ui_env = {name: value for name, value in os.environ.items() if not name.startswith("MYRMEON_UI_")}
                ui_env.update(MYRMEON_UI_BIN_DIR=str(args.bin), MYRMEON_CPU_AFFINITY_CONFIG=str(sup_cfg),
                              STREAMLIT_BROWSER_GATHER_USAGE_STATS="false", STREAMLIT_SERVER_HEADLESS="true")
                argv = ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
                        args.ui/"Start-Myrmeon.ps1", "-Python", args.python, "-Port", str(port)] if os.name == "nt" else [
                            "bash",args.ui/"start-myrmeon.sh",args.python,str(port)]
                with (out/"ui.log").open("wb") as logfile:
                    ui = subprocess.Popen(argv,stdout=logfile,stderr=logfile,env=ui_env,**options)
                children.append(ui)

                def healthy():
                    with urlopen(f"http://127.0.0.1:{port}/_stcore/health", timeout=1) as response:
                        return response.status == 200 and response.read() == b"ok"

                until(healthy, seconds=20)
                ui_receipt = read(out/"supervisor.ui.cpu-affinity.json")
                assert ui_receipt["deployment_id"] == back_receipt["deployment_id"] == plan["deployment_id"]
                ui_pid = ui_owner(port, ui_receipt)
                actual_ui = current(ui_pid)
                actual_service = current(back_receipt["pid"])
                assert actual_ui == set(plan["placements"]["ui"]["processors"]) == set(ui_receipt["effective_processors"])
                assert actual_service == set(plan["placements"]["backend"]["processors"]) == set(back_receipt["effective_processors"])
                assert actual_ui.isdisjoint(actual_service)
                assert current() == baseline
                stop(ui)
                children.remove(ui)
                assert current(back_receipt["pid"]) == actual_service
                result = {
                    "platform":topology["platform"], "locality":topology["locality"],
                    "visible_physical_cores":len(topology["cores"]), "initial_allowed_logical":len(baseline),
                    "ui_pid":ui_pid, "ui_launch_child_pid":ui_receipt["pid"], "service_pid":back_receipt["pid"],
                    "ui_processors":sorted(actual_ui), "service_processors":sorted(actual_service),
                    "streamlit_loopback_health_ok":True, "actual_os_masks_disjoint":True,
                    "backend_mask_unchanged_after_ui_exit":True, "incomplete_smt_core_rejected":True,
                    "witness_parent_mask_restored":True,
                }
                write(out/"result.json",result)
                print(json.dumps(result))
        finally:
            for process in reversed(children):
                stop(process)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bin", "output", "python", "ui"):
        parser.add_argument("--"+name, type=Path, required=True)
    args = parser.parse_args()
    args.bin, args.output, args.ui = args.bin.resolve(), args.output.resolve(), args.ui.resolve()
    verify(args)
