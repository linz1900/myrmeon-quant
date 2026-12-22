"""Run the five PAPER processes and audit execution-cut ordering on their actual venue TCP stream."""
import argparse
import json
import os
import socket
import struct
import subprocess
import sys
import threading
import uuid
from contextlib import ExitStack
from decimal import Decimal
from pathlib import Path

FIXTURES = Path(__file__).resolve().parents[1] / "binance_fixture"
sys.path.insert(0,str(FIXTURES))
from verify import address, read, stop, until, write


def exact(stream, count):
    data = bytearray()
    while len(data) < count:
        part = stream.recv(count - len(data))
        if not part:
            raise EOFError
        data.extend(part)
    return data


class WireTape:
    def __init__(self, venue, path):
        self.listener = socket.create_server(("127.0.0.1",0))
        self.address = "127.0.0.1:" + str(self.listener.getsockname()[1])
        self.venue = venue
        self.path = path
        self.thread = threading.Thread(target=self.relay,daemon=True)
        self.thread.start()

    def relay(self):
        client,_ = self.listener.accept()
        with client, socket.create_connection(("127.0.0.1",int(self.venue.rsplit(":",1)[1]))) as upstream:
            def responses():
                try:
                    while data := upstream.recv(65536):
                        client.sendall(data)
                except OSError:
                    pass
            threading.Thread(target=responses,daemon=True).start()
            with self.path.open("w",encoding="utf-8") as tape:
                try:
                    while True:
                        header = exact(client,4)
                        size, = struct.unpack(">I",header)
                        assert 0 < size <= 16*1024*1024
                        body = exact(client,size)
                        frame = json.loads(body)
                        if frame["type"] in ("VENUE_MARKET","VENUE_ORDER"):
                            tape.write(body.decode()+"\n")
                            tape.flush()
                        upstream.sendall(header+body)
                except (EOFError,OSError):
                    pass
        self.listener.close()


def run(args):
    output = args.output.resolve()
    output.mkdir(parents=True,exist_ok=False)
    pg = read(args.pg_config)
    pg = pg.get("pg",pg)
    assert pg["host"] in ("127.0.0.1","::1")
    run_id = "sss-" + uuid.uuid4().hex[:12]
    shared = dict(boot_file=str(output/"boot"),logical_run=run_id,timeline="sss-clock")
    strategy = "publication-test"
    with ExitStack() as jobs:
        def start(executable,config,label=None):
            name = label or executable.removeprefix("myrmeon-")
            filename = write(output/(name+".json"),config)
            with (output/(name+".log")).open("wb") as out:
                proc = subprocess.Popen([str(args.bin.resolve()/(executable+(".exe" if os.name=="nt" else ""))),
                                         "--config",str(filename)],stdout=out,stderr=out)
            jobs.callback(stop,proc)
            until(lambda: read(Path(config["ready_file"])),name+" startup")
            return proc

        def ready(name):
            return str(output/(name+"-ready.json"))

        journal = dict(bind=address(),token="journal-fixture",boot_file=shared["boot_file"],pg=pg,
                       ready_file=ready("journal"),state_dir=str(output/"journal"))
        start("myrmeon-journal",journal)
        venue = dict(shared,bind=address(),token="venue-fixture",venue="sim",account="paper-sim",instrument="BTCUSDT",
                     product="SPOT",base="BTC",quote="USDT",base_liquidity="100000",quote_liquidity="100000",
                     fee_bps=10,tape_path=str(output/"venue-trades.jsonl"),ready_file=ready("venue"))
        start("myrmeon-sim-venue",venue)
        relay = WireTape(venue["bind"],output/"wire.jsonl")
        svc = dict(shared,mode="PAPER",bind=address(),token="ipc-fixture",control_token="control-fixture",
                   domain=dict(domain_id=run_id,risk_domain=run_id,account=venue["account"],venue="sim",instrument="BTCUSDT",product="SPOT"),
                   base="BTC",quote="USDT",fee_bps=10,limits=dict(max_order_notional="2000",min_order_notional="1",
                   max_in_flight_notional="6000",max_open_orders=16,price_band_bps=500),
                   capital=dict(policy="FIXED_CAPITAL",cap="5000"),
                   balances={"USDT":"10000"},allocations=[dict(strategy=strategy,asset="USDT",amount="5000")],
                   inventory=[],client_namespace=run_id,order_deadline_ns=5_000_000_000,risk_contract_version="risk/1",
                   venue=dict(addr=relay.address,token=venue["token"]),journal=dict(addr=journal["bind"],token=journal["token"]),
                   ready_file=ready("service"),status_file=str(output/"status.json"),stop_file=str(output/"stop.json"),
                   rate_capacity=100,rate_refill_per_second=100,market_sources=[dict(venue="sim",product="SPOT",
                   instrument="BTCUSDT",authorized_scope="data:controlled:read",channels=["BOOK_SNAPSHOT","OBSERVATION"])])
        start("myrmeon-trading-service",svc)
        worker = read(FIXTURES/"strategy.json")
        worker.update(shared,service_addr=svc["bind"],token=svc["token"],strategy_id=strategy,venue="sim",mode="PAPER",
                      instrument="BTCUSDT",product="SPOT",state_path=str(output/"worker.bin"),log_path=str(output/"worker.jsonl"),
                      ready_file=ready("worker"),report_path=str(output/"worker-report.json"))
        start("myrmeon-strategy-worker",worker)
        reader = dict(shared,service_addr=svc["bind"],token=svc["token"],venue="sim",instrument="BTCUSDT",product="SPOT",
                      dataset=str(FIXTURES.parents[3]/"datasets"/"synthetic-spot-600.jsonl"),raw_dir=str(output/"raw"),
                      ready_file=ready("reader"),interval_ms=70,loop=False,limit=11,feed_mode="legacy",publish_depth=5,
                      raw_queue=1024,authorized_scope="data:controlled:read")
        assert start("myrmeon-reader",reader).wait(15) == 0

        def settled(expected=7):
            s = read(output/"status.json")
            return s if s["gateway_sent"]==expected and s["open_orders"]==0 and s["fills"]>0 and s["seq"]==s["journal_durable"] else None

        status = until(settled,"PAPER gateway, fills and durable prefix")
        if args.generation_reset:
            second = []
            dataset = Path(reader["dataset"])
            for raw in dataset.read_text("utf-8").splitlines()[11:22]:
                row=json.loads(raw)
                for level in row["bids"]+row["asks"]:
                    level["price"]=str(Decimal(level["price"])+1)
                row["last_price"]=str(Decimal(row["last_price"])+1)
                second.append(row)
            new_dataset=output/"generation-two.jsonl"
            new_dataset.write_text("".join(json.dumps(row)+"\n" for row in second),encoding="utf-8")
            second_reader=dict(reader,dataset=str(new_dataset),source_generation=2,
                               ready_file=ready("second-reader"),raw_dir=str(output/"raw-two"))
            assert start("myrmeon-reader",second_reader,"second-reader").wait(15)==0
            status=until(lambda:settled(18),"new-generation PAPER orders and fills")
        wire = [json.loads(line) for line in (output/"wire.jsonl").read_text("utf-8").splitlines()]
        markets,orders = {},[]
        for ordinal,frame in enumerate(wire,1):
            ref = frame["execution_market_ref"]
            if frame["type"]=="VENUE_MARKET":
                markets[ref] = (ordinal,frame)
            else:
                market_ordinal,market = markets[ref]
                assert market_ordinal < ordinal and market["instrument"] == frame["instrument"]
                orders.append(dict(client=frame["client_order_id"],market_frame=market_ordinal,order_frame=ordinal,
                                   market_ref=ref,source_generation=market["source_generation"],apply_sequence=market["seq"]))
        events = [json.loads(line)["payload"] for line in next((output/"journal").glob("journal-domain_*.jsonl")).read_text("utf-8").splitlines()]
        tape = [json.loads(line)["payload"] for line in (output/"venue-trades.jsonl").read_text("utf-8").splitlines()]
        actual = [e["payload"]["report"] for e in events if e["type"]=="FILL_APPLIED"]
        fields = lambda r,ns:(r["client_order_id"],r["venue_order_id"],r["native_trade_id"],Decimal(r["qty"]),
                              Decimal(r["price"]),r["fee_asset"],Decimal(r["fee"]),ns)
        assert {fields(r,r["at_ns"]) for r in tape} == {fields(r,r["time"]["ticks_ns"]) for r in actual}
        assert len(tape)==len(actual)==status["fills"] and len(orders)==status["gateway_sent"]
        assert len(markets)==(22 if args.generation_reset else 11) and len({r["client"] for r in orders})==len(orders)
        if args.generation_reset:
            newest={r["client"] for r in orders if r["source_generation"]==2}
            changed=[r for r in tape if r["client_order_id"] in newest]
            assert len(newest)==11 and newest=={r["client_order_id"] for r in changed}
            assert all(Decimal(r["price"])>Decimal("1.5") for r in changed)
            assert all(1<=r["apply_sequence"]<=11 for r in orders)
        result=dict(mode=status["mode"],markets=len(markets),orders=len(orders),matched_native_fills=len(tape),
                    journal_durable=status["journal_durable"],source_generation_reset=args.generation_reset,orders_in_wire_order=orders)
        write(output/"result.json",result)
        print(json.dumps(result,indent=2))


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin",type=Path,required=True)
    parser.add_argument("--pg-config",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True)
    parser.add_argument("--generation-reset",action="store_true",help="restart only the Reader with source generation 2, sequence 1 and a distinct book")
    run(parser.parse_args())
