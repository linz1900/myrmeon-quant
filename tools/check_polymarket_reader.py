"""Exercise a built Reader with both real captured versions and an independent IPC consumer."""
import argparse
import hashlib
import json
import socket
import struct
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def frame(conn):
    def take(n):
        chunks = bytearray()
        while len(chunks) < n:
            piece = conn.recv(n-len(chunks))
            if not piece:
                raise EOFError
            chunks.extend(piece)
        return bytes(chunks)
    return json.loads(take(struct.unpack(">I",take(4))[0]))


def run_version(reader, raw, dest, v, public, temp):
    started=time.time_ns()
    meta = json.loads((raw/"scope-and-public-reads.json").read_bytes())
    info = meta["markets"][v]
    row = next(r for r in json.loads((raw/info["source"]).read_bytes())["markets"] if r["id"] == info["id"])
    market = {k:row[k] for k in ("id","version","conditionId","outcomes","positionIds","clobTokenIds") if k in row}
    claims = json.loads(subprocess.check_output([reader,"--polymarket-claims"],input=json.dumps([market]).encode()))[0]["outcomes"]
    assert claims[0]["asset_id"] == info["selected"]
    doc = json.loads((raw/("book-"+v+".json")).read_bytes())
    assert doc["asset_id"] == claims[0]["asset_id"] and doc["market"]==info["condition"]
    work = Path(tempfile.mkdtemp(prefix="pm-reader-",dir=temp))
    (work/"boot.txt").write_text("isolated-reader-witness")
    tape = work/"wire.jsonl"
    snapshot = (raw/("book-"+v+".json")).read_text().strip()
    received = next(r["body_received_wall_ns"] for r in meta["reads"] if r["file"]=="book-"+v+".json")
    # The delta is explicitly a controlled packet, separate from the genuine snapshot.
    t=max(int(doc["timestamp"])+1,received//1_000_000)
    # Change an existing valid level of this particular book, including one-sided markets.
    side, key = ("SELL","asks") if doc["asks"] else ("BUY","bids")
    at_price = doc[key][-1]["price"]
    change={"event_type":"price_change","market":info["condition"],"timestamp":str(t),"price_changes":[
        {"asset_id":claims[0]["asset_id"],"side":side,"price":at_price,"size":"13"},
        {"asset_id":claims[1]["asset_id"],"side":"BUY","price":"0.99","size":"9000"}]}
    tape.write_text("\n".join(json.dumps(r) for r in [
        {"text":snapshot,"received_at_ns":received,"available_at_ns":received},
        {"text":json.dumps(change),"received_at_ns":t*1_000_000+1,"available_at_ns":t*1_000_000+2}])+"\n")
    output=dest/(v+("-public" if public else "-recorded"))
    output.mkdir(parents=True,exist_ok=False)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1",0));listener.listen();listener.settimeout(12)
        config={"service_addr":f"127.0.0.1:{listener.getsockname()[1]}","token":"synthetic-loopback","boot_file":str(work/"boot.txt"),
                "dataset":str(tape),"raw_dir":str(output/"raw"),"ready_file":str(work/"ready.json"),"feed_mode":"wire","wire_protocol":"polymarket",
                "interval_ms":0,"publish_depth":4,"source_generation":1,"limit":1 if public else 0,"venue":"polymarket",
                "polymarket_market":market,"instrument":claims[0]["instrument"],"timeline":"pm-audit","authorized_scope":"data:public:polymarket"}
        if public:config.update(wire_public_ws="OFFICIAL",max_reconnects=1)
        (work/"config.json").write_text(json.dumps(config))
        with (output/"reader.log").open("wb") as log:
            child=subprocess.Popen([reader,"--config",str(work/"config.json")],stdout=log,stderr=subprocess.STDOUT)
            try:
                conn,_=listener.accept()
                with conn:
                    conn.settimeout(35 if public else 5);assert frame(conn)["type"]=="HELLO"
                    welcome=b'{"type":"WELCOME"}';conn.sendall(struct.pack(">I",len(welcome))+welcome)
                    frames=[]
                    while True:
                        try: frames.append(frame(conn))
                        except EOFError: break
                assert child.wait(timeout=30)==0, (output/"reader.log").read_text()
            finally:
                if child.poll() is None:child.kill();child.wait()
    (output/"ipc.jsonl").write_text("".join(json.dumps(f)+"\n" for f in frames))
    events=[e for f in frames for e in f.get("events",[])]
    assert events and all(e["binding"]["instrument"]==claims[0]["instrument"] and e["binding"]["product"]=="PREDICTION_CLAIM" for e in events)
    if not public:
        assert [e["channel"] for e in events]==["BOOK_SNAPSHOT","BOOK_DELTA"]
        changes=events[-1]["payload"];assert len(changes[key])==1 and changes[key][0]["qty"]=="13"
    report=json.loads((output/"raw/reader-report.json").read_bytes())
    assert report["raw_archive"]["readback"]["records"] > 0
    return {"started_at_ns":started,"completed_at_ns":time.time_ns(),"market_id":info["id"],"asset_id":info["selected"],"instrument":claims[0]["instrument"],"events":len(events),
            "channels":[e["channel"] for e in events],"exit":child.returncode,
            "wire_source":"public websocket" if public else "captured public REST book then locally constructed mixed-outcome delta"}


if __name__=="__main__":
    p=argparse.ArgumentParser()
    for name in ("reader","raw","out","temp"):p.add_argument("--"+name,type=Path,required=True)
    p.add_argument("--public",action="store_true");a=p.parse_args()
    a.out.mkdir(parents=True,exist_ok=True)
    with ThreadPoolExecutor(max_workers=2) as pool:
        jobs={v:pool.submit(run_version,a.reader,a.raw,a.out,v,a.public,a.temp) for v in ("v1","v2")}
        results={v:job.result() for v,job in jobs.items()}
    assert max(row["started_at_ns"] for row in results.values()) < min(row["completed_at_ns"] for row in results.values())
    results["reader_sha256"]=hashlib.sha256(a.reader.read_bytes()).hexdigest()
    (a.out/("public.json" if a.public else "recorded.json")).write_text(json.dumps(results,indent=2)+"\n")
    print(json.dumps(results))
