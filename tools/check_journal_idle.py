import argparse
import subprocess
import tempfile
import time
import uuid
from pathlib import Path
from check_supervised_execution import EXE, database, read, supervised
from check_supervised_retirement import Retirement, wait_for
from check_owner_reuse import Peer

def run(args,root):
    case = Retirement("flat")
    case.peer = Peer
    with database(root, args.pg_bin):
        with supervised(args,root,"SPOT","graph",retirement=case) as (out,peer,proc,_,_,control,env):
            service=read(out/"service.json")
            assert service["mode"]=="LIVE_CONTROLLED" and service["venue"]["addr"].startswith("127.0.0.1:")
            wait_for(lambda: read(out/"supervisor-report.json"),lambda r:r["state"]=="READY")
            def status():
                return control("--config",str(out/"control.json"),"--action","status")
            writer=status()["writer_instance_id"]
            log=Path(read(out/"journal.json")["state_dir"])/"connections.jsonl"
            initial=log.read_bytes()
            time.sleep(66)
            assert initial==log.read_bytes() and not status()["journal_backpressure"]
            print("PASS same idle session beyond 60 seconds",flush=True)
            cluster=root/"cluster"
            assert cluster.resolve().parent==root.resolve() and (cluster/"PG_VERSION").exists()
            def pg(*cmd):
                with (root/"pg.log").open("ab") as f:
                    subprocess.run([args.pg_bin/("pg_ctl"+EXE),"-D",cluster,"-w",*cmd],check=True,
                                   stdout=f,stderr=subprocess.STDOUT,timeout=45)
            def until(block):
                deadline=time.monotonic()+38
                while time.monotonic()<deadline:
                    current=status()
                    assert current["writer_instance_id"]==writer and proc.poll() is None
                    if current["journal_backpressure"] is block:return
                    time.sleep(.35)
                raise AssertionError("missing journal state transition")
            port=read(root/"test.json")["pg"]["port"]
            pg("stop","-m","fast")
            try:
                until(True)
                print("PASS lost idle database detected, same service",flush=True)
                prior=status()["journal_durable"]
                ack=control("--config",str(out/"control.json"),"--action","stop","--command-id",uuid.uuid4().hex,"--reason","maintenance-upgrade-reader")
                assert ack["durable_ack"] and ack["memory_gate_closed"] and ack["gateway_stopped"]
                assert status()["journal_durable"]==prior and not peer.submitted
                print("PASS STOP with PostgreSQL offline, gate closed in ns",ack["memory_effective_ns"],flush=True)
            finally:
                pg("start","-o",f"-h 127.0.0.1 -p {port}")
            until(False)
            wait_for(status,lambda row:row["journal_durable"]>prior)
            current=status()
            assert current["writer_instance_id"]==writer and current["stopped"] and not peer.submitted
            print("PASS automatic reconnection, STOP persisted, same writer, zero order posts",flush=True)

if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("bin_dir",type=Path)
    parser.add_argument("pg_bin",type=Path)
    parser.set_defaults(personal=True,pool_fixture=True,second_spot=False,supervised_reader=True)
    with tempfile.TemporaryDirectory() as folder:
        run(parser.parse_args(),Path(folder).resolve())
