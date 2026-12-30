"""Read-only portfolio projections over checksum-pinned external research evidence."""
from collections import defaultdict
from datetime import datetime, timezone
import hashlib
import json
import re

from myrmeon_mcp_ledger import canonical_json
from myrmeon_mcp_rustbridge import BridgeError


UNIT = 100_000_000
LIMIT = 32 * 1024 * 1024


def require(ok):
    if not ok:
        raise ValueError("inconsistent portfolio evidence")


def fields(row, names, optional=""):
    require(isinstance(row, dict) and set(names.split()) <= row.keys()
            <= set((names + " " + optional).split()))


def identifier(value):
    require(isinstance(value, str) and 0 < len(value) <= 128 and value == value.strip()
            and value.isprintable())
    return value


def atoms(value):
    require(isinstance(value, str) and re.fullmatch(r"-?(0|[1-9][0-9]{0,30})(\.[0-9]{1,8})?", value))
    whole, _, part = value.lstrip("-").partition(".")
    result = (int(whole) * UNIT + int(part.ljust(8, "0"))) * (-1 if value.startswith("-") else 1)
    require(-(1 << 127) <= result < (1 << 127))
    return result


def money(value):
    if value is None:
        return None
    whole, part = divmod(abs(value), UNIT)
    return ("-" if value < 0 else "") + f"{whole}.{part:08}".rstrip("0").rstrip(".")


def stamp(value):
    if isinstance(value, str) and re.fullmatch(r"[0-9]{1,19}", value):
        value = int(value)
    require(type(value) is int and 0 <= value < 1 << 63)
    return value


def utc(text):
    m = re.fullmatch(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(?:\.(\d{1,9}))?(?:Z|\+00:00)", text)
    require(m)
    moment = datetime.fromisoformat(m[1]).replace(tzinfo=timezone.utc)
    delta = moment - datetime(1970, 1, 1, tzinfo=timezone.utc)
    return stamp((delta.days * 86400 + delta.seconds) * 10**9 + int((m[2] or "").ljust(9, "0")))


def rows(items, limit=2048):
    require(isinstance(items, list) and len(items) <= limit)
    return items


def balances(items):
    if not items:
        require(items is None or items == [])
        return None
    result = {}
    for row in rows(items, 64):
        fields(row, "asset amount")
        asset = identifier(row["asset"])
        require(asset not in result)
        result[asset] = atoms(row["amount"])
    return result


def amounts(values):
    return [dict(asset=a, amount=money(n)) for a, n in sorted(values.items())]


class Pricing:
    """A single direct/inverse conversion at each actual economic cutoff."""
    def __init__(self, currency):
        self.currency = identifier(currency)
        self.rates = defaultdict(list)
        self.used = {}
        self.chosen = {}

    def add(self, mark):
        fields(mark, "base quote rate source observed_ns available_ns max_age_ns")
        base, quote = identifier(mark["base"]), identifier(mark["quote"])
        require(base != quote and self.currency in (base, quote))
        asset, direction = (base, "DIRECT") if quote == self.currency else (quote, "INVERSE")
        observed, available = stamp(mark["observed_ns"]), stamp(mark["available_ns"])
        rate = atoms(mark["rate"])
        require(observed <= available and rate > 0)
        self.rates[asset].append((observed, available, direction, rate, identifier(mark["source"]),
                                  stamp(mark["max_age_ns"])))

    def select(self, asset, cutoff):
        candidates = self.rates.get(asset, ())
        if not candidates:
            return "MISSING_PRICE"
        visible = [m for m in candidates if m[1] <= cutoff]
        if not visible:
            return "NOT_VISIBLE"
        newest = max(m[:2] for m in visible)
        choices = {m for m in visible if m[:2] == newest}
        if len(choices) != 1:
            return "CONFLICTING_PRICE"
        observed, available, direction, rate, source, age = choices.pop()
        if cutoff - observed > age:
            return "STALE_PRICE"
        require(len(self.used) < 2048)
        self.used[asset, cutoff] = dict(asset=asset, direction=direction, rate=money(rate),
            source=source, observed_ns=str(observed), available_ns=str(available),
            max_age_ns=str(age), cutoff_ns=str(cutoff))
        return (rate, UNIT) if direction == "DIRECT" else (UNIT, rate)

    def convert(self, asset, amount, cutoff, issues):
        if not amount or asset == self.currency:
            return amount
        key = asset, cutoff
        if key not in self.chosen:
            self.chosen[key] = self.select(asset, cutoff)
        choice = self.chosen[key]
        if isinstance(choice, str):
            issues.add(f"{choice}:{asset}")
            return None
        # Match Core's signed floor to one reporting atom, including liabilities.
        return amount * choice[0] // choice[1]


def unique_object(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs))
    return result


class Projection:
    def __init__(self, currency, start, end):
        require(start < end)
        self.start, self.end = start, end
        self.pricing = Pricing(currency)
        self.books, self.postings = {}, {}
        self.transfers = defaultdict(list)
        self.paired = {}
        self.accounts = set()

    def account(self, venue, account, alias=None):
        key = identifier(venue), identifier(account)
        names = {key}
        if alias:
            names.add((identifier(alias["venue"]), identifier(alias["wallet"])))
        require(not self.accounts.intersection(names))
        self.accounts.update(names)
        return key

    def book(self, account, strategy, opening, closing, details=None):
        key = (*account, identifier(strategy))
        require(key not in self.books and len(self.books) < 64)
        self.books[key] = dict(opening=opening, closing=closing, details=details,
                               issues=set(), flows=[], fees=[])
        return key

    def post(self, owner, kind, asset, amount, at, transfer=None):
        require(self.start <= at <= self.end and kind in ("EXTERNAL", "INTERNAL", "FEE"))
        if kind == "INTERNAL":
            require(amount and identifier(transfer))
            self.transfers[transfer].append((owner, asset, amount, at))
        else:
            require(transfer is None)
        if kind == "FEE":
            self.books[owner]["fees"].append((asset, amount, at))
        else:
            self.books[owner]["flows"].append((asset, amount, at, transfer))

    def statement(self, data):
        fields(data, "schema start_ns end_ns venue account books")
        require(data["schema"] == "myrmeon-posted-books/1"
                and (stamp(data["start_ns"]), stamp(data["end_ns"])) == (self.start, self.end))
        account = self.account(data["venue"], data["account"])
        require(rows(data["books"], 64))
        for row in data["books"]:
            fields(row, "strategy", "opening closing flows fees")
            key = self.book(account, row["strategy"], balances(row.get("opening")), balances(row.get("closing")))
            for name in ("flows", "fees"):
                if row.get(name) is None:
                    self.books[key]["issues"].add("MISSING_" + name.upper())
                    continue
                for fact in rows(row[name]):
                    fields(fact, "id at_ns asset amount", "kind transfer_id" if name == "flows" else "")
                    kind = fact["kind"] if name == "flows" else "FEE"
                    require(name != "flows" or kind in ("EXTERNAL", "INTERNAL"))
                    post = (key, kind, identifier(fact["asset"]), atoms(fact["amount"]),
                            stamp(fact["at_ns"]), fact.get("transfer_id"))
                    # Source posting IDs identify one economic leg, never the transfer pair.
                    pid = identifier(fact["id"])
                    if pid in self.postings:
                        require(self.postings[pid] == post)
                        continue
                    require(len(self.postings) < 4096)
                    self.postings[pid] = post
                    self.post(*post)

    def reconcile(self):
        for tid, pair in self.transfers.items():
            a = pair[0]
            if len(pair) == 2:
                b = pair[1]
                if a[0] != b[0] and a[1] == b[1] and a[2] == -b[2] and a[3] == b[3]:
                    self.paired[tid] = {a[0], b[0]}
                    continue
            for owner, *_ in pair:
                self.books[owner]["issues"].add("UNMATCHED_TRANSFER" if len(pair) == 1 else "TRANSFER_CONFLICT")

    def summary(self, members, **labels):
        issues = set().union(*(self.books[key]["issues"] for key in members))
        price = self.pricing.convert

        def snapshot(side, cutoff):
            native, covered, complete, priced = defaultdict(int), 0, True, False
            for key in members:
                values = self.books[key][side]
                if values is None:
                    issues.add("MISSING_" + side.upper())
                    complete = False
                    continue
                for asset, amount in values.items():
                    native[asset] += amount
                    value = price(asset, amount, cutoff, issues)
                    if value is None:
                        complete = False
                    else:
                        covered += value
                        priced = True
            return amounts(native), (covered if complete or priced else None), (covered if complete else None)

        opening_rows, first, opening = snapshot("opening", self.start)
        closing_rows, last, closing = snapshot("closing", self.end)
        paired = {tid for tid, owners in self.paired.items() if owners <= members}
        fees_known = "MISSING_FEES" not in issues
        flows_known = not issues.intersection({"MISSING_FLOWS", "UNMATCHED_TRANSFER", "TRANSFER_CONFLICT"})
        native_fees = defaultdict(int)
        fees = net = weighted = 0
        for key in members:
            for asset, amount, at in self.books[key]["fees"]:
                native_fees[asset] += amount
                value = price(asset, amount, at, issues)
                if value is None:
                    fees_known = False
                else:
                    fees += value
            for asset, amount, at, transfer in self.books[key]["flows"]:
                # Eliminate both legs before pricing. A cross-boundary leg is
                # still a contribution or withdrawal of the narrower group.
                if transfer in paired:
                    continue
                value = price(asset, amount, at, issues)
                if value is None:
                    flows_known = False
                else:
                    net += value
                    weighted += value * (self.end - at)
        gain = pct = None
        if opening is not None and closing is not None and flows_known and fees_known:
            # Closing balances already include posted fees. Keep the Dietz
            # denominator in atom-nanoseconds until the final percentage.
            gain = closing - opening - net
            duration = self.end - self.start
            denominator = opening * duration + weighted
            if denominator > 0:
                magnitude = (abs(gain) * duration * 100 * UNIT + denominator // 2) // denominator
                pct = -magnitude if gain < 0 else magnitude
            else:
                issues.add("NONPOSITIVE_CAPITAL")
        return dict(**labels, opening=money(opening), closing=money(closing),
            covered_opening=money(first), covered_closing=money(last), net_flow=money(net if flows_known else None),
            net_gain=money(gain), return_pct=money(pct), fees=money(fees if fees_known else None),
            internal_pairs=len(paired), native_opening=opening_rows, native_closing=closing_rows,
            native_fees=amounts(native_fees), issues=sorted(issues))

    def result(self):
        require(self.books)
        self.reconcile()
        result = dict(schema="myrmeon-portfolio-returns/1", currency=self.pricing.currency,
                      start_ns=str(self.start), end_ns=str(self.end), method="MODIFIED_DIETZ",
                      portfolio=self.summary(set(self.books)))
        for group, axes in (("accounts", (0, 1)), ("strategies", (2,)), ("venues", (0,)), ("books", (0, 1, 2))):
            keys = defaultdict(set)
            for key in self.books:
                keys[tuple(key[i] for i in axes)].add(key)
            items = []
            for values, members in sorted(keys.items()):
                labels = {("venue", "account", "strategy")[i]: v for i, v in zip(axes, values)}
                item = self.summary(members, **labels)
                if group == "books" and self.books[values]["details"] is not None:
                    item["details"] = self.books[values]["details"]
                items.append(item)
            result[group] = items
        result["marks"] = [value for _, value in sorted(self.pricing.used.items())]
        return result


def snapshot_digest(obj):
    return hashlib.sha256(canonical_json(obj).encode("utf-8")).hexdigest()


def reported_fees(report, events, quote):
    """Rebuild each charge from the first observation of each confirmed receipt."""
    states, changes, seen = {}, defaultdict(list), {}
    for order in rows(report["orders"]):
        executions = rows(order["executions"])
        records = rows(order["fee_state"])
        require([s["delivery"] for s in records] == executions)
        for state in records:
            delivery = identifier(state["delivery"])
            require(delivery not in states)
            states[delivery] = order["id"], order["strategy"], state
    for event in events:
        if event["type"] != "FEE":
            continue
        pid, delivery = identifier(event["id"]), event["delivery"]
        order, strategy, _ = states[delivery]
        require((event["order"], event["strategy"], event["asset"]) == (order, strategy, quote))
        # Repeated native reports can be observed at a later clock. They
        # neither move the original charge date nor change its FX value.
        fact = {k: v for k, v in event.items() if k != "at_ns"}
        if pid in seen:
            require(seen[pid] == fact)
            continue
        seen[pid] = fact
        chain = changes[delivery]
        prior, previous = (chain[-1][0], chain[-1][1]) if chain else (None, 0)
        require(event["prior"] == prior)
        amount = atoms(event["amount"])
        chain.append((pid, amount, stamp(event["at_ns"]), amount - previous))
    charges, bases = {}, {}
    for fill in rows(report["fills"]):
        delivery = fill["delivery"]
        order, strategy, state = states.pop(delivery)
        require((fill["order"], fill["strategy"]) == (order, strategy)
                and atoms(fill["fee"]) == 0 and atoms(fill["expected_fee"]) == atoms(state["expected"]))
        chain = changes[delivery]
        if chain:
            require(chain[0][2] >= stamp(fill["traded_ns"]) and chain[-1][0] == state["latest"]
                    and chain[-1][1] == atoms(state["confirmed"]))
            # Corrections at the same clock share one valuation. Net their
            # deltas before signed floor rounding to avoid inventing an atom.
            changes_at = defaultdict(int)
            for _, _, at, delta in chain:
                changes_at[at] += delta
            charges[delivery] = list(changes_at.items())
            basis = atoms(state["open_entry_fee"])
        else:
            require(state["latest"] is None and state["confirmed"] is None)
            charges[delivery] = basis = None
        if fill["side"] == "BUY":
            bases[delivery] = (strategy, basis)
    require(not states)
    return charges, bases


def covered(projection, header, head):
    """Adapt an archived PAPER stream. Never open an owner, registry, Worker or service."""
    template, cursor = header["template"], head["cursor"]
    account, report = template["account"], cursor["report"]
    events = rows(cursor["events"], 1024)
    fields(header["custody"], "venue wallet registry_sha256")
    require(re.fullmatch("[0-9a-f]{64}", header["custody"]["registry_sha256"]) and "events" not in template)
    delayed = template["schema"] == "local-covered-program/3"
    require(delayed == (template["model"] == "reported-ioc/1"))
    base = snapshot_digest(header)
    require(header["schema"] == "local-covered-stream/2" and account["mode"] == "PAPER"
            and head["schema"] in ("local-covered-paper-head/1", "covered-journal-head/1", "covered-paper-head/1")
            and head["header_sha256"] == cursor["header_sha256"] == base
            and cursor["schema"] == "local-covered-cursor/1" and events
            and len(events) == head["through"] == report["through"] == header["count"]
            and template["schema"] in ("local-covered-program/1", "local-covered-program/2", "local-covered-program/3")
            and report["schema"] == template["schema"].replace("-program/", "-program-result/")
            and report["input"] == snapshot_digest({**template, "events": events})
            and report["status"] in ("PENDING", "COMPLETE"))
    times = [stamp(e["visible_ns"] if e["type"] == "BOOK" else e["at_ns"]) for e in events]
    require(times == sorted(times) and times[0] == projection.start
            and times[-1] == report["as_of_ns"] == projection.end)
    identity = projection.account(account["venue"], account["wallet"], header["custody"])
    quote = identifier(account["quote"])
    ledger, portfolio = report["ledger"], report["portfolio"]
    require(ledger["schema"] == "myrmeon-ledger-state/2" and not ledger["suspense"]
            and all(atoms(x["amount"]) == 0 for x in ledger["unallocated"])
            and portfolio["basis"] == "DISPLAYED_BID" and portfolio["currency"] == quote)
    opening, closing = defaultdict(dict), defaultdict(dict)
    funded = defaultdict(int)
    for row in rows(account["allocations"]):
        strategy, asset = identifier(row["strategy"]), identifier(row["asset"])
        amount = atoms(row["amount"])
        require(amount > 0 and asset not in opening[strategy])
        opening[strategy][asset] = amount
        funded[asset] += amount
    require(funded == balances(account["funds"]))
    for line in rows(portfolio["lines"]):
        strategy, asset = identifier(line["strategy"]), identifier(line["asset"])
        require(strategy in opening and asset not in closing[strategy])
        closing[strategy][asset] = atoms(line["economic"])
    current = {}
    for mark in rows(portfolio["marks"]):
        observed, available, age = stamp(mark["observed_ns"]), stamp(mark["visible_ns"]), stamp(mark["max_age_ns"])
        rate = atoms(mark["rate"])
        require(observed <= available <= projection.end <= observed + age and rate > 0 and mark["base"] not in current)
        current[mark["base"]] = rate
        if quote == projection.pricing.currency:
            projection.pricing.add(dict(base=mark["base"], quote=quote, rate=mark["rate"], source=mark["book"],
                observed_ns=mark["observed_ns"], available_ns=mark["visible_ns"], max_age_ns=mark["max_age_ns"]))

    # Cross-check the native economic quantity, independently of its (optional)
    # value. Reserved cash is already owned. Each pending leg occurs exactly once.
    pending, pending_ids, pending_fees = defaultdict(list), set(), defaultdict(int)
    for leg in rows(report["pending"]):
        strategy = leg["strategy"]
        require(strategy in opening and leg["id"] not in pending_ids)
        pending_ids.add(leg["id"])
        pending[strategy].extend(((leg["pay"], -atoms(leg["payable"])),
                                  (leg["receive"], atoms(leg["receivable"]))))
        pending_fees[strategy] += atoms(leg["quote_fee"])
    charges, bases = reported_fees(report, events, quote) if delayed else ({}, {})
    owners, fees = {}, {}
    for row in rows(ledger["strategies"], 64):
        strategy, book = row["strategy"], row["book"]
        require(strategy in opening and strategy not in owners and not book.get("non_quote_fees"))
        economic, debt = {}, {}
        for balance in rows(book["assets"]["balances"], 64):
            asset = identifier(balance["asset"])
            due = atoms(balance.get("settlement_due", "0"))
            require(asset not in economic and due >= 0)
            economic[asset] = atoms(balance["free"]) + atoms(balance["reserved"]) - due
            if due:
                debt[asset] = due
        for asset, amount in pending[strategy]:
            economic[asset] = economic.get(asset, 0) + amount
        require(all(economic.get(a, 0) == closing[strategy].get(a, 0)
                    for a in economic.keys() | closing[strategy].keys()))
        lots = []
        for lot in rows(book["lots"]):
            qty, delivered, entry = atoms(lot["qty"]), atoms(lot["delivered"]), atoms(lot["entry_fee"])
            require(0 < qty <= delivered and entry >= 0)
            # FIFO leaves the rounding remainder on the open quantity.
            if delayed:
                owner, remaining = bases.pop(lot["fill_ref"])
                require(owner == strategy and entry == 0)
            else:
                remaining = entry - entry * (delivered - qty) // delivered
            lots.append(dict(asset=identifier(lot["asset"]), quantity=money(qty),
                             cost=money(atoms(lot["cost"])), entry_fee=money(remaining)))
        # Use only the eligible bid in this native account report. Keep
        # pending receivables separate from quantities already in FIFO lots.
        unrealized = None
        if all(lot["asset"] in current for lot in lots):
            quantities = defaultdict(int)
            for lot in lots:
                quantities[lot["asset"]] += atoms(lot["quantity"])
            unrealized = (sum(q * current[a] // UNIT for a, q in quantities.items())
                          - sum(atoms(lot["cost"]) for lot in lots))
        details = dict(quote=quote, lots=lots, debt=amounts(debt),
            unrealized_before_fees=money(unrealized),
            pending=[dict(asset=a, amount=money(n)) for a, n in pending[strategy]],
            posted_realized=money(atoms(book["realized_pnl"])))
        owners[strategy] = projection.book(identity, strategy, opening[strategy], closing[strategy], details)
        fees[strategy] = atoms(book["fees_paid"]) + pending_fees[strategy]
    require(owners.keys() == opening.keys())

    seen = set()
    for fill in rows(report["fills"]):
        strategy, delivery = fill["strategy"], identifier(fill["delivery"])
        require(delivery not in seen and (fill["venue"], fill["wallet"]) == identity)
        seen.add(delivery)
        owner = owners[strategy]
        if delayed:
            postings = charges.pop(delivery)
            if postings is None:
                projection.books[owner]["issues"].add("MISSING_FEES")
                continue
        else:
            postings = [(stamp(fill["traded_ns"]), atoms(fill["fee"]))]
        for at, amount in postings:
            projection.post(owner, "FEE", quote, amount, at)
            fees[strategy] -= amount
    require(not charges and pending_ids <= seen and not any(fees.values()))


def read(product, row, query, verified):
    """References are indices in the already principal-checked experiment, never arbitrary paths."""
    root = product.data_root / "research-reports"
    if row["status"] != "COMPLETE" or verified(root, row["report"], True) != "VERIFIED":
        raise BridgeError("INVALID_RESEARCH_REFERENCE", "Expected a complete experiment with a verified report")
    remaining = LIMIT
    seen = set()

    def evidence(index, suffix=".json"):
        nonlocal remaining
        require(type(index) is int and 0 <= index < len(row["evidence"]))
        ref = row["evidence"][index]
        if not ref["id"].lower().endswith(suffix) or verified(root, ref) != "VERIFIED":
            raise BridgeError("INVALID_RESEARCH_REFERENCE", "Expected verified portfolio evidence")
        require(ref["sha256"] not in seen)
        seen.add(ref["sha256"])
        with (root / ref["id"]).open("rb") as stream:
            raw = stream.read(remaining + 1)
        remaining -= len(raw)
        require(remaining >= 0 and hashlib.sha256(raw).hexdigest() == ref["sha256"])
        return json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)

    try:
        fields(query, "evidence")
        index = query["evidence"]
        data = evidence(index, ".portfolio.json")
        fields(data, "schema currency", "covered statements marks")
        require(data["schema"] == "myrmeon-portfolio-sources/1")
        result = Projection(data["currency"], utc(row["window"]["start_utc"]), utc(row["window"]["end_utc"]))
        for mark in rows(data.get("marks", [])):
            result.pricing.add(mark)
        for source in rows(data.get("covered", []), 16):
            fields(source, "header head")
            covered(result, evidence(source["header"]), evidence(source["head"]))
        for number in rows(data.get("statements", []), 32):
            result.statement(evidence(number))
        return dict(result.result(), experiment_id=row["experiment_id"], sha256=row["evidence"][index]["sha256"])
    except (ValueError, TypeError, KeyError, IndexError, AttributeError, OSError, OverflowError, RecursionError) as exc:
        raise BridgeError("INVALID_PORTFOLIO_EVIDENCE", "Check source identities, timestamps and posted balances") from exc
