"""Independent, numeric-loopback CLOB and Polygon witnesses for the controlled Service test."""
import argparse
import base64
import hashlib
import hmac
import json
import socket
import ssl
import struct
import sys
import threading
import time
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit, parse_qs

from eth_abi import encode
from eth_account import Account
from eth_account.messages import encode_typed_data
from eth_utils import keccak

from check_polymarket_signatures import DOMAIN, FIELDS, OWNER, ROUTES, entries
from polymarket_permission_peer import MAXIMUM, permission_reply

ROOT = Path(__file__).resolve().parents[1]
TLS = ROOT / "native/myrmeon-runtime/tests/binance_fixture"
MAKER = Account.from_key(hashlib.sha256(b"Myrmeon public Polymarket EOA vector 2026").digest()).address
OTHER = "0x" + "75" * 20
BLOCK = "0x" + "ac" * 32
PREVIOUS = "0x" + "bb" * 32
FILL = "OrderFilled(bytes32,address,address,uint8,uint256,uint256,uint256,uint256,bytes32,bytes32)"
P1_WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def hx(value):
    return "0x" + value.hex()


def save(path, data):
    temp = path.with_suffix(".tmp")
    temp.write_text(json.dumps(data, indent=2), encoding="utf-8")
    temp.replace(path)


def reference_wallet(signer, wallet_type):
    from polymarket._internal.wallet import (derive_beacon_deposit_wallet_address,
        derive_proxy_wallet_address, derive_safe_wallet_address, derive_uups_deposit_wallet_address)
    from polymarket.environments import PRODUCTION
    configs = {
        "POLY_PROXY": (derive_proxy_wallet_address, 1),
        "GNOSIS_SAFE": (derive_safe_wallet_address, 2),
        "UUPS_DEPOSIT": (derive_uups_deposit_wallet_address, 3),
        "BEACON_DEPOSIT": (derive_beacon_deposit_wallet_address, 3),
    }
    derive, signature_type = configs[wallet_type]
    return derive(signer, PRODUCTION._config.wallet_derivation), signature_type


def reference_order(wire, funder, signer, signature_type, key, domain_version, exchange, owner, tif="FAK"):
    from py_clob_client_v2.signer import Signer
    from py_clob_client_v2.order_utils.exchange_order_builder_v2 import ExchangeOrderBuilderV2
    from py_clob_client_v2.order_utils.model.order_data_v2 import OrderDataV2, order_to_json_v2
    from py_clob_client_v2.order_utils.model.signature_type_v2 import SignatureTypeV2
    from py_clob_client_v2.order_utils.model.side import Side
    builder = ExchangeOrderBuilderV2(exchange, 137, Signer(hx(key), 137),
                                     generate_salt=lambda: wire["salt"], domain_version=domain_version)
    order = OrderDataV2(maker=funder, signer=funder if signature_type == 3 else signer,
        tokenId=wire["tokenId"], makerAmount=wire["makerAmount"], takerAmount=wire["takerAmount"],
        side=Side.BUY if wire["side"] == "BUY" else Side.SELL, signatureType=SignatureTypeV2(signature_type),
        timestamp=wire["timestamp"], metadata=wire["metadata"], builder=wire["builder"], expiration="0")
    signed = builder.build_signed_order(order)
    return order_to_json_v2(signed, owner, tif), builder.build_order_hash(builder.build_order_typed_data(signed))


class Witness:
    def __init__(self, directory):
        self.dir = directory
        self.cfg = json.loads((directory / "peer.json").read_text(encoding="utf-8"))
        self.signer = MAKER
        self.key = None
        self.api_key = OWNER
        self.hmac_secret = b"public-fixture-only"
        self.passphrase = "local-verification"
        if self.cfg.get("managed_credentials"):
            fixture = json.load(sys.stdin)
            self.key = hashlib.sha256(fixture["wallet_seed"].encode()).digest()
            self.signer = Account.from_key(self.key).address
            self.api_key = fixture["api_key"]
            self.hmac_secret = fixture["api_secret"].encode()
            self.passphrase = fixture["passphrase"]
        self.wallet_type = self.cfg.get("wallet_type", "EOA")
        self.funder = self.signer
        self.signature_type = 0
        if self.wallet_type != "EOA":
            self.funder, self.signature_type = reference_wallet(self.signer, self.wallet_type)
            assert self.funder.lower() == self.cfg["funder"].lower()
            assert self.funder != self.signer
        self.lock = threading.Lock()
        self.orders = {}
        # C1 holds the acknowledgement for the first accepted order only; later
        # distinct requests (C2) need their normal controlled ACK.
        self.ack_blocked_once = False
        self.block_time = hex(int(time.time()))
        # P1 M3 additions (all opt-in through peer.json "p1"): a controllable
        # raw user-channel WSS feed and independently gated REST / receipt /
        # balance visibility.  Legacy fixtures keep the old synchronous values.
        self.p1cfg = self.cfg.get("p1") or {}
        self.p1_started_perf_ns = time.perf_counter_ns()
        self.wss_clients = []
        self.wss_lock = threading.Lock()
        self.p1_chain = P1FinalizedChain() if self.p1cfg else None
        self.p1_applied = set()
        self.p1_scheduled = []
        self.p1_control_started = False

    def log(self, row):
        now_wall, now_perf = time.time_ns(), time.perf_counter_ns()
        with self.lock:
            with (self.dir / "peer.jsonl").open("a", encoding="utf-8") as out:
                out.write(json.dumps({"received_wall_ns": now_wall,
                                      "received_perf_ns": now_perf, **row}) + "\n")

    def starting_units(self):
        """Controlled initial pUSD balance; the default preserves every legacy fixture."""
        return int(self.cfg.get("collateral_units", 20_000_000))

    def deposit_units(self):
        """A simulated external deposit, never a strategy PnL or a journal opening value."""
        path = self.dir / "external-deposit.json"
        if not path.exists():
            return 0
        return int(json.loads(path.read_text(encoding="utf-8"))["deposit_units"])

    @staticmethod
    def fills(o):
        return o.setdefault("fills", [])

    @staticmethod
    def fill_tx(o, ordinal):
        if ordinal == 0 and o.get("tx"):
            return o["tx"]
        return hx(keccak(bytes.fromhex(o["id"][2:]) + ("controlled fill %d" % ordinal).encode()))

    def append_fill(self, o, shares, principal, fee, *, ordinal=None, at_ns=None,
                    tx=None, log_index=None):
        """Append one independently finalized fill and keep order totals as its sum.

        Distinct ordinals get distinct transaction hashes and therefore distinct
        native trade ids (137:<tx>:<logIndex>). ``tx``/``log_index`` let two own
        orders share one transaction with different receipt log positions (E05).
        Never rewrite an earlier fill.
        """
        if int(shares) <= 0 or ("full_shares" in o and
                sum(f["shares"] for f in o.get("fills", ())) + int(shares) > o["full_shares"]):
            raise ValueError("invalid or excessive fixture fill")
        fills = self.fills(o)
        ordinal = len(fills) if ordinal is None else ordinal
        at_ns = o.get("at_ns") if at_ns is None else at_ns
        fill = dict(tx=self.fill_tx(o, ordinal) if tx is None else tx, shares=int(shares),
                    principal=int(principal), fee=int(fee), at_ns=at_ns)
        if log_index is not None:
            fill["log_index"] = int(log_index)
        fills.append(fill)
        o["shares"] = sum(f["shares"] for f in fills)
        o["principal"] = sum(f["principal"] for f in fills)
        o["fee"] = sum(f["fee"] for f in fills)
        return fills[-1]

    # ------------------------------------------------------------------ P1 visibility
    def trade_id(self, tx):
        """Stable synthetic trade id shared by /data/trades and raw WSS trade frames."""
        return "trade-" + hashlib.sha256(tx.encode("ascii")).hexdigest()[:24]

    def fill_visibility(self, fill, source):
        """Independent visibility gate for one fill and one read source.

        Sources are "rest" (order/trades/open-order reads), "receipt" (RPC
        receipt) and "balance" (CLOB and chain balance reads).  Legacy fills or
        fixtures without p1 have no signal and are always visible.
        """
        if not self.p1cfg:
            return True
        at = (fill.get("_visibility") or {}).get(source)
        return at is None or time.perf_counter_ns() >= int(at)

    def visible_fills(self, o, source):
        return [f for f in o.get("fills", []) if self.fill_visibility(f, source)]

    def visible_matched(self, o, source="rest"):
        return sum(int(f.get("shares", 0)) for f in self.visible_fills(o, source))

    def trade_row(self, o, fill):
        """Trade-list row carrying the hint-visible id and maker leg (backward compatible).

        E05 own-role separation:
        * default: own order is the maker leg and the taker id is synthetic;
        * p1.taker_is_own: own order is the top-level taker and the maker leg is
          synthetic (the opposite of the default);
        * fill["p1_link"]: two own orders share one transaction with different
          receipt log positions.  Each own order gets a row where its own role is
          explicit (maker_orders[].order_id for maker, taker_order_id for taker)
          and the counterparty is the other own order, not a synthetic id.
        """
        shares = int(fill.get("shares", 0))
        price = o.get("original_price")
        if not price:
            price = format((Decimal(fill["principal"]) / Decimal(shares * 1_000_000)).normalize(), "f")
        side = "SELL" if o.get("sale") else "BUY"
        asset = o.get("asset", self.cfg["asset_id"])
        condition = o.get("condition", self.cfg["condition"])
        link = fill.get("p1_link") or {}
        own_taker = link.get("taker_order_id") == o["id"]
        own_maker = link.get("maker_order_id") == o["id"]
        if own_taker:
            maker = {"order_id": link.get("maker_order_id"), "matched_amount": str(shares),
                     "price": price, "asset_id": asset,
                     "side": "SELL" if side == "BUY" else "BUY",
                     "maker_address": self.funder}
            taker, taker_side = o["id"], side
        elif own_maker:
            maker = {"order_id": o["id"], "matched_amount": str(shares), "price": price,
                     "asset_id": asset, "side": side, "maker_address": self.funder}
            taker, taker_side = link.get("taker_order_id"), "SELL" if side == "BUY" else "BUY"
        else:
            maker = {"order_id": o["id"], "matched_amount": str(shares), "price": price,
                     "asset_id": asset, "side": side, "maker_address": self.funder}
            taker = o["id"]
            taker_side = "SELL" if side == "BUY" else "BUY"
            if self.p1cfg:
                if self.p1cfg.get("taker_is_own"):
                    taker_side = side
                    maker.update(order_id="0x" + hashlib.sha256(("maker:" + fill["tx"]).encode()).hexdigest(),
                                 side="SELL" if side == "BUY" else "BUY", maker_address="0x" + "44" * 20)
                else:
                    taker = "0x" + hashlib.sha256(("taker:" + fill["tx"]).encode()).hexdigest()
        row = {"id": self.trade_id(fill["tx"]), "taker_order_id": taker,
               "transaction_hash": fill["tx"], "market": condition, "asset_id": asset,
               "side": taker_side, "size": str(shares),
               "price": price, "status": "MATCHED", "maker_orders": [maker]}
        if link:
            row["trader_side"] = "TAKER" if own_taker else "MAKER"
        return row

    def _local_open_rows(self):
        rows = []
        with self.lock:
            for o in self.orders.values():
                full = o.get("full_shares")
                matched = self.visible_matched(o, "rest")
                if not o.get("resting") or o.get("canceled") or (full is not None and matched >= full):
                    continue
                row = {"id": o["id"], "asset_id": o.get("asset", self.cfg["asset_id"]),
                       "market": o.get("condition", self.cfg["condition"]),
                       "side": "SELL" if o.get("sale") else "BUY", "order_type": self.cfg.get("tif", "GTC"),
                       "status": "LIVE", "size_matched": str(matched)}
                if full is not None:
                    row["original_size"] = str(full)
                if "original_price" in o:
                    row["price"] = o["original_price"]
                rows.append(row)
        hidden = self.dir / "unobservable-order"
        if self.cfg.get("isolation_probe") and hidden.exists():
            rows = [r for r in rows if r["id"] != hidden.read_text(encoding="ascii")]
        return rows

    def _external_open_pages(self):
        """Fixture pages for the wallet open-order endpoint.

        Backward compatible single page: {"data": [...], "next_cursor": "LTE="}.
        Multi-page: {"pages": [{"data": [...], "next_cursor": "c1"}, ...]}; page 0
        is served without a cursor and page i is served for the cursor equal to
        page i-1's next_cursor (an explicit "cursor" field overrides that key).
        Rows for unregistered asset ids pass through unchanged so unknown-market
        BUY/SELL orders can be exercised; they are never filtered by claims.
        """
        if not self.cfg.get("external_order_fixture"):
            return [{"data": [], "next_cursor": "LTE="}]
        path = self.dir / "external-orders.json"
        if not path.exists():
            return [{"data": [], "next_cursor": "LTE="}]
        page = json.loads(path.read_text(encoding="utf-8"))
        if "pages" in page:
            pages = page["pages"]
            if not isinstance(pages, list) or not pages:
                raise ValueError("external-orders pages must be a non-empty list")
            return pages
        return [page]

    def wallet_open_order_page(self, cursor=None):
        """One GET /data/wallet-open-orders page.

        The first page (no cursor) carries LIVE local orders plus the first
        fixture page; later cursor pages carry only their configured fixture
        page. Terminal next_cursor is "LTE=" (or ""); the native client checks
        repeated/oversized cursors and the 8-page limit itself.
        """
        pages = self._external_open_pages()
        page_for = {None: pages[0]}
        previous = pages[0].get("next_cursor")
        for page in pages[1:]:
            key = page.get("cursor", previous)
            if isinstance(key, str) and key not in page_for:
                page_for[key] = page
            previous = page.get("next_cursor")
        page = page_for.get(cursor)
        if page is None:
            raise ValueError("unknown wallet-open-orders cursor")
        rows = page.get("data", [])
        if not isinstance(rows, list):
            raise ValueError("wallet-open-orders fixture data must be a list")
        rows = list(rows)
        if cursor is None:
            local = self._local_open_rows()
            # Test-only gap in the list. Direct lookup, funds, fills and cancel
            # still see the original order. Never edit the peer's order book.
            if self.cfg.get("fixture_wallet_gap") and "omit_local_id" in page:
                omit = page["omit_local_id"]
                if not isinstance(omit, str) or not omit:
                    raise ValueError("invalid wallet gap id")
                local = [r for r in local if r["id"] != omit]
            rows = local + rows
        result = {"data": rows}
        if "next_cursor" in page:
            result["next_cursor"] = page["next_cursor"]
        return result

    def open_order_page(self):
        """Legacy /data/orders: same LIVE local + fixture rows, flattened terminal page."""
        rows = self._local_open_rows()
        for page in self._external_open_pages():
            data = page.get("data", [])
            if not isinstance(data, list):
                raise ValueError("external-orders fixture data must be a list")
            rows.extend(data)
        return {"data": rows, "next_cursor": "LTE="}

    def apply_staged_evidence(self):
        """Apply a driver-written peer-evidence.json once (C2's late reconciliation facts)."""
        path = self.dir / "peer-evidence.json"
        if not path.exists():
            return
        data = json.loads(path.read_text(encoding="utf-8"))
        target = data.get("venue_order_id")
        with self.lock:
            if not target or target not in self.orders:
                raise ValueError("staged evidence requires an existing venue_order_id")
            o = self.orders[target]
            if o.get("evidence_applied"):
                return
            if o["id"] != target or not o.get("resting") or o.get("canceled"):
                raise ValueError("staged order is not active")
            # Build on a copy. An invalid later row must leave no partial evidence.
            staged = dict(o, fills=list(o.get("fills", [])))
            for fill in data.get("fills", []):
                self.append_fill(staged, int(fill["shares"]), int(fill["principal"]), int(fill["fee"]))
            if data.get("canceled"):
                staged["canceled"] = True
            o.update(staged, evidence_applied=True)
        self.log({"applied_peer_evidence": data, "order": target})

    # ------------------------------------------------------------------ P1 control
    def start_p1_control(self):
        """Watch p1-control.json for driver-triggered fills/hints/disconnects."""
        if not self.p1cfg or self.p1_control_started:
            return
        self.p1_control_started = True
        threading.Thread(target=self._p1_control_loop, name="p1-control", daemon=True).start()

    def _p1_control_loop(self):
        path = self.dir / "p1-control.json"
        while True:
            try:
                if path.exists():
                    try:
                        data = json.loads(path.read_text(encoding="utf-8-sig"))
                    except (OSError, ValueError):
                        data = None
                    if isinstance(data, dict):
                        ident = data.get("id")
                        if ident and ident not in self.p1_applied:
                            self.p1_applied.add(ident)
                            actions = data.get("actions") or [data]
                            for action in actions:
                                self.p1_apply_action(action)
                now = time.perf_counter_ns()
                due = [item for item in self.p1_scheduled if int(item["due_perf_ns"]) <= now]
                if due:
                    self.p1_scheduled = [item for item in self.p1_scheduled
                                         if int(item["due_perf_ns"]) > now]
                    for item in sorted(due, key=lambda x: x["due_perf_ns"]):
                        self.p1_dispatch(item)
            except Exception as error:
                try:
                    self.log({"p1_control_error": repr(error)})
                except Exception:
                    pass
            time.sleep(0.004)

    def p1_apply_action(self, action):
        op = action.get("action")
        if op == "fill":
            oid = action["venue_order_id"]
            now = time.perf_counter_ns()
            rest_ms = int(action.get("rest_visible_after_ms", 0))
            receipt_ms = int(action.get("receipt_visible_after_ms", 0))
            balance_ms = int(action.get("balance_visible_after_ms", 0))
            with self.lock:
                o = self.orders[oid]
                if not o.get("resting") or o.get("canceled"):
                    raise ValueError("p1 fill requires a live resting order")
                items = action.get("fills")
                if not items:
                    items = [{k: action[k] for k in ("shares", "principal", "fee") if k in action}]
                created = []
                full = int(o.get("full_shares") or o.get("shares") or 0)
                for entry in items:
                    remaining = full - sum(int(f.get("shares", 0)) for f in o.get("fills", []))
                    shares = int(entry.get("shares", remaining))
                    if shares <= 0 or shares > remaining:
                        raise ValueError("invalid p1 fill quantity")
                    principal = int(entry.get("principal",
                                    int(o.get("full_principal", 0)) * shares // full if full else 0))
                    fee = int(entry.get("fee", principal * 4 // 100))
                    fill = self.append_fill(o, shares, principal, fee)
                    fill["_visibility"] = {
                        "rest": now + rest_ms * 1_000_000,
                        "receipt": now + receipt_ms * 1_000_000,
                        "balance": now + balance_ms * 1_000_000,
                        "chain": now + int(action.get("chain_visible_after_ms", 0)) * 1_000_000,
                    }
                    created.append(fill)
                matched = int(o.get("shares", 0))
            self.log({"p1_fill_generated": {
                "venue_order_id": oid, "count": len(created), "size_matched": matched,
                "fills": [{"tx": f["tx"], "trade_id": self.trade_id(f["tx"]),
                           "shares": f["shares"], "principal": f["principal"], "fee": f["fee"],
                           "at_ns": f.get("at_ns")} for f in created],
                "perf_ns": now, "wall_ns": time.time_ns(),
                "rest_visible_after_ms": rest_ms, "receipt_visible_after_ms": receipt_ms,
                "balance_visible_after_ms": balance_ms}})
            hint = action.get("hint", self.p1cfg.get("hint_on_fill", True))
            if hint:
                self.p1_schedule_hint(
                    oid, [f["tx"] for f in created],
                    delay_ms=int(action.get("hint_delay_ms", self.p1cfg.get("hint_delay_ms", 0))),
                    events=action.get("hint_events"),
                    status=action.get("hint_status"),
                    burst=int(action.get("hint_burst", 1)),
                    interval_ms=int(action.get("hint_interval_ms", 0)))
        elif op == "both_own_fill":
            maker_id, taker_id = action["maker_order_id"], action["taker_order_id"]
            now = time.perf_counter_ns()
            rest_ms = int(action.get("rest_visible_after_ms", 0))
            receipt_ms = int(action.get("receipt_visible_after_ms", 0))
            balance_ms = int(action.get("balance_visible_after_ms", 0))
            chain_ms = int(action.get("chain_visible_after_ms", 0))
            if maker_id == taker_id:
                raise ValueError("both_own_fill needs two distinct own orders")
            with self.lock:
                maker, taker = self.orders[maker_id], self.orders[taker_id]
                if not maker.get("resting") or maker.get("canceled") or taker.get("canceled"):
                    raise ValueError("both_own_fill requires live resting orders")
                if bool(maker.get("sale")) == bool(taker.get("sale")):
                    raise ValueError("both_own_fill sides must be opposite")
                if str(maker.get("asset", self.cfg["asset_id"])) != str(taker.get("asset", self.cfg["asset_id"])):
                    raise ValueError("both_own_fill assets must match")
                full = int(maker.get("full_shares") or 0)
                remaining = full - sum(int(f.get("shares", 0)) for f in maker.get("fills", []))
                shares = int(action.get("shares", remaining))
                if shares <= 0 or shares > remaining:
                    raise ValueError("invalid both_own_fill quantity")
                principal = int(action.get(
                    "principal",
                    int(maker.get("full_principal", 0)) * shares // full if full else 0))
                maker_fee = int(action.get("maker_fee", principal * 4 // 100))
                taker_fee = int(action.get("taker_fee", maker_fee))
                tx = action.get("tx") or hx(keccak(
                    ("both-own:%s:%s:%d" % (maker_id, taker_id, shares)).encode()))
                maker_fill = self.append_fill(
                    maker, shares, principal, maker_fee, tx=tx,
                    log_index=int(action.get("maker_log_index", 5)))
                taker_fill = self.append_fill(
                    taker, shares, principal, taker_fee, tx=tx,
                    log_index=int(action.get("taker_log_index", 6)))
                link = {"maker_order_id": maker_id, "taker_order_id": taker_id, "tx": tx}
                for fill in (maker_fill, taker_fill):
                    fill["p1_link"] = dict(link)
                    fill["_visibility"] = {
                        "rest": now + rest_ms * 1_000_000,
                        "receipt": now + receipt_ms * 1_000_000,
                        "balance": now + balance_ms * 1_000_000,
                        "chain": now + chain_ms * 1_000_000,
                    }
            self.log({"p1_both_own_fill_generated": {
                "maker_order_id": maker_id, "taker_order_id": taker_id, "tx": tx,
                "shares": shares, "principal": principal,
                "fills": [
                    {"order_id": maker_id, "role": "maker",
                     "log_index": int(maker_fill.get("log_index", 5)), "fee": maker_fee,
                     "trade_id": self.trade_id(tx),
                     "native_trade_id": "137:%s:%d" % (tx, int(maker_fill.get("log_index", 5)))},
                    {"order_id": taker_id, "role": "taker",
                     "log_index": int(taker_fill.get("log_index", 6)), "fee": taker_fee,
                     "trade_id": self.trade_id(tx),
                     "native_trade_id": "137:%s:%d" % (tx, int(taker_fill.get("log_index", 6)))},
                ],
                "perf_ns": now, "wall_ns": time.time_ns(),
                "rest_visible_after_ms": rest_ms, "receipt_visible_after_ms": receipt_ms,
                "balance_visible_after_ms": balance_ms, "chain_visible_after_ms": chain_ms}})
            if action.get("hint", self.p1cfg.get("hint_on_fill", False)):
                self.p1_schedule_hint(
                    action.get("hint_order_id", maker_id), [tx],
                    delay_ms=int(action.get("hint_delay_ms", self.p1cfg.get("hint_delay_ms", 0))),
                    events=action.get("hint_events"), status=action.get("hint_status"),
                    burst=int(action.get("hint_burst", 1)),
                    interval_ms=int(action.get("hint_interval_ms", 0)))
        elif op == "advance_block":
            if self.p1_chain is None:
                raise ValueError("advance_block requires a p1 peer fixture")
            with self.lock:
                self.p1_chain.advance(self)
                block = self.p1_chain.blocks[self.p1_chain.head][0]
            self.log({"p1_block_advanced": {
                "number": block["number"], "hash": block["hash"],
                "perf_ns": time.perf_counter_ns(), "wall_ns": time.time_ns()}})
        elif op == "hint":
            oid = action["venue_order_id"]
            with self.lock:
                o = self.orders[oid]
                fills = o.get("fills", [])
                txs = action.get("txs") or ([fills[-1]["tx"]] if fills else [])
            self.p1_schedule_hint(
                oid, txs,
                delay_ms=int(action.get("hint_delay_ms", 0)),
                events=action.get("hint_events"),
                status=action.get("hint_status"),
                burst=int(action.get("hint_burst", 1)),
                interval_ms=int(action.get("hint_interval_ms", 0)))
        elif op == "show":
            oid, source = action["venue_order_id"], action.get("source", "rest")
            tx = action.get("tx")
            now = time.perf_counter_ns()
            with self.lock:
                o = self.orders[oid]
                for fill in o.get("fills", []):
                    if tx is None or fill["tx"] == tx:
                        fill.setdefault("_visibility", {})[source] = now
            self.log({"p1_visibility_released": {"venue_order_id": oid, "source": source,
                                                  "tx": tx, "perf_ns": now, "wall_ns": time.time_ns()}})
        elif op == "disconnect":
            self.p1_disconnect_clients(int(action.get("code", 1001)))
        else:
            raise ValueError("unknown p1 action %r" % (op,))

    def p1_schedule_hint(self, oid, txs, *, delay_ms=0, events=None, status=None,
                         burst=1, interval_ms=0):
        if events is None:
            events = self.p1cfg.get("hint_events", ["order", "trade"])
        if isinstance(events, str):
            events = [events]
        if list(events) == ["both"]:
            events = ["order", "trade"]
        status = status or self.p1cfg.get("hint_status", "MATCHED")
        now = time.perf_counter_ns()
        for i in range(max(1, int(burst))):
            for kind in events:
                due = now + int(delay_ms + i * interval_ms) * 1_000_000
                self.p1_scheduled.append({"due_perf_ns": due, "kind": "hint",
                                          "venue_order_id": oid, "txs": list(txs),
                                          "event": kind, "status": status})

    def p1_hint_frames(self, o, fills, event, status):
        cfg = self.cfg
        asset = o.get("asset", cfg["asset_id"])
        condition = o.get("condition", cfg["condition"])
        full = o.get("full_shares")
        matched = int(o.get("shares", 0))
        side = "SELL" if o.get("sale") else "BUY"
        price = o.get("original_price") or "0.5"
        stamp_ms = str(time.time_ns() // 1_000_000)
        sec = str(time.time_ns() // 1_000_000_000)
        fee_bps = str(cfg.get("fee_rate_bps", 1000))
        trade_ids = [self.trade_id(f["tx"]) for f in fills]
        if event == "trade":
            frames = []
            for fill in fills:
                shares = int(fill["shares"])
                row = self.trade_row(o, fill)
                link = fill.get("p1_link") or {}
                own_taker = bool(link) and row["taker_order_id"] == o["id"]
                if not link:
                    own_taker = bool(self.p1cfg.get("taker_is_own"))
                maker = dict(row["maker_orders"][0], fee_rate_bps=fee_bps, outcome="Yes",
                             outcome_index=0,
                             owner=("peer" if self.p1cfg.get("taker_is_own") and not link
                                    else self.api_key))
                taker = row["taker_order_id"]
                frame = {"event_type": "trade", "type": "TRADE", "id": self.trade_id(fill["tx"]),
                         "taker_order_id": taker, "market": condition, "asset_id": asset,
                         "outcome": "Yes", "side": row["side"],
                         "price": row["price"], "size": str(shares), "status": status,
                         "match_time": sec, "last_update": sec, "timestamp": stamp_ms,
                         "fee_rate_bps": fee_bps, "owner": self.api_key,
                         "trade_owner": self.api_key, "maker_address": maker["maker_address"],
                         "trader_side": "TAKER" if own_taker else "MAKER",
                         "maker_orders": [maker]}
                # MATCHED-only frames deliberately omit the hash so the private
                # hint can only wake REST; CONFIRMED carries the tx for the
                # existing receipt/RPC verification path.
                if status.upper() in ("CONFIRMED", "MINED") and not self.p1cfg.get("omit_trade_hash"):
                    frame["transaction_hash"] = fill["tx"]
                frames.append(frame)
            return frames
        if event == "order":
            return [{"event_type": "order", "type": "UPDATE" if matched > 0 else "PLACEMENT",
                     "id": o["id"], "owner": self.api_key, "market": condition,
                     "asset_id": asset, "side": side, "order_type": cfg.get("tif", "GTC"),
                     "status": "MATCHED" if (full is not None and matched >= full) else "LIVE",
                     "original_size": str(full if full is not None else 10),
                     "size_matched": str(matched), "price": price,
                     "associate_trades": trade_ids, "timestamp": stamp_ms,
                     "order_owner": self.api_key, "maker_address": self.funder,
                     "outcome": "Yes"}]
        raise ValueError("unknown p1 hint event %r" % (event,))

    def p1_send_hint(self, item):
        oid = item["venue_order_id"]
        with self.lock:
            o = self.orders.get(oid)
            if o is None:
                self.log({"p1_wss_hint_skipped": {"venue_order_id": oid,
                          "reason": "unknown_order", "perf_ns": time.perf_counter_ns()}})
                return
            fills = [f for f in o.get("fills", []) if f["tx"] in set(item["txs"])]
            if not fills:
                self.log({"p1_wss_hint_skipped": {"venue_order_id": oid,
                          "reason": "no_matching_fills", "perf_ns": time.perf_counter_ns()}})
                return
            frames = self.p1_hint_frames(o, fills, item["event"], item["status"])
        meta = {"venue_order_id": oid, "txs": list(item["txs"]),
                "hint_event": item["event"], "hint_status": item["status"]}
        self.p1_broadcast(frames, meta)

    def p1_broadcast(self, frames, meta):
        with self.wss_lock:
            clients = list(self.wss_clients)
        if not clients:
            self.log({"p1_wss_hint_skipped": dict(meta, reason="no_subscriber",
                                                  frames=len(frames),
                                                  perf_ns=time.perf_counter_ns(),
                                                  wall_ns=time.time_ns())})
            return False
        delivered = False
        for frame in frames:
            text = json.dumps(frame, separators=(",", ":"))
            sent = []
            for client in clients:
                try:
                    client.send_text(text)
                    sent.append(client.ident)
                except Exception as error:
                    self.log({"p1_wss_send_error": {"client": client.ident,
                                                    "error": repr(error)}})
            now = time.perf_counter_ns()
            self.log({"p1_wss_hint_sent": dict(meta, event_type=frame.get("event_type"),
                                                frame_id=frame.get("id"),
                                                size_matched=frame.get("size_matched"),
                                                clients=sent,
                                                perf_ns=now, wall_ns=time.time_ns())})
            delivered = delivered or bool(sent)
        return delivered

    def p1_dispatch(self, item):
        if item.get("kind") == "hint":
            self.p1_send_hint(item)

    def p1_disconnect_clients(self, code=1001):
        with self.wss_lock:
            clients = list(self.wss_clients)
        for client in clients:
            client.close(code)
        self.log({"p1_wss_disconnect": {"clients": len(clients), "code": code,
                                        "perf_ns": time.perf_counter_ns(),
                                        "wall_ns": time.time_ns()}})

    def authenticate(self, headers, method, path, raw):
        payload = (headers["POLY_TIMESTAMP"] + method + path).encode() + raw
        mac = base64.urlsafe_b64encode(hmac.digest(self.hmac_secret, payload, "sha256")).decode()
        assert hmac.compare_digest(mac, headers["POLY_SIGNATURE"])
        assert headers["POLY_ADDRESS"].lower() == self.signer.lower() and headers["POLY_API_KEY"] == self.api_key
        assert headers["POLY_PASSPHRASE"] == self.passphrase

    def derive(self, headers):
        assert self.cfg.get("managed_credentials") and headers["POLY_NONCE"] == "0"
        assert abs(time.time() - int(headers["POLY_TIMESTAMP"])) < 30
        typed = encode_typed_data(
            domain_data={"name":"ClobAuthDomain","version":"1","chainId":137},
            message_types={"ClobAuth":[{"name":name,"type":dtype} for name,dtype in
                (("address","address"),("timestamp","string"),("nonce","uint256"),("message","string"))]},
            message_data={"address":self.signer,"timestamp":headers["POLY_TIMESTAMP"],"nonce":0,
                          "message":"This message attests that I control the given wallet"},
        )
        assert headers["POLY_ADDRESS"] == self.signer
        assert Account.recover_message(typed, signature=headers["POLY_SIGNATURE"]) == self.signer
        self.log({"authentication":"EOA_L1"})
        return {"apiKey":self.api_key, "secret":base64.urlsafe_b64encode(self.hmac_secret).decode(),
                "passphrase":self.passphrase}

    def units(self, token=None):
        with self.lock:
            if self.p1cfg:
                def cash(r):
                    all_fills = r.get("fills") or []
                    if all_fills:
                        fills = [f for f in all_fills if self.fill_visibility(f, "balance")]
                        principal = sum(int(f["principal"]) for f in fills)
                        fee = sum(int(f["fee"]) for f in fills)
                    else:
                        principal, fee = int(r.get("principal", 0)), int(r.get("fee", 0))
                    return (-1 if r.get("sale") else 1) * principal + fee

                def shares(r):
                    all_fills = r.get("fills") or []
                    if all_fills:
                        count = sum(int(f["shares"]) for f in all_fills
                                    if self.fill_visibility(f, "balance"))
                    else:
                        count = int(r.get("shares", 0))
                    return (-1 if r.get("sale") else 1) * count

                if token is None:
                    return (self.starting_units() + self.deposit_units()
                            - sum(cash(r) for r in self.orders.values()))
                assert token in self.cfg["fixture_claims"]
                return 1_000_000*sum(shares(r) for r in self.orders.values() if r["asset"] == token)
            if token is None:
                return (self.starting_units() + self.deposit_units()
                        - sum((-1 if r.get("sale") else 1)*r["principal"]+r["fee"] for r in self.orders.values()))
            assert token in self.cfg["fixture_claims"]
            return 1_000_000*sum((-1 if r.get("sale") else 1)*r["shares"] for r in self.orders.values() if r["asset"]==token)

    def accept(self, payload, *, started_perf_ns=None, started_wall_ns=None):
        wire = payload["order"]
        cfg = self.cfg
        if "fixture_claims" in cfg:
            token=wire["tokenId"]
            cfg=dict(cfg,asset_id=token,condition=cfg["fixture_claims"][token])
        tif = cfg.get("tif", "FAK")
        assert tif in ("FAK", "FOK","GTC") and payload["owner"] == self.api_key and payload["orderType"] == tif
        if "tif" in cfg:
            self.log({"received_tif": payload["orderType"]})
        # The inventory probe submits the signed BUY 10 first, then a separate
        # resting SELL 6 boundary order on the same synthetic account. It is
        # not a roundtrip fill; let the exact wire/side assertions in the
        # inventory branch below validate both orders.
        inventory_probe = bool(self.p1cfg.get("inventory_probe"))
        sell = (cfg["case"] == "roundtrip" or inventory_probe) and bool(self.orders)
        assert wire["tokenId"] == cfg["asset_id"] and wire["side"] == ("SELL" if sell else "BUY") and wire["maker"] == self.funder
        mixed=cfg.get("mixed_terms") and wire["tokenId"]=="768"
        tiny=cfg.get("small_first") and not self.orders
        expected_wire = ("100000","10000000") if tiny else ("20000000","12000000") if sell else ("4000000","8000000") if mixed else ("5000000","10000000")
        allowed_wire = cfg.get("wire_amounts")
        if allowed_wire is None:
            assert (wire["makerAmount"],wire["takerAmount"]) == expected_wire
        else:
            # Controlled fixture for other exact synthetic unit sizes (A group, C3).
            assert [wire["makerAmount"],wire["takerAmount"]] in allowed_wire, (wire["makerAmount"], wire["takerAmount"])
        assert int(wire["metadata"], 16) and wire["signatureType"] == self.signature_type
        version, neg = cfg["version"], cfg["negative_risk"]
        route = next(r for r in ROUTES if r[0] == version and (version == "v2" or r[1] == neg))
        if self.wallet_type != "EOA":
            expected, oid = reference_order(wire, self.funder, self.signer, self.signature_type,
                                            self.key, route[3], route[4], self.api_key, tif)
            assert payload == expected, "native wire order differs from Polymarket's SDK output"
        else:
            typed = {key: wire[key] for key, _ in FIELDS}
            typed.update(side=int(sell))
            for k, t in FIELDS:
                if t.startswith("uint"):
                    typed[k] = int(typed[k])
            msg = encode_typed_data(full_message={
                "types": {"EIP712Domain": entries(DOMAIN), "Order": entries(FIELDS)}, "primaryType": "Order",
                "domain": {"name": "Polymarket CTF Exchange", "version": route[3], "chainId": 137, "verifyingContract": route[4]},
                "message": typed,
            })
            assert Account.recover_message(msg, signature=wire["signature"]) == self.signer
            oid = hx(keccak(b"\x19" + msg.version + msg.header + msg.body))
        tx = hx(keccak(bytes.fromhex(oid[2:]) + b"controlled inclusion"))
        partial = cfg["case"] == "partial-lost-response"
        assert not partial or tif == "FAK"
        item = {"id": oid, "metadata": wire["metadata"], "tx": tx, "exchange": route[4], "shares": 12 if partial else 20,
                "principal": 3_000_000 if partial else 5_000_000, "fee": 120_000 if partial else 200_000}
        if mixed:
            item.update(shares=16,principal=4_000_000,fee=100_000)
        if "fixture_claims" in cfg:
            item.update(asset=token,condition=cfg["condition"],at_ns=int(self.block_time,16)*10**9)
        if tif == "GTC":
            if wire["side"] == "BUY":
                full_shares = int(wire["takerAmount"]) // 1_000_000
                full_principal = int(wire["makerAmount"])
            else:
                full_shares = int(wire["makerAmount"]) // 1_000_000
                full_principal = int(wire["takerAmount"])
            item.update(full_shares=full_shares, full_principal=full_principal,
                        full_fee=full_principal * 4 // 100,
                        original_price=format((Decimal(full_principal) / Decimal(full_shares * 1_000_000)).normalize(), "f"))
        fill_gtc = tif=="GTC" and cfg.get("fill_gtc")
        if tif=="GTC" and not fill_gtc:
            item.update(resting=True,shares=0,fee=0,principal=0)
        elif fill_gtc:
            # Controlled only: treat the approved GTC order as fully matched at
            # its signed wire amounts while keeping the real GTC order type and
            # normal CLOB/trade/receipt readback shapes.
            assert wire["side"] == "BUY"
            full_shares = item["full_shares"]
            full_principal = item["full_principal"]
            shares = cfg.get("partial_gtc", full_shares)
            principal = full_principal * shares // full_shares
            fee = principal * 4 // 100
            item.update(shares=shares, principal=principal, fee=fee)
            if "partial_gtc" in cfg:
                item.update(resting=True)
        if sell:
            item.update(sale=True,principal=12_000_000)
        # Record every fill as its own list entry. Legacy orders get one entry
        # from their original order-level fields; GTC orders start with none.
        if item["shares"] > 0:
            self.append_fill(item, item["shares"], item["principal"], item["fee"])
        initial = int(cfg.get("initial_fill_shares", 0))
        if self.p1cfg.get("inventory_probe"):
            # Only the signed GTC BUY 10 and a subsequent resting SELL 6
            # are allowed.  Never carry a legacy fixed SELL principal into
            # the balance of a zero-filled order in this probe.
            #
            # Round-3 `inventory_open` keeps the original BUY resting with 4
            # shares while a non-crossing SELL 6 is posted at 0.55 (wire:
            # 6 shares out / 3.30 pUSD in).  Old I6/I7 keep the exact 0.50
            # wire assertion below unchanged.
            side = wire["side"]
            assert tif == "GTC" and item["resting"] and not fill_gtc
            assert wire["tokenId"] == "512" and not item["shares"] and not item["fee"]
            if side == "SELL":
                if self.p1cfg.get("inventory_open"):
                    price = Decimal(str(self.p1cfg.get("inventory_sell_price", "0.55")))
                    expected_principal = int(price * 6_000_000)
                    assert (wire["makerAmount"], wire["takerAmount"]) == (
                        "6000000", str(expected_principal))
                    assert item["full_shares"] == 6 and item["full_principal"] == expected_principal
                    assert Decimal(str(wire["makerAmount"])) == Decimal(6_000_000)
                else:
                    assert (wire["makerAmount"], wire["takerAmount"]) == ("6000000", "3000000")
                    assert item["full_shares"] == 6 and item["full_principal"] == 3_000_000
                item.update(sale=True, principal=0)
            else:
                assert side == "BUY" and not item.get("sale")
                assert (wire["makerAmount"], wire["takerAmount"]) == ("5000000", "10000000")
        if cfg.get("first_order_fills_only"):
            with self.lock:
                if hasattr(self, "_first_fixture_order"):
                    initial = 0
                else:
                    self._first_fixture_order = oid
        if tif == "GTC" and not fill_gtc and initial > 0:
            principal = item["full_principal"] * initial // item["full_shares"]
            self.append_fill(item, initial, principal, principal * 4 // 100)
        with self.lock:
            assert oid not in self.orders
            self.orders[oid] = item
        self.log({"post": item, "verified_signature_type": self.wallet_type, "signature_domain": route[3],
                  "wire": {name: value for name, value in wire.items() if name != "signature"},
                  "started_perf_ns": started_perf_ns, "started_wall_ns": started_wall_ns})
        return item

    def history_fault(self):
        if not self.cfg.get("controlled_history_faults"):
            return None
        path = self.dir / "history-fault.json"
        if not path.exists():
            return None
        value = json.loads(path.read_text(encoding="utf8"))["fault"]
        if value not in ("hide-trade", "hide-log", "hide-both", "hide-both-changed", "no-receipt", "wrong-fee", "wrong-qty", "second-read", None):
            raise ValueError("unexpected controlled history fault")
        return value

    def fill_log(self, order, item, block):
        shares = item["shares"] * 1_000_000
        data = encode(["uint8", "uint256", "uint256", "uint256", "uint256", "bytes32", "bytes32"],
                      [int(order.get("sale", False)),
                       int(order.get("asset", self.cfg["asset_id"])),
                       shares if order.get("sale") else item["principal"],
                       item["principal"] if order.get("sale") else shares,
                       item["fee"], bytes(32), bytes.fromhex(order["metadata"][2:])])
        return {"transactionHash": item["tx"], "blockNumber": block["number"], "blockHash": block["hash"],
                "address": order["exchange"], "logIndex": hex(int(item.get("log_index", 5))),
                "removed": False, "data": hx(data),
                "topics": [hx(keccak(text=FILL)), order["id"], hx(encode(["address"], [self.funder])),
                           hx(encode(["address"], [OTHER]))]}

    def wallet_logs(self, params, head, *, chain=None):
        """Called under the fixture lock. Select finalized chain events independent of CLOB and receipt reads."""
        if not isinstance(params, list) or len(params) != 1 or not isinstance(params[0], dict):
            raise ValueError("expected one controlled log filter")
        query = params[0]
        if set(query) != {"fromBlock", "toBlock", "address", "topics"}:
            raise ValueError("unexpected controlled log filter")
        if query["topics"] != [hx(keccak(text=FILL)), None, hx(encode(["address"], [self.funder]))]:
            raise ValueError("unexpected controlled log wallet or event")
        addresses = query["address"]
        known = {route[4].lower() for route in ROUTES}
        if not isinstance(addresses, list) or not addresses or any(
                not isinstance(a, str) or a.lower() not in known for a in addresses):
            raise ValueError("unexpected controlled log exchange")
        addresses = {a.lower() for a in addresses}
        bounds = [query["fromBlock"], query["toBlock"]]
        if any(not isinstance(v, str) or len(v) > 18 or not v.startswith("0x") or hex(int(v, 16)) != v
               for v in bounds):
            raise ValueError("expected explicit canonical block quantities")
        low, high = (int(v, 16) for v in bounds)
        if low > high or high > head or high - low >= 2048:
            raise ValueError("invalid finalized block range")
        fault = self.history_fault()
        rows = []
        for order in self.orders.values():
            if order["exchange"].lower() not in addresses:
                continue
            for item in order.get("fills", ()):
                height = 100
                if chain is not None:
                    key = (item["tx"], int(item.get("log_index", 5)))
                    if key not in chain.tx_facts:
                        continue
                    height = chain.tx_block[item["tx"]]
                if not low <= height <= high:
                    continue
                block = chain.blocks[height][0] if chain is not None else {"number": "0x64", "hash": BLOCK}
                if fault == "wrong-fee":
                    item = dict(item, fee=item["fee"] + 1)
                rows.append(self.fill_log(order, item, block))
        rows.sort(key=lambda r: (int(r["blockNumber"], 16), int(r["logIndex"], 16)))
        if self.cfg.get("controlled_history_faults"):
            # Per-run counter under the same lock as the finalized snapshot.
            self.log_fault_reads = getattr(self, "log_fault_reads", 0) + 1 if fault == "second-read" else 0
            if fault in ("hide-log", "hide-both", "hide-both-changed") or self.log_fault_reads > 1:
                return []
        return rows

    def receipt(self, o, fill=None):
        if fill is None:
            fill = (o.get("fills") or [None])[0] or dict(tx=o["tx"], shares=o["shares"],
                                                         principal=o["principal"], fee=o["fee"])
        tx = fill["tx"]
        # E05: one transaction can carry several OrderFilled logs (e.g. two own
        # orders as maker and taker).  Build every log for this tx, each with its
        # own logIndex and order hash, so attribution is by log position.
        entries = []
        for order in self.orders.values():
            for candidate in order.get("fills", ()):
                if candidate.get("tx") == tx:
                    entries.append((int(candidate.get("log_index", 5)), order, candidate))
        if not entries:
            entries = [(int(fill.get("log_index", 5)), o, fill)]
        entries.sort(key=lambda item: item[0])
        base = {"transactionHash": tx, "blockHash": BLOCK, "blockNumber": "0x64"}
        block = {"number": base["blockNumber"], "hash": base["blockHash"]}
        logs = [self.fill_log(order, item, block) for _, order, item in entries]
        return {**base, "status": "0x1", "logs": logs}


# --------------------------------------------------------------------- P1 raw user WSS
class P1FinalizedChain:
    """Immutable synthetic chain cuts. CLOB and receipt visibility remain independent."""

    def __init__(self):
        self.blocks = {}
        self.tx_block = {}
        self.tx_facts = {}
        self.head = 99

    def capture(self, w, now):
        # Caller holds the fixture lock. Use one cut for all instruments.
        cash = w.starting_units() + w.deposit_units()
        shares = {str(k): 0 for k in w.cfg["fixture_claims"]}
        pending = {}
        for order in w.orders.values():
            asset = str(order["asset"])
            sign = -1 if order.get("sale") else 1
            if not order.get("fills") and any(order.get(k) for k in ("principal", "shares", "fee")):
                raise ValueError("P1 requires individual fill evidence")
            for fill in order.get("fills", ()):
                if (fill.get("_visibility") or {}).get("chain", 0) > now:
                    continue
                tx = fill["tx"]
                log_index = int(fill.get("log_index", 5))
                facts = (order["id"], asset, sign, int(fill["shares"]),
                         int(fill["principal"]), int(fill["fee"]))
                key = (tx, log_index)
                if key in pending or self.tx_facts.get(key, facts) != facts:
                    raise ValueError("duplicate or mutated synthetic tx log")
                if tx in self.tx_block and key not in self.tx_facts:
                    raise ValueError("finalized transaction gained a new log")
                pending[key] = facts
                cash -= sign * facts[4] + facts[5]
                shares[asset] += sign * facts[3] * 1_000_000
        if not set(self.tx_block) <= {key[0] for key in pending}:
            raise ValueError("finalized transaction disappeared")
        if cash < 0 or any(v < 0 for v in shares.values()):
            raise ValueError("negative synthetic balances")
        if self.blocks and self.blocks[self.head][1:] == (cash, shares) and self.tx_facts == pending:
            return
        self.head += 1
        height = self.head
        canonical = sorted([key[0], key[1], list(value)] for key, value in pending.items())
        digest = BLOCK if height == 100 else "0x" + hashlib.sha256(
            json.dumps([self.blocks[height-1][0]["hash"], height, cash, shares, canonical],
                       sort_keys=True).encode()).hexdigest()
        self.blocks[height] = ({"number": hex(height), "hash": digest, "timestamp": w.block_time}, cash, shares)
        for tx, _log_index in pending:
            self.tx_block.setdefault(tx, height)
        self.tx_facts = pending

    def advance(self, w):
        """E04: advance one finalized head carrying no new balance/fill state.

        Existing blocks stay immutable (number, hash and state unchanged); only a
        new head with a fresh hash is appended.  A later query with unchanged
        state keeps this head instead of allocating another block.
        """
        if not self.blocks:
            self.capture(w, time.perf_counter_ns())
        previous = self.blocks[self.head][0]["hash"]
        self.head += 1
        height = self.head
        digest = "0x" + hashlib.sha256(json.dumps(
            ["empty-block", previous, hex(height)], sort_keys=True).encode()).hexdigest()
        _block, cash, shares = self.blocks[height - 1]
        self.blocks[height] = ({"number": hex(height), "hash": digest,
                                "timestamp": w.block_time}, cash, shares)

    def query(self, w, method, params, now):
        self.capture(w, now)
        if method == "eth_getLogs":
            return w.wallet_logs(params, self.head, chain=self)
        if method == "eth_getTransactionReceipt":
            if w.history_fault() == "no-receipt":
                return None
            tx, = params
            height = self.tx_block.get(tx)
            if height is None:
                return None
            block = self.blocks[height][0]
            matching = [(order, fill) for order in w.orders.values()
                        for fill in order.get("fills", ()) if fill["tx"] == tx]
            if not matching:
                raise ValueError("missing synthetic transaction")
            if any((fill.get("_visibility") or {}).get("receipt", 0) > now
                   for _order, fill in matching):
                return None
            result = w.receipt(matching[0][0], matching[0][1])
            for row in [result, *result["logs"]]:
                row.update(blockHash=block["hash"], blockNumber=block["number"])
            return result
        if method == "eth_getBlockByNumber":
            tag, full = params
            if full is not False:
                raise ValueError("unexpected full RPC block")
            if tag == "0x63":
                return {"number": "0x63", "hash": PREVIOUS, "timestamp": w.block_time}
        elif method == "eth_call":
            call, tag = params
        else:
            raise ValueError("unsupported P1 method")
        h = self.head if tag in ("latest", "finalized") else int(tag, 16)
        if h not in self.blocks:
            raise ValueError("unknown synthetic height")
        block, cash, shares = self.blocks[h]
        if method == "eth_getBlockByNumber":
            return dict(block)
        data = call["data"].lower()
        target = call["to"].lower()
        who = format(int(w.funder, 16), "064x")
        # Only accept the fixture's two known balanceOf calls and wallet.
        if target == "0xc011a7e12a19f7b1f670d46f03b03f3342e82dfb" and data == "0x70a08231" + who:
            value = cash
        elif (target == "0x006f54f7f9a22e0000cc2ab60031000000ae9fef"
              and data.startswith("0x00fdd58e" + who) and len(data) == 138):
            value = shares[str(int(data[-64:], 16))]
        else:
            raise ValueError("unexpected P1 balance query")
        return "0x%064x" % value


class WsClient:
    """Minimal RFC 6455 server-side connection for the synthetic user feed."""

    def __init__(self, witness, conn, ident):
        self.witness = witness
        self.conn = conn
        self.ident = ident
        self.subscribed = False
        self.alive = True
        self.send_lock = threading.Lock()

    def _recv_exact(self, count):
        chunks, got = [], 0
        while got < count:
            data = self.conn.recv(count - got)
            if not data:
                raise EOFError("websocket close")
            chunks.append(data)
            got += len(data)
        return b"".join(chunks)

    def handshake(self):
        raw = b""
        while b"\r\n\r\n" not in raw:
            chunk = self.conn.recv(4096)
            if not chunk:
                raise EOFError("websocket closed before upgrade")
            raw += chunk
            if len(raw) > 32768:
                raise ValueError("websocket header too large")
        header = raw.split(b"\r\n\r\n", 1)[0].decode("latin1").split("\r\n")
        request = header[0].split()
        headers = {}
        for line in header[1:]:
            if ":" in line:
                key, value = line.split(":", 1)
                headers[key.strip().lower()] = value.strip()
        path = request[1] if len(request) > 1 else "/"
        key = headers.get("sec-websocket-key")
        if not key or "websocket" not in headers.get("upgrade", "").lower():
            raise ValueError("not a websocket upgrade")
        accept = base64.b64encode(hashlib.sha1((key + P1_WS_GUID).encode()).digest()).decode()
        self.conn.sendall(("HTTP/1.1 101 Switching Protocols\r\n"
                           "Upgrade: websocket\r\nConnection: Upgrade\r\n"
                           "Sec-WebSocket-Accept: %s\r\n\r\n" % accept).encode())
        self.conn.settimeout(None)
        self.witness.log({"wss_open": {"client": self.ident, "path": path}})

    def send_frame(self, opcode, payload):
        if isinstance(payload, str):
            payload = payload.encode("utf-8")
        size = len(payload)
        head = bytearray([0x80 | opcode])
        if size < 126:
            head.append(size)
        elif size < 65536:
            head.append(126)
            head += struct.pack(">H", size)
        else:
            head.append(127)
            head += struct.pack(">Q", size)
        with self.send_lock:
            if not self.alive:
                raise ConnectionError("websocket client closed")
            self.conn.sendall(bytes(head) + payload)

    def send_text(self, text):
        self.send_frame(1, text)

    def recv_frame(self):
        first, second = self._recv_exact(2)
        fin, opcode = bool(first & 0x80), first & 0x0F
        masked, size = bool(second & 0x80), second & 0x7F
        if size == 126:
            size = struct.unpack(">H", self._recv_exact(2))[0]
        elif size == 127:
            size = struct.unpack(">Q", self._recv_exact(8))[0]
        if size > 4_000_000:
            raise ValueError("websocket frame too large")
        mask = self._recv_exact(4) if masked else b""
        payload = self._recv_exact(size) if size else b""
        if masked:
            payload = bytes(payload[i] ^ mask[i % 4] for i in range(size))
        return fin, opcode, payload

    def close(self, code=1000):
        if not self.alive:
            return
        try:
            self.send_frame(8, struct.pack(">H", code))
        except Exception:
            pass
        self.alive = False
        try:
            self.conn.close()
        except Exception:
            pass

    def _auth(self, msg):
        auth = msg.get("auth")
        if not isinstance(auth, dict):
            return False, "missing_auth"
        api_key = auth.get("apiKey", auth.get("api_key", auth.get("key")))
        secret = auth.get("secret", auth.get("api_secret", auth.get("apiSecret")))
        passphrase = auth.get("passphrase")
        witness = self.witness
        expected = [witness.hmac_secret.decode("utf-8", "replace"),
                    base64.urlsafe_b64encode(witness.hmac_secret).decode()]
        if api_key != witness.api_key:
            return False, "api_key_mismatch"
        if secret not in expected:
            return False, "secret_mismatch"
        if passphrase != witness.passphrase:
            return False, "passphrase_mismatch"
        return True, None

    def handle_message(self, text):
        witness = self.witness
        if text == "PING":
            witness.log({"wss_ping": {"client": self.ident,
                                      "perf_ns": time.perf_counter_ns(),
                                      "wall_ns": time.time_ns()}})
            self.send_text("PONG")
            witness.log({"wss_pong_sent": {"client": self.ident,
                                           "perf_ns": time.perf_counter_ns(),
                                           "wall_ns": time.time_ns()}})
            return
        if text == "PONG":
            witness.log({"wss_pong_received": {"client": self.ident,
                                               "perf_ns": time.perf_counter_ns()}})
            return
        try:
            msg = json.loads(text)
        except ValueError:
            witness.log({"wss_invalid_json": {"client": self.ident, "bytes": len(text)}})
            return
        if (isinstance(msg, dict)
                and (msg.get("type") == "user"
                     or (msg.get("type") == "subscribe" and msg.get("channel") == "user"))):
            ok, reason = self._auth(msg)
            if not ok:
                witness.log({"wss_auth_failed": {"client": self.ident, "reason": reason,
                                                 "keys": sorted(msg.get("auth", {}).keys())
                                                 if isinstance(msg.get("auth"), dict) else []}})
                self.close(1008)
                return
            self.subscribed = True
            with witness.wss_lock:
                if self not in witness.wss_clients:
                    witness.wss_clients.append(self)
            witness.log({"wss_subscribe": {"client": self.ident, "type": msg.get("type"),
                                           "markets": msg.get("markets"),
                                           "perf_ns": time.perf_counter_ns(),
                                           "wall_ns": time.time_ns()}})
            if witness.p1cfg.get("wss_ack"):
                self.send_text(json.dumps({"type": "user", "channel": "user",
                                           "status": "subscribed"}))
            return
        witness.log({"wss_unexpected": {"client": self.ident,
                                        "keys": sorted(msg.keys()) if isinstance(msg, dict)
                                        else type(msg).__name__}})

    def run(self):
        witness = self.witness
        try:
            self.handshake()
            buffer, frag = b"", None
            while self.alive:
                fin, opcode, payload = self.recv_frame()
                if opcode == 8:
                    witness.log({"wss_close_frame": {"client": self.ident}})
                    break
                if opcode == 9:
                    self.send_frame(10, payload)
                    continue
                if opcode == 10:
                    witness.log({"wss_control_pong": {"client": self.ident}})
                    continue
                if opcode in (1, 2, 0):
                    if opcode != 0:
                        frag, buffer = opcode, payload
                    else:
                        buffer += payload
                    if fin:
                        if frag == 1:
                            self.handle_message(buffer.decode("utf-8", "replace"))
                        buffer, frag = b"", None
                else:
                    witness.log({"wss_ignored_opcode": {"client": self.ident, "opcode": opcode}})
        except Exception as error:
            witness.log({"wss_error": {"client": self.ident, "error": repr(error)}})
        finally:
            self.alive = False
            with witness.wss_lock:
                if self in witness.wss_clients:
                    witness.wss_clients.remove(self)
            try:
                self.conn.close()
            except Exception:
                pass
            witness.log({"wss_closed": {"client": self.ident}})


class WssServer:
    """TLS WebSocket listener on 127.0.0.1:0 using the repository test certificate."""

    def __init__(self, witness, cert, key):
        self.witness = witness
        self.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.tls.load_cert_chain(str(cert), str(key))
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(8)
        self.port = self.sock.getsockname()[1]
        self.next_client = 0
        self.stopped = False
        self.threads = []

    def start(self):
        threading.Thread(target=self._accept_loop, name="p1-wss-accept", daemon=True).start()

    def _accept_loop(self):
        while not self.stopped:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                break
            conn.settimeout(10)
            thread = threading.Thread(target=self._handle, args=(conn,), name="p1-wss-client",
                                      daemon=True)
            self.threads.append(thread)
            thread.start()

    def _handle(self, conn):
        try:
            conn = self.tls.wrap_socket(conn, server_side=True)
        except Exception as error:
            self.witness.log({"wss_tls_error": repr(error)})
            try:
                conn.close()
            except Exception:
                pass
            return
        with self.witness.wss_lock:
            self.next_client += 1
            ident = self.next_client
        WsClient(self.witness, conn, ident).run()

    def stop(self):
        self.stopped = True
        try:
            self.sock.close()
        except Exception:
            pass
        for thread in list(self.threads):
            if thread.is_alive() and thread is not threading.current_thread():
                thread.join(timeout=2)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, data, status=200, headers=None):
        body = json.dumps(data, separators=(",", ":")).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def do_DELETE(self):
        w=self.server.witness
        started_perf=time.perf_counter_ns(); started_wall=time.time_ns()
        raw=self.rfile.read(int(self.headers["Content-Length"]))
        assert self.server.role=="clob" and self.path=="/order"
        w.authenticate(self.headers,"DELETE",self.path,raw)
        oid=json.loads(raw)["orderID"]
        with w.lock:
            if w.cfg.get("external_order_fixture") and oid not in w.orders:
                (w.dir / "foreign-cancel-attempt").touch()
            o=w.orders[oid]
            assert o["resting"] and not o.get("canceled")
            eligible = not w.cfg.get("first_order_fills_only") or oid == w._first_fixture_order
            if eligible and w.cfg.get("cancel_fill") and o.get("full_shares",0)>o.get("shares",0):
                # Fill only the remaining quantity at the original price, as an
                # independent second fill (distinct tx => distinct native trade id).
                remaining=o["full_shares"]-o["shares"]
                principal=o["full_principal"]*remaining//o["full_shares"]
                w.append_fill(o, remaining, principal, principal * 4 // 100)
            o["canceled"]=True
        w.log({"cancel":oid,"started_perf_ns":started_perf,"started_wall_ns":started_wall})
        self.send({"canceled":[oid],"not_canceled":{}})

    def do_POST(self):
        try:
            started_perf = time.perf_counter_ns()
            started_wall = time.time_ns()
            if self.server.role == "clob" and self.server.witness.p1cfg:
                self.server.witness.log({"p1_post_attempt": True, "started_perf_ns": started_perf})
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            req = json.loads(raw)
            w = self.server.witness
            if self.server.role == "polygon" and self.path == "/":
                permission = permission_reply(w, req)
                if permission is not None:
                    w.log({"method": "eth_call", "params": req["params"], "result": permission,
                           "started_perf_ns": started_perf, "started_wall_ns": started_wall})
                    self.send({"jsonrpc": "2.0", "id": req["id"], "result": permission})
                    return
            if req.get("method") == "eth_getLogs" and (self.server.role != "polygon" or self.path != "/"):
                raise ValueError("controlled logs require the Polygon endpoint")
            if (self.server.role != "clob" and w.p1_chain is not None
                    and req.get("method") in ("eth_getBlockByNumber", "eth_call", "eth_getTransactionReceipt", "eth_getLogs")):
                method, params = req["method"], req["params"]
                if req.get("jsonrpc") != "2.0":
                    raise ValueError("invalid P1 JSON-RPC version")
                with w.lock:
                    result = w.p1_chain.query(w, method, params, time.perf_counter_ns())
                w.log({"method": method, "params": params, "result": result,
                       "started_perf_ns": started_perf, "started_wall_ns": started_wall})
                self.send({"jsonrpc": "2.0", "id": req["id"], "result": result})
                return
            if self.server.role == "clob":
                assert self.path == "/order"
                w.authenticate(self.headers, "POST", self.path, raw)
                item = w.accept(req, started_perf_ns=started_perf, started_wall_ns=started_wall)
                if (w.cfg.get("block_ack") and not w.ack_blocked_once
                        and not (w.dir / "ack-release").exists()):
                    # C1 barrier: the immutable receipt is recorded above, but the
                    # ACK is withheld while the driver kills the isolated process.
                    w.ack_blocked_once = True
                    w.log({"ack_blocked": item["id"]})
                    while not (w.dir / "ack-release").exists():
                        time.sleep(.05)
                if item.get("resting"):
                    self.send({"success":True,"status":"live","orderID":item["id"],"transactionsHashes":[]})
                    return
                if w.cfg["case"] == "crash-before-response":
                    # Hold the initial acknowledgement until the original Service no longer exists.
                    while not (w.dir / "first-service-exited").is_file():
                        time.sleep(.03)
                    self.close_connection = True
                    return
                if w.cfg["case"] == "partial-lost-response":
                    self.connection.shutdown(socket.SHUT_RDWR)
                    self.close_connection = True
                    return
                self.send({"success": True, "status": "matched", "orderID": item["id"], "transactionsHashes": [item["tx"]]})
            else:
                assert self.path == "/" and req["jsonrpc"] == "2.0"
                method, params = req["method"], req["params"]
                final = (w.dir / "allow-finality").exists()
                if method == "eth_chainId":
                    result = "0x89"
                elif method == "eth_getCode" and w.wallet_type != "EOA":
                    assert params == [w.funder.lower(), "latest"]
                    if w.wallet_type == "POLY_PROXY":
                        from polymarket.environments import PRODUCTION
                        implementation = PRODUCTION._config.wallet_derivation.proxy_implementation[2:].lower()
                        result = "0x363d3d373d3d3d363d73" + implementation + "5af43d82803e903d91602b57fd5bf3"
                    else:
                        result = "0x6001600055"
                elif method=="eth_call" and "fixture_claims" in w.cfg:
                    call,block=params
                    data=bytes.fromhex(call["data"][2:])
                    assert block in ("latest","0x64") and data[4:36]==encode(["address"],[w.funder])
                    token=None
                    if data[:4]==keccak(text="balanceOf(address,uint256)")[:4]:
                        token=str(int.from_bytes(data[36:],"big"))
                    else:
                        assert data[:4]==keccak(text="balanceOf(address)")[:4]
                    result=hx(encode(["uint256"],[w.units(token)]))
                elif method == "eth_call" and w.wallet_type != "EOA":
                    request, block = params
                    assert block == "latest"
                    if request["data"] == "0x" + keccak(text="owner()")[:4].hex():
                        assert request["to"] == w.funder.lower()
                        result = hx(encode(["address"], [w.signer]))
                    elif request["data"] == "0x" + keccak(text="getOwners()")[:4].hex():
                        assert request["to"] == w.funder.lower()
                        result = hx(encode(["address[]"], [[w.signer]]))
                    elif request["data"] == "0x" + keccak(text="getThreshold()")[:4].hex():
                        assert request["to"] == w.funder.lower()
                        result = hx(encode(["uint256"], [1]))
                    else:
                        from polymarket.environments import PRODUCTION
                        assert request["to"] == PRODUCTION._config.collateral_token.lower()
                        assert request["data"] == hx(keccak(text="balanceOf(address)")[:4] + encode(["address"], [w.funder]))
                        result = hx(encode(["uint256"], [w.starting_units()+w.deposit_units()]))
                elif (method == "eth_getTransactionReceipt" and w.cfg.get("reverted_claim_tx")
                      and params == [w.cfg["reverted_claim_tx"]]):
                    # This synthetic external transaction never goes through a sender.
                    result = None
                    if (w.dir / "claim-reverted").is_file():
                        result = {"transactionHash": params[0], "from": w.funder.lower(), "status": "0x0",
                                  "blockHash": BLOCK, "blockNumber": "0x64", "logs": [],
                                  "gasUsed": hex(60000), "effectiveGasPrice": hex(50000000000)}
                elif method == "eth_getLogs":
                    with w.lock:
                        result = w.wallet_logs(params, 100 if final else 99)
                elif method == "eth_getTransactionReceipt" and w.history_fault() == "no-receipt":
                    result = None
                elif method == "eth_getTransactionReceipt":
                    result = None
                    with w.lock:
                        for o in list(w.orders.values()):
                            for fill in o.get("fills", []):
                                if fill["tx"] == params[0] and w.fill_visibility(fill, "receipt"):
                                    result = w.receipt(o, fill)
                                    if w.history_fault() == "hide-both-changed":
                                        # Leave the wallet and original execution intact.
                                        entry, = result["logs"]
                                        result = dict(result, logs=[dict(entry, logIndex="0x6")])
                                    break
                            if result is not None:
                                break
                elif method == "eth_getBlockByNumber":
                    assert params == ["finalized", False] or params == ["0x64", False]
                    earlier = params[0] == "finalized" and not final
                    result = {"number": "0x63" if earlier else "0x64", "hash": PREVIOUS if earlier else BLOCK, "timestamp": w.block_time}
                else:
                    raise AssertionError("unexpected RPC method " + method)
                w.log({"method": method, "params": params, "result": result,
                       "started_perf_ns": started_perf, "started_wall_ns": started_wall})
                self.send({"jsonrpc": "2.0", "id": req["id"], "result": result})
        except Exception as e:
            self.server.witness.log({"error": repr(e), "path": self.path})
            self.send({"error": type(e).__name__}, 400)

    def do_GET(self):
        try:
            w = self.server.witness
            started_perf = time.perf_counter_ns()
            started_wall = time.time_ns()
            assert self.server.role == "clob"
            url = urlsplit(self.path)
            if url.path == "/auth/derive-api-key":
                self.send(w.derive(self.headers))
                return
            w.authenticate(self.headers, "GET", url.path, b"")
            if url.path == "/auth/api-keys":
                assert w.wallet_type != "EOA"
                w.log({"authentication":"CLOB_SIGNER_L2"})
                self.send({"apiKeys":[w.api_key]})
                return
            open_list = url.path in ("/data/orders", "/data/wallet-open-orders")
            if ((w.dir / "fail-order-queries").exists() and
                    w.cfg.get("missing_from_open_list") and open_list):
                result = {"data": [], "next_cursor": "LTE="}
                self.send(result)
                w.log({"get": url.path, "result": result, "c1_missing": True,
                       "started_perf_ns": started_perf, "started_wall_ns": started_wall})
                return
            if (w.dir / "fail-order-queries").exists() and (
                    url.path.startswith("/data/order/") or url.path == "/data/trades"
                    or (open_list and not w.cfg.get("missing_from_open_list"))):
                # C1: targeted order/trade queries are temporarily unavailable after restart.
                w.log({"queries_failed": url.path,
                       "started_perf_ns": started_perf, "started_wall_ns": started_wall})
                self.send({"error":"fixture targeted query temporarily unavailable"},503)
                return
            if url.path.startswith("/data/") or url.path == "/balance-allowance":
                w.apply_staged_evidence()
            if "fixture_claims" in w.cfg and open_list:
                if w.cfg.get("hold_watch") and not (w.dir/"watch-release").exists():
                    w.log({"watch_delayed":True})
                    if w.cfg.get("slow_success"):
                        until=time.monotonic()+4.5
                        while not (w.dir/"watch-release").exists() and time.monotonic()<until:
                            time.sleep(.02)
                    if not (w.dir/"watch-release").exists() or not w.cfg.get("slow_success"):
                        self.send({"error":"fixture account evidence pending"},503)
                        return
                if url.path == "/data/orders":
                    page = w.open_order_page()
                    if w.cfg.get("external_order_fixture"):
                        w.log({"get": url.path, "result": page,
                               "started_perf_ns": started_perf, "started_wall_ns": started_wall})
                else:
                    query = parse_qs(url.query, keep_blank_values=True)
                    assert set(query) <= {"cursor"}, query
                    cursor = query["cursor"][0] if "cursor" in query else None
                    page = w.wallet_open_order_page(cursor)
                    w.log({"get": self.path, "result": page,
                           "started_perf_ns": started_perf, "started_wall_ns": started_wall})
                self.send(page)
                return
            if url.path == "/balance-allowance":
                q = parse_qs(url.query)
                token = q.get("token_id", [None])[0]
                assert q["signature_type"] == [str(w.signature_type)]
                expected = "CONDITIONAL" if w.cfg["version"] == "v1" else "CONDITIONAL-V2"
                assert q["asset_type"] == (["COLLATERAL"] if token is None else [expected])
                if "fixture_claims" in w.cfg:
                    if w.cfg.get("slow_allowance") and token is None:
                        time.sleep(0.35)
                    balance = w.units(token)
                else:
                    w.log({"authentication":"ACCOUNT_L2"})
                    if token is None:
                        balance = w.starting_units() + w.deposit_units()
                    else:
                        assert token == w.cfg["asset_id"]
                        with w.lock:
                            balance = sum((-1 if row.get("sale") else 1) * row["shares"] * 1_000_000
                                          for row in w.orders.values())
                allowances = {route[4]: str(MAXIMUM) for route in ROUTES}
                self.send({"balance": str(balance), "allowances": allowances})
                return
            if url.path.startswith("/data/order/"):
                oid = url.path.split("/")[-1]
                hidden = w.dir / "unobservable-order"
                if w.cfg.get("isolation_probe") and hidden.exists() and hidden.read_text(encoding="ascii") == oid:
                    w.log({"isolation_probe": "unrecognized_order_reply"})
                    self.send({"future_protocol_revision": 917, "observation": "not indexed"})
                    return
                with w.lock:
                    o = w.orders[oid]
                    fills = [dict(fill) for fill in w.visible_fills(o, "rest")]
                    matched = sum(fill["shares"] for fill in fills)
                result = {"id": oid, "owner": w.api_key, "maker_address": w.funder, "market": o.get("condition",w.cfg["condition"]),
                          "asset_id": o.get("asset",w.cfg["asset_id"]), "side": "SELL" if o.get("sale") else "BUY", "order_type": w.cfg.get("tif", "FAK"), "status": "MATCHED",
                          "size_matched": str(matched)}
                if o.get("resting"):
                    full = o.get("full_shares")
                    if full is not None and matched >= full:
                        status = "MATCHED"
                    elif o.get("canceled"):
                        status = "CANCELED"
                    else:
                        status = "LIVE"
                    result.update(status=status, original_size=str(full if full is not None else 10),
                                  price=o.get("original_price","0.5"), expiration="0")
            elif url.path == "/data/trades":
                query = parse_qs(url.query)
                assert query["maker_address"][0].lower() == w.funder.lower() and query["market"][0] in w.cfg.get("fixture_claims",{"primary":w.cfg["condition"]}).values()
                if "next_cursor" not in query:
                    result = {"data": [], "next_cursor": "cGFnZT0="}
                else:
                    assert query["next_cursor"] == ["cGFnZT0="]
                    rows = []
                    for o in list(w.orders.values()):
                        if o.get("condition", w.cfg["condition"]) != query["market"][0]:
                            continue
                        for fill in w.visible_fills(o, "rest"):
                            if fill.get("shares", 0) > 0:
                                rows.append(w.trade_row(o, fill))
                    if w.cfg.get("duplicate_fill_rows"):
                        rows = rows + [dict(row, maker_orders=[dict(m) for m in row.get("maker_orders", [])])
                                       for row in rows]
                    fault = w.history_fault()
                    if fault in ("hide-trade", "hide-both", "hide-both-changed"):
                        rows = []
                    elif fault == "wrong-qty":
                        for row in rows:
                            row["size"] = "3"
                            for maker in row["maker_orders"]:
                                maker["matched_amount"] = "3"
                    result = {"data": rows, "next_cursor": "LTE="}
            else:
                raise AssertionError(url.path)
            w.log({"get": self.path, "result": {k:v for k,v in result.items() if k != "owner"},
                   "started_perf_ns": started_perf, "started_wall_ns": started_wall})
            self.send(result)
        except Exception as e:
            self.server.witness.log({"error": repr(e), "path": self.path})
            self.send({"error": type(e).__name__}, 400)


def main(directory):
    witness = Witness(directory)
    servers = {}
    for role in ("clob", "polygon"):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.role, server.witness = role, witness
        if role == "clob":
            tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.load_cert_chain(TLS / "localhost.pem", TLS / "localhost-test-key.pem")
            server.socket = tls.wrap_socket(server.socket, server_side=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        servers[role] = "127.0.0.1:" + str(server.server_port)
    if witness.p1cfg and witness.p1cfg.get("wss", True):
        wss = WssServer(witness, TLS / "localhost.pem", TLS / "localhost-test-key.pem")
        wss.start()
        servers["wss"] = "127.0.0.1:" + str(wss.port)
    witness.start_p1_control()
    save(directory / "peer-ready.json", servers)
    threading.Event().wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    main(parser.parse_args().directory)
