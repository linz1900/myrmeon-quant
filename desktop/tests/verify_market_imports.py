"""Exercise the Market Data import bridge against a private, simulated SDK."""
import json
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import ModuleType
from unittest.mock import Mock, patch


SOURCE = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(SOURCE / "mcp"), str(SOURCE / "desktop/bridge")]
PIN = "0123456789abcdef" * 4
MAX_SAFE = 2**53 - 1


class ImportChanged(ValueError):
    pass


def check(bridge, program, data):
    def call(params):
        reply = bridge.handle(json.dumps(dict(id=42, method="market.imports", params=params)))
        assert not any(name.startswith("_market_imports_") for name in sys.modules)
        return reply

    def rejected(params, code="PARAMS_INVALID"):
        assert call(params) == dict(id=42, ok=False, error=dict(code=code, detail=""))

    requests = (
        dict(action="list", query="", trashed=False, offset=0, limit=1),
        dict(action="list", query="⚙" * 128, trashed=True, offset=100000, limit=50),
        dict(action="fields", receipt_sha256=PIN, offset=0, limit=50),
        dict(action="trash", receipt_sha256=PIN, expected_revision=1),
        dict(action="restore", receipt_sha256=PIN, expected_revision=MAX_SAFE),
    )
    with patch.object(bridge, "_research_spec") as load:
        for params in requests:
            for name in params:
                rejected({key: value for key, value in params.items() if key != name})
            for name in ("root", "data_root", "path", "account", "raw", "fields", "delete", "order", "force"):
                rejected(dict(params, **{name: "override"}))
            for name, values in {
                "action": (None, [], "delete", "purge", "read", "LIST", "import", "PAPER", "LIVE"),
                "offset": (None, True, -1, 100001, 1.0, "1"),
                "limit": (None, True, 0, 51, 1.0, "1"),
                "query": (None, 1, [], "x" * 129),
                "trashed": (None, 0, 1, "true"),
                "receipt_sha256": (None, 0, [], PIN.upper(), PIN[1:], PIN + "\n", PIN + "0", "g" * 64),
                "expected_revision": (None, True, 0, -1, MAX_SAFE + 1, "1", 1.0),
            }.items():
                if name in params:
                    for value in values:
                        rejected(dict(params, **{name: value}))
        for value in ([], [1], None, "trash", {}):
            rejected(value)
        load.assert_not_called()

    registry = ModuleType("_mock_market_registry")
    registry.ImportChanged = ImportChanged
    registry.manage = Mock(return_value={"items": [{"revision": 1}], "next_offset": None})
    shadow = ModuleType("myrmeon_source_archive")
    shadow.TAG = "wrong archive"
    with patch.dict(sys.modules, {"_mock_market_registry": registry, "myrmeon_source_archive": shadow}), \
            patch.object(bridge, "researcher") as account, patch("subprocess.run") as replay:
        rejected(requests[0], "IMPORTS_UNAVAILABLE")
        os.environ["MYRMEON_DATA_ROOT"] = str(data)
        rejected(requests[0], "IMPORTS_UNAVAILABLE")
        sdk = program / "tools/research"
        sdk.mkdir(parents=True)
        (sdk / "myrmeon_data_catalog.py").write_text(
            "from _mock_market_registry import ImportChanged, manage\n"
            "from .myrmeon_source_archive import TAG\n"
            "def manage_imports(root, params):\n"
            "    return manage(TAG, root, params)\n", encoding="utf-8")
        rejected(requests[0], "IMPORTS_UNAVAILABLE")
        archive = sdk / "myrmeon_source_archive.py"
        archive.write_text("TAG = 'selected archive'\n", encoding="utf-8")
        with patch.dict(os.environ, {"MYRMEON_DATA_ROOT": "relative"}):
            rejected(requests[0], "IMPORTS_UNAVAILABLE")
        registry.manage.assert_not_called()
        for params in requests:
            registry.manage.reset_mock()
            assert call(params) == dict(id=42, ok=True, result=registry.manage.return_value)
            registry.manage.assert_called_once_with("selected archive", data / "markets/imports", params)
        for params in requests[-2:]:
            for error, code in [(ImportChanged("private stale receipt"), "IMPORT_CHANGED"),
                                (ValueError("private value"), "IMPORTS_UNAVAILABLE"),
                                (OSError("private filename"), "IMPORTS_UNAVAILABLE")]:
                registry.manage.reset_mock()
                registry.manage.side_effect = error
                rejected(params, code)
                registry.manage.assert_called_once_with("selected archive", data / "markets/imports", params)
        archive.unlink()
        registry.manage.reset_mock()
        rejected(requests[0], "IMPORTS_UNAVAILABLE")
        registry.manage.assert_not_called()
        account.assert_not_called()
        replay.assert_not_called()
        assert not data.exists()


if __name__ == "__main__":
    with TemporaryDirectory(prefix="myrmeon-import-bridge-") as base:
        root = Path(base).resolve()
        with patch.dict(os.environ, {
            "MYRMEON_DESKTOP_ROOT": str(root / "program"),
            "MYRMEON_MCP_STATE_DIR": str(root / "config/runtime/mcp"),
            "MYRMEON_DESKTOP_LOG_DIR": str(root / "logs"),
            "MYRMEON_DESKTOP_STATE": str(root / "state"),
            "USERPROFILE": str(root), "LOCALAPPDATA": str(root),
        }, clear=True), patch.object(sys, "stderr", sys.stderr):
            import workbench_bridge
            try:
                check(workbench_bridge, root / "program", root / "data")
            finally:
                sys.stderr._stream.close()
    print("PASS market import bridge, fixed SDK and data root, strict inputs, stale and failed mutations without retry")
