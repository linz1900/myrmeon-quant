"""Compare the production desktop takeover projection with a synthetic native owner."""
import json
from pathlib import Path
import sys


def offline(event, args):
    if event.startswith("socket.") or event in {"subprocess.Popen", "os.system"}:
        raise RuntimeError("The projection fixture must remain offline")


sys.addaudithook(offline)
root = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(root / folder) for folder in ("release/runtime", "desktop/bridge", "mcp")]
import Myrmeon as cli
import contract_funding
import funding_actions

status = json.load(sys.stdin)
binding = status["capital"]["grant"]["credential_binding"]
impact = contract_funding._replacement_impact(cli, status, binding, 0)
if [row["strategy_id"] for row in impact["contracts"]] != ["A", "B"]:
    raise ValueError("Expected both active fixture contracts")
revision = status["capital"]["source_balance"]["financial_revision"]
print(funding_actions._replacement_digest(cli, impact, revision))
