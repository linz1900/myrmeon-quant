"""Source inspection, native validation and explicit local research registration."""
from __future__ import annotations
from contextlib import closing, contextmanager
from itertools import islice
import hashlib
import re
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryFile

if __package__:
    from . import myrmeon_market_types as types
    from .myrmeon_data_catalog import (active_receipt, check_active_revisions, csv_pages, register_receipt,
                                        verify_archived_inputs)
    from .myrmeon_source_archive import (archive_bytes, archive_stream, inspect_table, open_object,
                                          read_bytes, verify_object)
else:
    import myrmeon_market_types as types
    from myrmeon_data_catalog import (active_receipt, check_active_revisions, csv_pages, register_receipt,
                                       verify_archived_inputs)
    from myrmeon_source_archive import (archive_bytes, archive_stream, inspect_table, open_object,
                                          read_bytes, verify_object)


class DatasetError(ValueError):
    """Only fixed, non-source diagnostics cross the public interface."""


def _encode(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode()


def _digest(data):
    return hashlib.sha256(data).hexdigest()


def _unique(pairs):
    if len(dict(pairs)) != len(pairs):
        raise DatasetError("Duplicate mapping key")
    return dict(pairs)


def _invalid_number(_):
    raise DatasetError("Invalid mapping number")


def _mapping(text):
    if type(text) is not str or len(text.encode()) > 65536:
        raise DatasetError("Expected a bounded JSON mapping")
    try:
        spec = json.loads(text, object_pairs_hook=_unique, parse_constant=_invalid_number)
    except (json.JSONDecodeError, RecursionError):
        raise DatasetError("Invalid mapping JSON") from None
    if type(spec) is not dict:
        raise DatasetError("Expected a mapping object")
    return spec


def _native(program_root, rows):
    exe = Path(program_root).resolve() / "bin" / "myrmeon-replay.exe"
    if not exe.is_file() or exe.resolve(strict=True) != exe:
        raise DatasetError("Local Replay unavailable")
    table = _encode(dict(schema="local-market-table/1", rows=rows))
    if len(table) > 8 << 20:
        raise DatasetError("Normalized table exceeds 8 MiB")
    pin = _digest(table)
    p = subprocess.run([exe, "--validate-local-table", pin], input=table, capture_output=True,
                       timeout=30, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    if p.returncode or p.stderr or len(p.stdout) > 32768:
        raise DatasetError("Native validation rejected the table")
    report = json.loads(p.stdout)
    if (report["schema"] != "local-market-quality/1" or report["input_sha256"] != pin
            or report["kind"] != rows[0]["kind"] or report["count"] != len(rows)
            or report["units"] != rows[0]["units"] or report["first_ns"] != str(rows[0]["event_ns"])
            or report["last_ns"] != str(rows[-1]["event_ns"])
            or report["first_visible_ns"] != str(rows[0]["visible_ns"])
            or report["last_visible_ns"] != str(rows[-1]["visible_ns"])
            or report["quality"] != sorted({q for row in rows for q in row["quality"]})):
        raise DatasetError("Native report differs from the selected data")
    return report, _digest(exe.read_bytes())


def _capabilities(doc):
    quality = doc.get("quality")
    reasons = []
    operations = ["FIELD_RESEARCH"] if doc["status"] in ("NORMALIZED", "RAW_ONLY") else []
    if quality:
        kind = quality["kind"]
        operations.append("TYPED_RESEARCH")
        if kind == "Bar":
            operations.append("CLOSE_SERIES")
            if "PARTIAL_OHLC" not in quality["quality"]:
                operations.append("OHLC")
            unit = quality["units"].get("volume")
            if unit and unit != "UNKNOWN":
                operations.append("VOLUME_" + unit)
            elif unit:
                reasons.append("UNKNOWN_VOLUME_UNIT")
            else:
                reasons.append("NO_VOLUME")
        elif kind == "BookDelta":
            reasons.append("SNAPSHOT_AND_SEQUENCE_REQUIRED")
        elif kind in ("BookSnapshot", "Quote"):
            operations.append("SPREAD")
            reasons.append("INSTRUMENT_AND_SIMULATION_PROFILE_REQUIRED")
        elif kind in ("FundingRate", "CorporateAction"):
            reasons.append("RESEARCH_ONLY_NO_LEDGER_EFFECT")
    else:
        reasons.append("NATIVE_VALIDATION_REQUIRED")
    return dict(status=doc["status"], kind=quality["kind"] if quality else None,
                available=operations, reasons=reasons, quality=quality,
                unknown_units=doc.get("unknown_units", []), execution_granted=False)


def _sample(table, offset, limit):
    if type(offset) is not int or type(limit) is not int or not (0 <= offset <= 65536 and 1 <= limit <= 50):
        raise DatasetError("Invalid field page")
    paths = table["fields"]
    return dict(rows=table["count"] if "count" in table else len(table["rows"]), field_count=len(paths),
                fields=[dict(field=path, **table["counts"][path]) for path in paths[offset:offset+limit]],
                next_offset=offset+limit if offset+limit < len(paths) else None)


def request(root: Path, program_root: Path, tool: str, args: dict, before_register=None):
    """Inspect inline samples without storing them. Register only previously retained local data."""
    if tool == "get_market_data_schema":
        return types.schema(args.get("kind"))
    if tool == "inspect_data_sample" and "sample" in args:
        if "receipt_sha256" in args or "format" not in args:
            raise DatasetError("Choose a sample with format or one retained receipt")
        table = inspect_table(args["sample"].encode(), format=args["format"])
        return _sample(table, args.get("offset", 0), args.get("limit", 20))
    if "receipt_sha256" not in args or "format" in args:
        raise DatasetError("Expected a retained receipt")
    key = args["receipt_sha256"]
    if tool == "read_dataset_rows":
        cut = args.get("as_of_ns")
        if type(cut) is not str or not re.fullmatch(r"0|[1-9][0-9]{0,18}", cut):
            raise DatasetError("Expected a nanosecond cutoff")
        return read_dataset_rows(root, key, as_of_ns=int(cut), offset=args.get("offset", 0),
                                 limit=args.get("limit", 10))
    revision, source = active_receipt(root, key)
    if tool == "get_dataset_capabilities":
        verify_archived_inputs(root, source)
        report = dict(receipt_sha256=key, **_capabilities(source))
        if report["kind"] == "BookSnapshot" and not report["quality"]["quality"]:
            report["profile_check"] = dict(schema="dataset-market/1", revision=revision,
                                           scope="LOCAL_OPERATOR", ready=False)
        return report
    if source["status"] not in ("RAW_ONLY", "NORMALIZED"):
        raise DatasetError("Source is unavailable for mapping")
    if "csv_index" in source:
        if tool in ("inspect_data_sample", "validate_data_mapping"):
            verify_object(root, source["raw_sha256"])
        table = source
    else:
        raw = read_bytes(root, source["raw_sha256"])
        table = inspect_table(raw, format=source["format"])
        if table["counts"] != source["counts"]:
            raise DatasetError("Stored fields differ from the current table")
    if tool == "inspect_data_sample":
        return _sample(table, args.get("offset", 0), args.get("limit", 20))
    if tool not in ("validate_data_mapping", "validate_market_data", "register_dataset"):
        raise DatasetError("Unknown dataset operation")
    mapping = _mapping(args["mapping_json"])
    for k, v in dict(provider=source["provider"], symbol=source["symbol"], **source["route"]).items():
        if v is not None and mapping.get(k) != v:
            raise DatasetError("Mapping identity differs from the retained source")
    try:
        checked = types.verify_mapping(mapping, table["fields"])
    except types.MappingError as exc:
        raise DatasetError(str(exc)) from exc
    if "csv_index" in source and checked["kind"] != "Bar":
        raise DatasetError("Expected a Bar mapping")
    targets = checked["targets"]
    unmatched = sorted(set(table["fields"]) - set(targets))
    if tool == "validate_data_mapping":
        return dict(targets=targets, unknown_units=checked["unknown_units"], retained_only_count=len(unmatched))
    try:
        if "csv_index" in source:
            return _bar_request(root, program_root, tool, args, before_register, revision, source, checked)
        result = types.project(mapping, table)
    except types.MappingError as exc:
        raise DatasetError(str(exc)) from exc
    rows = result["rows"]
    if not rows or len(rows) != len(table["rows"]) or result["targets"] != targets:
        raise DatasetError("Incomplete conversion")
    quality, replay = _native(program_root, rows)
    spec_bytes, normalized = args["mapping_json"].encode(), _encode(rows)
    receipt = dict(schema="local-dataset/1", status="NORMALIZED", raw_sha256=source["raw_sha256"],
                   provider=source["provider"], symbol=source["symbol"], parent=key, parent_revision=revision,
                   route={k:mapping[k] for k in ("source", "venue", "listing")}, format=source["format"],
                   count=len(rows), quality=quality, first_ns=quality["first_ns"], last_ns=quality["last_ns"],
                   fields=table["fields"], targets=targets, counts=table["counts"], retained_only=unmatched,
                   mapping_sha256=_digest(spec_bytes), rows_sha256=_digest(normalized), replay_sha256=replay,
                   unknown_units=result["unknown_units"])
    return _publish(root, tool, args, before_register, receipt, normalized)


def _publish(root, tool, args, before_register, receipt, normalized):
    pin = _digest(_encode(receipt))
    reply = dict(validation_sha256=pin, retained_only_count=len(receipt["retained_only"]), **_capabilities(receipt))
    if tool == "register_dataset":
        if args.get("expected_validation_sha256") != pin:
            raise DatasetError("Validation is stale. Validate the complete source again")
        if before_register is not None and not before_register():
            raise DatasetError("Research access is required")
        archive_bytes(root, args["mapping_json"].encode())
        if "rows_index" in receipt:
            archive_stream(root, normalized, receipt["rows_sha256"])
        else:
            archive_bytes(root, normalized)
        saved = register_receipt(root, receipt, before_commit=before_register)
        if saved != pin:
            raise DatasetError("Unexpected registration digest")
        active_receipt(root, saved)
        reply["receipt_sha256"] = saved
    return reply


def retain_bar_csv(root: Path, stream, *, expected_raw_sha256: str, provider: str, source: str,
                   symbol: str, venue=None, listing=None):
    """Catalog one licensed Bar source. No chunk or partially indexed file is discoverable."""
    for name in (provider, source, symbol, *(v for v in (venue, listing) if v is not None)):
        if type(name) is not str or not 0 < len(name.encode()) <= 128:
            raise DatasetError("Invalid source identity")
    raw_id = archive_stream(root, stream, expected_raw_sha256)
    receipt = dict(schema="local-bar-csv/1", raw_sha256=raw_id, format="csv", provider=provider,
                   symbol=symbol, route=dict(source=source, venue=venue, listing=listing))
    pages, counts, raw = [], {}, hashlib.sha256()
    total = 0
    with open_object(root, raw_id) as original:
        for block, size, header_length in _csv_batches(original, raw, 4095):
            table = inspect_table(block, format="csv")
            if len(table["rows"]) != size:
                raise DatasetError("CSV record count differs")
            if not pages:
                position = header_length
                fields = table["fields"]
                counts = {k:dict.fromkeys(v, 0) for k,v in table["counts"].items()}
            if table["fields"] != fields:
                raise DatasetError("CSV fields changed")
            for key, stat in table["counts"].items():
                for metric, value in stat.items():
                    counts[key][metric] += value
            length = len(block) - header_length
            pages.append(dict(start=total, count=size, position=position, length=length, sha256=_digest(block)))
            total += size
            position += length
        if not total or raw.hexdigest() != raw_id or original.tell() != position:
            raise DatasetError("Empty or changed Bar source")
    receipt.update(status="RAW_ONLY", count=total, fields=fields, counts=counts,
                   csv_index=dict(bytes=position, header_bytes=header_length, pages=pages))
    return dict(receipt=receipt, receipt_sha256=register_receipt(root, receipt))


def _bar_request(root, program_root, tool, args, before_register, revision, source, checked):
    with open_object(root, source["raw_sha256"]) as original, project_bar_csv(
            program_root, original, args["mapping_json"], source["raw_sha256"]) as (proof, stream):
        if proof["count"] != source["count"] or proof["targets"] != checked["targets"]:
            raise DatasetError("Incomplete Bar conversion")
        mapping = _mapping(args["mapping_json"])
        quality = {name:proof[name] for name in ("count", "kind", "units", "quality")}
        quality.update({k:str(proof[k]) for k in ("first_ns", "last_ns", "first_visible_ns", "last_visible_ns")})
        receipt = dict(schema="local-bar-dataset/1", status="NORMALIZED", format="csv",
                       provider=source["provider"], symbol=source["symbol"], parent=args["receipt_sha256"],
                       parent_revision=revision, route={k:mapping[k] for k in ("source", "venue", "listing")},
                       quality=quality, first_ns=quality["first_ns"], last_ns=quality["last_ns"],
                       fields=source["fields"], counts=source["counts"], csv_index=source["csv_index"],
                       unknown_units=checked["unknown_units"])
        receipt.update({k:proof[k] for k in ("count", "targets", "retained_only", "raw_sha256",
                                            "mapping_sha256", "rows_sha256", "replay_sha256", "rows_index")})
        if active_receipt(root, args["receipt_sha256"])[0] != revision:
            raise DatasetError("Source changed during validation")
        return _publish(root, tool, args, before_register, receipt, stream)


def _csv_batches(source, digest, batch_rows):
    """Repeat the exact header. Keep quoted LF and CRLF inside their original records."""
    limit = 4 << 20

    def record(cap):
        value = bytearray()
        quoted = False
        while True:
            line = source.readline(cap - len(value) + 1)
            if not line:
                if value:
                    raise DatasetError("Incomplete CSV record")
                return None
            if len(value) + len(line) > cap:
                raise DatasetError("CSV record exceeds batch limit")
            digest.update(line)
            value.extend(line)
            # Complete CSV fields contain pairs of delimiters and escaped quotes.
            # inspect_table still checks the actual grammar and column widths.
            if line.count(b'"') % 2:
                quoted = not quoted
            if not quoted:
                return bytes(value)

    header = record(limit)
    if not header:
        raise DatasetError("Missing CSV header")
    chunk = bytearray(header)
    count = 0
    while (row := record(limit - len(header))) is not None:
        if count == batch_rows or len(chunk) + len(row) > limit:
            yield bytes(chunk), count, len(header)
            chunk = bytearray(header)
            count = 0
        chunk.extend(row)
        count += 1
    if count:
        yield bytes(chunk), count, len(header)


@contextmanager
def project_bar_csv(program_root: Path, source, mapping_json: str, expected_raw_sha256: str, *, batch_rows=4095):
    """Validate a complete local Bar CSV into a temporary JSON Lines research stream.

    The caller retains the original and provides its expected digest. Nothing is
    registered. Open the binary input at its start and use a private temp folder.
    The rows become readable only after the last batch and source digest agree.
    """
    if type(batch_rows) is not int or not 1 <= batch_rows <= 4095:
        raise DatasetError("Invalid batch size")
    spec = _mapping(mapping_json)
    if spec.get("kind") != "Bar":
        raise DatasetError("Expected a Bar mapping")
    raw, output = hashlib.sha256(), hashlib.sha256()
    count = batches = 0
    prior = engine = first = None
    pages = []
    with TemporaryFile(mode="w+b") as stream:
        for block, size, _ in _csv_batches(source, raw, batch_rows):
            table = inspect_table(block, format="csv")
            result = types.project(spec, table)
            rows = result["rows"]
            if len(rows) != size:
                raise DatasetError("CSV record count differs")
            # Include the preceding bar in native validation only. This covers
            # duplicate periods, overlaps and visible time across boundaries.
            quality, replay = _native(program_root, [prior, *rows] if prior else rows)
            if first is None:
                first, engine = rows[0], replay
                flags = quality["quality"]
                targets = result["targets"]
                retained = sorted(set(table["fields"]) - set(targets))
            elif replay != engine or quality["quality"] != flags or result["targets"] != targets:
                raise DatasetError("Validator or projection changed during conversion")
            prior = rows[-1]
            encoded = b"".join(_encode(row) + b"\n" for row in rows)
            output.update(encoded)
            pages.append(dict(start=count, count=size, position=stream.tell(), length=len(encoded),
                              first_visible_ns=rows[0]["visible_ns"], last_visible_ns=prior["visible_ns"],
                              sha256=_digest(encoded)))
            stream.write(encoded)
            count += size
            batches += 1
        if not count or raw.hexdigest() != expected_raw_sha256:
            raise DatasetError("Empty or changed Bar source")
        summary = dict(kind="Bar", count=count, batches=batches, raw_sha256=raw.hexdigest(),
                       rows_index=dict(bytes=stream.tell(), pages=pages),
                       rows_sha256=output.hexdigest(), mapping_sha256=_digest(mapping_json.encode()),
                       replay_sha256=engine, targets=targets, retained_only=retained, quality=flags,
                       units=first["units"], first_ns=first["event_ns"], last_ns=prior["event_ns"],
                       first_visible_ns=first["visible_ns"], last_visible_ns=prior["visible_ns"],
                       execution_granted=False)
        stream.seek(0)
        yield summary, stream


def _visible(root, receipt, cut, offset):
    if type(cut) is not int or not 0 <= cut < 2**63:
        raise DatasetError("Expected a nanosecond cutoff")
    if receipt["schema"] == "local-dataset/1":
        rows = json.loads(read_bytes(root, receipt["rows_sha256"]))
        for row in rows[offset:]:
            if row["visible_ns"] > cut:
                break
            yield row
        return
    if receipt["schema"] != "local-bar-dataset/1":
        raise DatasetError("Expected a validated research dataset")
    index = receipt["rows_index"]
    with open_object(root, receipt["rows_sha256"]) as stream:
        if stream.seek(0, 2) != index["bytes"]:
            raise DatasetError("Projected file length changed")
        for page in index["pages"]:
            start = page["start"]
            if start + page["count"] <= offset:
                continue
            if page["first_visible_ns"] > cut:
                break
            stream.seek(page["position"])
            raw = stream.read(page["length"])
            if _digest(raw) != page["sha256"]:
                raise DatasetError("Projected page changed")
            lines = raw.splitlines()
            if len(lines) != page["count"]:
                raise DatasetError("Projected page row count changed")
            for line in lines[max(0, offset-start):]:
                row = json.loads(line)
                if row["visible_ns"] > cut:
                    return
                yield row


def read_dataset_rows(root: Path, receipt_sha256: str, *, as_of_ns: int, offset=0, limit=10):
    """Return a page of typed observations without exposing a later row or its existence."""
    if type(offset) is not int or not 0 <= offset < 2**53 or type(limit) is not int or not 1 <= limit <= 50:
        raise DatasetError("Invalid dataset page")
    revision, receipt = active_receipt(root, receipt_sha256)
    if receipt["schema"] == "local-bar-dataset/1":
        verify_object(root, receipt["mapping_sha256"])
        # Check the source slices backing the result and its one-row lookahead.
        for _ in csv_pages(root, receipt, offset, limit + 1):
            pass
    elif receipt["schema"] == "local-dataset/1":
        verify_object(root, receipt["raw_sha256"])
        verify_object(root, receipt["mapping_sha256"])
    with closing(_visible(root, receipt, as_of_ns, offset)) as rows:
        page = list(islice(rows, limit+1))
    if active_receipt(root, receipt_sha256)[0] != revision:
        raise DatasetError("Dataset visibility changed")
    return dict(receipt_sha256=receipt_sha256, rows=page[:limit],
                next_offset=offset+limit if len(page) > limit else None)


def iter_visible_rows(root: Path, receipt_sha256: str, *, as_of_ns: int):
    """Stream a pinned dataset for local research. Check all objects before the first observation."""
    revision, receipt = active_receipt(root, receipt_sha256)
    verify_archived_inputs(root, receipt)
    if active_receipt(root, receipt_sha256)[0] != revision:
        raise DatasetError("Dataset visibility changed")
    yield from _visible(root, receipt, as_of_ns, 0)


def visible_rows(root: Path, receipt_sha256: str, *, as_of_ns: int):
    """Materialize a small study. For large studies use iter_visible_rows or read_dataset_rows."""
    return list(iter_visible_rows(root, receipt_sha256, as_of_ns=as_of_ns))


def _book_rows(ref, receipt, rows):
    """Translate full snapshots only. Keep occurrence IDs independent of any later observations."""
    route = receipt["route"]
    venue, listing, alias = (route[k] for k in ("venue", "listing", "source"))
    cash = ref["schema"] == "local-depth-inspection/1"
    if cash:
        binding = ref["binding"]
        selected = [item for item in ref["listings"]
                    if (item["venue"], item["listing"]) == (venue, listing)]
        if (not selected or (binding["venue"], binding["instrument"], binding["alias"])
                != (venue, listing, alias)):
            raise DatasetError("Depth binding differs from the dataset")
        terms = selected[0]
        symbol = terms["native"]
        size = "BASE"
        if any(item["model"] != "cash-spot/1" or item["product"] != "SPOT"
               or (item["native"], item["base"], item["quote"]) != (symbol, terms["base"], terms["quote"])
               for item in selected):
            raise DatasetError("Ambiguous spot definition")
    elif ref["schema"] == "local-session-inspection/1":
        terms = ref["terms"]
        if (terms["venue"], terms["listing"], ref["source"]["alias"]) != (venue, listing, alias):
            raise DatasetError("Session binding differs from the dataset")
        symbol = terms["base"]
        size = {"cash-security/1": "SHARES", "cash-fx/1": "BASE"}[terms["model"]]
    else:
        raise DatasetError("Unsupported market profile")
    units = dict(price=terms["quote"], size=size)
    if receipt["symbol"] != symbol or receipt["quality"]["units"] != units:
        raise DatasetError("Instrument or units differ from the dataset")
    result = []
    prior = None
    for row in rows:
        seq, gen = row["sequence"], row["generation"]
        if prior is not None and (gen, seq) != (prior[0], prior[1] + 1):
            raise DatasetError("Discontinuous snapshot sequence")
        prior = gen, seq
        event, visible = row["event_ns"], row["visible_ns"]
        book = dict(venue=venue, alias=alias, occurrence=f"snapshot-{gen}-{seq}")
        for side in ("bid", "ask"):
            book[side + "s"] = [dict(price=level[side + "_price"], qty=level[side + "_size"])
                                 for level in row["levels"]]
        if cash:
            book.update(schema="local-depth/1", product="SPOT", native=symbol, source_sequence=seq,
                        source_generation=gen, occurred_at_ns=event, received_at_ns=visible,
                        available_at_ns=visible)
        else:
            book.update(listing=listing, generation=gen, sequence=seq, occurred_ns=event,
                        received_ns=visible, visible_ns=visible)
        result.append(book)
    if not result:
        raise DatasetError("No visible snapshots")
    return result


def _dataset_catalog(root, program_root, profile):
    if (profile.keys() != {"schema", "receipt_sha256", "revision", "receive_clock", "market"}
            or profile["schema"] != "dataset-market/1" or profile["receive_clock"] != "VISIBLE_UPPER_BOUND"
            or type(profile["revision"]) is not int):
        raise DatasetError("Expected a versioned dataset market profile")
    key = profile["receipt_sha256"]
    revision, receipt = active_receipt(root, key)
    entry = profile["market"]
    ref = entry["reference"]
    if (revision != profile["revision"] or receipt["schema"] != "local-dataset/1"
            or receipt["status"] != "NORMALIZED" or receipt["quality"]["kind"] != "BookSnapshot"
            or receipt["quality"]["quality"] or receipt["unknown_units"]
            or entry["provider"] != receipt["provider"] or "rows" in ref):
        raise DatasetError("Expected an active snapshot dataset and matching provider without inline rows")
    # Re-project the retained bytes. A registered row digest alone cannot establish the mapping.
    raw = read_bytes(root, receipt["raw_sha256"])
    mapping = _mapping(read_bytes(root, receipt["mapping_sha256"]).decode())
    table = inspect_table(raw, format=receipt["format"])
    projected = types.project(mapping, table)["rows"]
    identity = dict(provider=receipt["provider"], symbol=receipt["symbol"], **receipt["route"])
    if (mapping["kind"] != "BookSnapshot" or any(mapping[k] != v for k, v in identity.items())
            or "visible_delay_ns" in mapping or len(projected) != receipt["count"]
            or _encode(projected) != read_bytes(root, receipt["rows_sha256"])):
        raise DatasetError("Source, mapping or snapshot history changed")
    quality, binary = _native(program_root, projected)
    if (binary != receipt["replay_sha256"] or _encode(quality) != _encode(receipt["quality"])
            or quality["units"] != mapping["units"]):
        raise DatasetError("Replay or snapshot quality differs from registration")
    cut = ref["as_of_ns"]
    if type(cut) is not int or not 0 <= cut < 2**63:
        raise DatasetError("Expected a nanosecond cutoff")
    ref["rows"] = _book_rows(ref, receipt, (r for r in projected if r["visible_ns"] <= cut))
    return _encode(dict(schema="local-market-catalog/2", markets=[entry])), receipt


def _dataset_market(root, program_root, profile, paper, expected, operation, *, delivery=None):
    if __package__:
        from . import myrmeon_markets as markets
    else:
        import myrmeon_markets as markets
    try:
        encoded = _encode(profile)
        if len(encoded) > markets._LIMIT or type(paper) is not bool:
            raise DatasetError("Invalid dataset market settings")
        frozen = json.loads(encoded, object_pairs_hook=_unique)
        exe = Path(program_root).resolve() / "bin" / "myrmeon-replay.exe"
        markets._regular(exe, markets._UNAVAILABLE)
        catalog, receipt = _dataset_catalog(root, program_root, frozen)
        key = frozen["receipt_sha256"]
        binary = receipt["replay_sha256"]

        def check_revision():
            if active_receipt(root, key)[0] != frozen["revision"]:
                raise DatasetError("Dataset revision changed")

        check_revision()
        report = markets._run_catalog(program_root, catalog, paper, None, ())
        native = report["capabilities_sha256"]
        binding = _digest(_encode(dict(profile_sha256=_digest(encoded), capabilities_sha256=native,
                                       replay_sha256=binary)))
        if operation is None:
            result = dict(report, binding_sha256=binding)
        else:
            if expected != binding:
                raise DatasetError("Dataset market selection changed")
            market, = report["markets"]
            if not market["operations"][operation]["ready"]:
                raise DatasetError("Selected operation is unavailable")
            check_revision()
            options = {} if delivery is None else {"delivery": delivery}
            result = markets._run_catalog(program_root, catalog, paper, native, (market["id"], operation),
                                          **options)
        verify_archived_inputs(root, receipt)
        if _digest(exe.read_bytes()) != binary:
            raise DatasetError("Replay changed")
        check_revision()
        return result
    except (DatasetError, markets.MarketError):
        raise
    except (OSError, KeyError, TypeError, AttributeError, ValueError, OverflowError, RecursionError):
        raise DatasetError("Dataset market validation failed") from None


def dataset_market_capabilities(root: Path, program_root: Path, *, profile: dict, paper: bool) -> dict:
    """Inspect one operator-selected registration. Only the host supplies paths and effective PAPER scope."""
    return _dataset_market(root, program_root, profile, paper, None, None)


def run_dataset_market(root: Path, program_root: Path, *, profile: dict, paper: bool,
                       expected_sha256: str, operation: str) -> dict:
    """Run the local operator's pinned native strategy or observation, without staging another tape."""
    if type(expected_sha256) is not str or operation not in ("OBSERVE", "BACKTEST", "PAPER"):
        raise DatasetError("Expected a pinned local operation")
    return _dataset_market(root, program_root, profile, paper, expected_sha256, operation)


def dataset_result_sha256(result: dict) -> str:
    """Digest the canonical native result. Store this alongside the original selection and clock history."""
    return _digest(_encode(result))


def settle_dataset_market(root: Path, program_root: Path, *, profile: dict, paper: bool,
                          expected_sha256: str, operation: str, prior_sha256: str,
                          at_ns: int, prior_clocks_ns=()) -> dict:
    """Recover a dated simulation and advance only delivery. The original observation cut stays fixed."""
    if (type(expected_sha256) is not str or operation not in ("BACKTEST", "PAPER")
            or type(prior_sha256) is not str or not re.fullmatch("[0-9a-f]{64}", prior_sha256)
            or type(prior_clocks_ns) not in (tuple, list) or len(prior_clocks_ns) > 1023):
        raise DatasetError("Expected a pinned dated simulation")
    clocks = (*prior_clocks_ns, at_ns)
    if any(type(n) is not int or not 0 <= n < 2**63 for n in clocks):
        raise DatasetError("Invalid delivery clock")
    return _dataset_market(root, program_root, profile, paper, expected_sha256, operation,
                           delivery=(prior_sha256, clocks))


def _portfolio(root, program_root, profile, paper, operation, action, expected=None):
    if __package__:
        from . import myrmeon_markets as markets
    else:
        import myrmeon_markets as markets
    try:
        encoded = _encode(profile)
        if (len(encoded) > markets._LIMIT or type(paper) is not bool
                or operation not in ("BACKTEST", "PAPER")):
            raise DatasetError("Invalid local portfolio settings")
        frozen = json.loads(encoded, object_pairs_hook=_unique)
        if (frozen.keys() != {"schema", "members", "tie_order", "clocks_ns"}
                or frozen["schema"] != "dataset-portfolio/1" or frozen["tie_order"] != "VISIBLE_THEN_MEMBER"
                or type(frozen["members"]) is not list or not 2 <= len(frozen["members"]) <= 32):
            raise DatasetError("Expected an ordered portfolio of registered market profiles")
        clocks = frozen["clocks_ns"]
        if (type(clocks) is not list or len(clocks) > 1024
                or any(type(ns) is not int or not 0 <= ns < 2**63 for ns in clocks)):
            raise DatasetError("Invalid portfolio clocks")
        exe = Path(program_root).resolve() / "bin" / "myrmeon-replay.exe"
        markets._regular(exe, markets._UNAVAILABLE)
        binary = _digest(exe.read_bytes())
        entries, receipts = [], {}
        envelope = len(_encode(dict(schema="local-market-catalog/2", markets=[])))
        total = envelope
        for member in frozen["members"]:
            key = member["receipt_sha256"]
            if key in receipts:
                raise DatasetError("Duplicate portfolio dataset")
            data, receipt = _dataset_catalog(root, program_root, member)
            total += len(data) - envelope + int(bool(entries))
            if total > markets._LIMIT or receipt["replay_sha256"] != binary:
                raise DatasetError("Portfolio too large or Replay changed")
            receipts[key] = (member["revision"], receipt)
            entries.append(member["market"])
        data = _encode(dict(schema="local-market-catalog/2", markets=entries))

        def verify():
            for _, receipt in receipts.values():
                verify_archived_inputs(root, receipt)
            if _digest(exe.read_bytes()) != binary:
                raise DatasetError("Replay changed")
            check_active_revisions(root, {key: revision for key, (revision, _) in receipts.items()})

        verify()
        cap = markets._run_catalog(program_root, data, paper, None, ())
        if not all(row["operations"][operation]["ready"] for row in cap["markets"]):
            raise DatasetError("Portfolio member is unavailable")
        native = cap["capabilities_sha256"]
        args = [exe, "--prepare-local-portfolio", _digest(data), cap["scope"], native,
                operation, frozen["tie_order"], *map(str, clocks)]
        prepared = subprocess.run(args, input=data, capture_output=True, timeout=30,
                                  creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if prepared.returncode or prepared.stderr or len(prepared.stdout) > markets._LIMIT + 2:
            raise DatasetError("Incompatible shared portfolio")
        program = json.loads(prepared.stdout, object_pairs_hook=_unique)
        raw = _encode(program)
        if (raw != prepared.stdout.rstrip(b"\r\n") or program["schema"] != "local-covered-program/2"
                or program["account"]["mode"] != operation):
            raise DatasetError("Invalid portfolio program")
        program_pin = _digest(raw)
        binding = _digest(_encode(dict(profile_sha256=_digest(encoded), capabilities_sha256=native,
                                       program_sha256=program_pin, replay_sha256=binary)))
        if action == "inspect":
            result = dict(cap, operation=operation, binding_sha256=binding, program_sha256=program_pin)
        elif type(expected) is not str or expected != binding:
            raise DatasetError("Portfolio selection changed")
        elif action == "prepare":
            result = program
        elif action == "run":
            verify()
            proc = subprocess.run([exe, "--simulate-local-depth", program_pin], input=raw,
                                  capture_output=True, timeout=30,
                                  creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            if proc.returncode or proc.stderr or len(proc.stdout) > (16 << 20) + 2:
                raise DatasetError("Portfolio simulation failed")
            result = json.loads(proc.stdout, object_pairs_hook=_unique)
            if (result["schema"] != "local-covered-program-result/2" or result["input"] != program_pin
                    or result["through"] != len(program["events"]) or result["status"] not in ("PENDING", "COMPLETE")):
                raise DatasetError("Invalid portfolio result")
        else:
            raise DatasetError("Unknown portfolio action")
        verify()
        return result
    except (DatasetError, markets.MarketError):
        raise
    except (OSError, KeyError, TypeError, AttributeError, ValueError, OverflowError, RecursionError,
            subprocess.SubprocessError):
        raise DatasetError("Dataset portfolio validation failed") from None


def dataset_portfolio_capabilities(root: Path, program_root: Path, *, profile: dict, paper: bool,
                                   operation: str) -> dict:
    """Validate one shared local wallet. Return scoped selection and program pins, without running rules."""
    return _portfolio(root, program_root, profile, paper, operation, "inspect")


def prepare_dataset_portfolio(root: Path, program_root: Path, *, profile: dict, paper: bool,
                              operation: str, expected_sha256: str) -> dict:
    """Return the operator's private pinned simulation input. This does not create a Service owner."""
    return _portfolio(root, program_root, profile, paper, operation, "prepare", expected_sha256)


def run_dataset_portfolio(root: Path, program_root: Path, *, profile: dict, paper: bool,
                          operation: str, expected_sha256: str) -> dict:
    """Use one funded account for all selected strategies in an isolated local simulation."""
    return _portfolio(root, program_root, profile, paper, operation, "run", expected_sha256)
