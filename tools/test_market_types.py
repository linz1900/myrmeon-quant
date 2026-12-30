"""Offline fixtures for typed local projections. No native engine or network required."""
from copy import deepcopy
from decimal import localcontext
import json
import unittest

if __package__:
    from .research.myrmeon_market_types import project, schema, verify_mapping
    from .research.myrmeon_source_archive import inspect_table
else:
    from research.myrmeon_market_types import project, schema, verify_mapping
    from research.myrmeon_source_archive import inspect_table


def _base(kind, provider, units, fields, **extra):
    return dict(schema="local-market-map/1", kind=kind, provider=provider, source=provider.lower(),
                venue="us", listing="i17", symbol="AAPL", time_unit="s", units=units, fields=fields, **extra)


def bar(provider="A", volume="SHARES"):
    names = {"A": ["timestamp", "open", "close", "volume"], "B": ["datetime", "o", "c", "v"],
             "C": ["date", "openPrice", "closePrice", "tradingVolume"]}[provider]
    fields = {key: "/" + name for key, name in zip(("event", "open", "close", "volume"), names)}
    mapping = _base("Bar", provider, dict(price="USD", volume=volume), fields,
                    period_ns=1_000_000_000, visible_delay_ns=0)
    return mapping, (",".join(names) + "\n1,40,41,5\n2,41,42,3\n").encode()


def fixtures():
    def case(kind, units, columns, rows, **extra):
        fields = {name: "/" + name for name in ("event", "visible", *columns.split(","))}
        if "levels" in extra:
            fields = {k: fields[k] for k in ("event", "visible", "generation", "sequence")}
        mapping = _base(kind, "A", units, fields, **extra)
        if kind == "FundingRate":
            mapping.update(symbol="BTCUSD", venue="test-perp", listing="perp-1")
        return mapping, ("event,visible," + columns + "\n" + rows).encode()

    quote = "bid_price,bid_size,ask_price,ask_size"
    return {
        "Bar": bar(),
        "Trade": case("Trade", dict(price="USD", size="SHARES"), "trade_id,price,size,side",
                      "1,2,t1,40,2,BUY\n1,3,t2,41,1,UNKNOWN\n"),
        "Quote": case("Quote", dict(price="USD", size="SHARES"), quote, "1,2,39,3,40,2\n2,3,40,3,41,1\n"),
        "BookSnapshot": case("BookSnapshot", dict(price="USD", size="SHARES"), "generation,sequence," + quote,
                             "1,2,1,4,39,3,40,2\n2,3,1,6,40,3,41,1\n",
                             levels=[{name: "/" + name for name in quote.split(",")}]),
        "BookDelta": case("BookDelta", dict(price="USD", size="SHARES"), "generation,sequence,side,price,size",
                          "1,2,1,5,BID,39,0\n1,2,1,6,ASK,41,2\n"),
        "FundingRate": case("FundingRate", dict(rate="FRACTION"), "rate",
                            "1,2,-0.0001\n2,3,0.0002\n", period_ns=28_800_000_000_000),
        "CorporateAction": case("CorporateAction", dict(amount="USD"), "action,amount",
                                "1,2,DIVIDEND,0.5\n2,3,DIVIDEND,0.25\n"),
        "CustomObservation": case("CustomObservation", dict(value="SCORE"), "name,value",
                                  "1,2,sentiment,-0.2\n2,2,sentiment,0.8\n"),
    }


def csv_projection(mapping, raw):
    return project(mapping, inspect_table(raw, format="csv"))


class MarketTypes(unittest.TestCase):
    def test_discovery_examples_are_executable_without_defaults(self):
        catalog = schema()
        self.assertEqual(len(catalog["kinds"]), 8)
        self.assertEqual(set(catalog["kinds"]), set(fixtures()))
        for kind, (spec, raw) in fixtures().items():
            with self.subTest(kind=kind):
                filtered = schema(kind)["kinds"]
                self.assertEqual(list(filtered), [kind])
                self.assertEqual(filtered[kind]["example"], spec)
                table = inspect_table(raw, format="csv")
                original = deepcopy((spec, table))
                checked = verify_mapping(spec, table["fields"])
                result = project(spec, table)
                self.assertEqual(original, (spec, table))
                self.assertEqual(result["targets"], checked["targets"])
                self.assertEqual(set(result["targets"]), set(table["fields"]))
                self.assertEqual(result["unknown_units"], [])
                self.assertEqual(len(result["rows"]), 2)
                for row in result["rows"]:
                    self.assertEqual(row["schema"], catalog["row_schema"])
                    for key in ("kind", "provider", "source", "venue", "listing", "symbol", "units"):
                        self.assertEqual(row[key], spec[key])
                    self.assertLessEqual(row["event_ns"], row["visible_ns"])
                self.assertEqual(result, json.loads(json.dumps(result, allow_nan=False)))
                self.assertEqual(project(spec, table), result)
                with self.assertRaisesRegex(ValueError, "Missing mapped column"):
                    verify_mapping(spec, table["fields"][:-1])
        catalog["kinds"]["Quote"]["example"]["units"]["price"] = "EDIT"
        self.assertEqual(schema("Quote")["kinds"]["Quote"]["example"]["units"]["price"], "USD")
        for kind in ("bar", "Symbol", [], False):
            with self.assertRaisesRegex(ValueError, "Unsupported market kind"):
                schema(kind)

    def test_canonical_identity_cannot_be_omitted_or_shadowed(self):
        mapping, _ = bar()
        mixed = b"timestamp,open,close,volume,Symbol,venue,same\n1,40,41,5,AAPL,us,AAPL\n2,41,42,3,MSFT,other,AAPL\n"
        for data in (mixed, mixed.replace(b"other", b"us"), mixed.replace(b"MSFT", b"AAPL")):
            with self.assertRaisesRegex(ValueError, "identity mismatch"):
                csv_projection(mapping, data)
        mapping["fields"]["symbol"] = "/same"
        with self.assertRaisesRegex(ValueError, "identity mismatch"):
            csv_projection(mapping, mixed)
        good = csv_projection(mapping, mixed.replace(b"other", b"us").replace(b"MSFT", b"AAPL"))
        self.assertEqual(good["targets"]["/Symbol"], "symbol")
        self.assertEqual(good["targets"]["/venue"], "venue")
        mapping["fields"]["close"] = "/Symbol"
        with self.assertRaisesRegex(ValueError, "Identity column repurposed"):
            csv_projection(mapping, mixed)

    def test_three_sources_preserve_economic_distinctions_and_price_only_data(self):
        for provider, volume in (("A", "SHARES"), ("B", "QUOTE"), ("C", "UNKNOWN")):
            spec, raw = bar(provider, volume)
            result = csv_projection(spec, raw)
            self.assertEqual(result["unknown_units"], ["volume"] if volume == "UNKNOWN" else [])
            first = result["rows"][0]
            self.assertEqual([first[k] for k in ("open", "close", "volume")], ["40", "41", "5"])
            self.assertEqual(first["units"], {"price": "USD", "volume": volume})
            self.assertNotIn("high", first)
            self.assertNotIn("low", first)
            self.assertIn("PARTIAL_OHLC", first["quality"])
            self.assertEqual(first["quality"][-1], "MODELED_VISIBILITY")
            self.assertEqual("UNKNOWN_VOLUME_UNIT" in first["quality"], volume == "UNKNOWN")
        del spec["units"]["volume"]
        self.assertEqual(csv_projection(spec, raw), result)
        del spec["fields"]["volume"]
        missing = csv_projection(spec, raw)
        self.assertNotIn("/tradingVolume", missing["targets"])
        self.assertNotIn("volume", missing["rows"][0])
        self.assertEqual(missing["rows"][0]["quality"], ["PARTIAL_OHLC", "NO_VOLUME", "MODELED_VISIBILITY"])

    def test_complete_bar_bounds_clock_columns_and_identity(self):
        spec, _ = bar()
        del spec["visible_delay_ns"]
        spec["fields"].update(high="/h", low="/l", visible="/v", symbol="/symbol")
        header = b"timestamp,v,open,high,close,h,l,volume,symbol\n"
        valid = b"1,2,40,unused,41,42,39,0,AAPL\n"
        row, = csv_projection(spec, header + valid)["rows"]
        self.assertEqual(row["quality"], [])
        self.assertEqual(row["volume"], "0")
        self.assertEqual(row["visible_ns"], 2_000_000_000)
        for key, value in ((b"42", b"39"), (b"39", b"40.5"), (b"AAPL", b"SPY"), (b"1,2,", b"2,1,")):
            with self.assertRaises(ValueError):
                csv_projection(spec, header + valid.replace(key, value))
        del spec["fields"]["low"]
        with self.assertRaises(ValueError):
            csv_projection(spec, header + valid)

    def test_escaped_pointers_nested_arrays_utc_and_decimal_context(self):
        spec, _ = fixtures()["CustomObservation"]
        spec.update(time_unit="utc", fields=dict(event="/a~1b/0", visible="/a~1b/1", name="/~0", value="/v"))
        raw = b'{"a/b":["1970-01-01T00:00:00.000000007Z","1970-01-01T00:00:00.000000008Z"],"~":"x","v":-1.23000001}'
        with localcontext() as context:
            context.prec = 2
            result = project(spec, inspect_table(raw, format="jsonl"))
        row, = result["rows"]
        self.assertEqual((row["event_ns"], row["visible_ns"], row["value"]), (7, 8, "-1.23000001"))
        self.assertEqual(result["targets"]["/a~1b/0"], "event_ns")
        for invalid in (b"1970-02-30T00:00:00Z", b"1970-01-01T24:00:00Z", b"1970-01-01", b"1970-01-01T00:00:00"):
            broken = raw.replace(b"1970-01-01T00:00:00.000000007Z", invalid)
            with self.assertRaises(ValueError):
                project(spec, inspect_table(broken, format="jsonl"))
        for invalid in (b"true", b"null", b"-0.000000001", b"1e999999", b"92233720368.54775808"):
            broken = raw.replace(b"-1.23000001", invalid)
            with self.assertRaises(ValueError):
                project(spec, inspect_table(broken, format="jsonl"))

    def test_invalid_mapping_is_data_only_and_diagnostics_do_not_echo_inputs(self):
        spec, raw = bar()
        secret = "UNTRUSTED_TEXT_93"
        bad = [dict(spec, schema="local-market-map/2"), dict(spec, time_unit=[]), dict(spec, provider="\x00"),
               dict(spec, execute=secret), dict(spec, visible_delay_ns=True), dict(spec, period_ns=-1),
               dict(spec, fields=dict(spec["fields"], open="/close")),
               dict(spec, fields=dict(spec["fields"], volume="/~2")),
               dict(spec, fields=dict(spec["fields"], visible="/visible")),
               dict(spec, units=dict(price="UNKNOWN")), dict(spec, units=dict(price="USD", volume=secret))]
        for changed in bad:
            with self.assertRaises(ValueError) as error:
                csv_projection(changed, raw)
            self.assertNotIn(secret, str(error.exception))
        for invalid in (b"", b"-1", secret.encode(), b"NaN", b"1.000000009", b"9" * 100):
            with self.assertRaises(ValueError) as error:
                csv_projection(spec, raw.replace(b",40,", b"," + invalid + b","))
            self.assertNotIn(secret, str(error.exception))
        for key in ("fields", "source", "units", "period_ns", "visible_delay_ns"):
            with self.assertRaises(ValueError):
                csv_projection({k: v for k, v in spec.items() if k != key}, raw)

    def test_order_continuity_and_visibility(self):
        for kind, old, new in [
            ("Trade", b"t2", b"t1"), ("Trade", b"1,3,t2", b"1,1,t2"),
            ("Quote", b"40,3,41", b"41,3,41"), ("Quote", b"2,3,40", b"1,3,40"),
            ("BookSnapshot", b"1,6,", b"1,4,"), ("BookDelta", b"1,6,", b"1,7,"),
            ("BookDelta", b"1,6,", b"2,6,"), ("BookDelta", b"ASK", b"BUY"),
            ("FundingRate", b"2,3,", b"1,3,"), ("CorporateAction", b"DIVIDEND", b"SPLIT"),
            ("CustomObservation", b"sentiment,0", b"news,0"),
        ]:
            with self.subTest(kind=kind, old=old):
                spec, raw = fixtures()[kind]
                with self.assertRaises(ValueError):
                    csv_projection(spec, raw.replace(old, new))
        spec, raw = bar()
        for changed in (dict(spec, period_ns=1_000_000_001), dict(spec, visible_delay_ns=(1 << 63)-1)):
            with self.assertRaises(ValueError):
                csv_projection(changed, raw)
        for unit, ns in [("ns", 1), ("us", 1000), ("ms", 1000000), ("s", 1000000000)]:
            first = csv_projection(dict(spec, period_ns=ns, time_unit=unit), raw)["rows"][0]
            self.assertEqual(first["event_ns"], ns)

    def test_missing_and_mixed_type_fields_across_rows_never_yield_partial_results(self):
        spec, _ = fixtures()["CustomObservation"]
        first = b'{"event":1,"visible":1,"name":"x","value":0}\n'
        for extra in (b"", b',"value":null', b',"value":{"nested":2}', b',"value":[]'):
            second = b'{"event":2,"visible":2,"name":"x"' + extra + b'}'
            table = inspect_table(first + second, format="jsonl")
            verify_mapping(spec, table["fields"])
            with self.assertRaises(ValueError):
                project(spec, table)
        with self.assertRaisesRegex(ValueError, "Expected data rows"):
            csv_projection(spec, b"event,visible,name,value\n")

    def test_multi_level_snapshot_and_split(self):
        spec, raw = fixtures()["BookSnapshot"]
        spec["levels"].append({k: v + "2" for k, v in spec["levels"][0].items()})
        head, first, _ = raw.splitlines()
        data = head + b",bid_price2,bid_size2,ask_price2,ask_size2\n" + first + b",38,1,41,3\n"
        self.assertEqual(len(csv_projection(spec, data)["rows"][0]["levels"]), 2)
        with self.assertRaises(ValueError):
            csv_projection(spec, data.replace(b"38,1", b"39,1"))
        spec, raw = fixtures()["CorporateAction"]
        spec.update(units=dict(ratio="NEW_PER_OLD"))
        del spec["fields"]["amount"]
        spec["fields"]["ratio"] = "/ratio"
        split = raw.replace(b"amount", b"ratio").replace(b"DIVIDEND", b"SPLIT")
        self.assertEqual(csv_projection(spec, split)["rows"][0]["ratio"], "0.5")


if __name__ == "__main__":
    unittest.main()
