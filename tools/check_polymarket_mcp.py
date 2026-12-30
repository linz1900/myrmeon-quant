"""Verify public discovery, exact books and history through a real local stdio MCP client."""
import argparse
import asyncio
import hashlib
import json
import sys
import time
from importlib.metadata import version
from pathlib import Path

from mcp import Client, StdioServerParameters


async def main(repo, bins, raw, out):
    out.mkdir(parents=True, exist_ok=False)
    principal = "public-research"
    grant = {"schema":"myrmeon-mcp-grants/1", "principal": principal, "grants":[
        {"grant_id":"public-reads","scopes":["data"],"expires_at_ns":time.time_ns()+1_800_000_000_000}]}
    (out/"grant.json").write_text(json.dumps(grant))
    suffix = ".exe" if sys.platform=="win32" else ""
    env = {"PYTHONDONTWRITEBYTECODE":"1", "PYTHONUTF8":"1", "MYRMEON_MCP_PRINCIPAL":principal,
           "MYRMEON_MCP_GRANT_FILE":str(out/"grant.json"), "MYRMEON_MCP_STATE_DIR":str(out/"state"),
           "MYRMEON_MCP_AUDIT_LOG":str(out/"mcp-audit.jsonl"), "MYRMEON_MCP_CONTROL_BIN":str(bins/("myrmeon-control"+suffix)),
           "MYRMEON_MCP_READER_BIN":str(bins/("myrmeon-reader"+suffix))}
    params=StdioServerParameters(command=sys.executable, args=[str(repo/"mcp/myrmeon_mcp_server.py")], cwd=str(repo), env=env)
    summary = {"sdk":version("mcp"), "reader_sha256":hashlib.sha256((bins/("myrmeon-reader"+suffix)).read_bytes()).hexdigest(),
               "server_sha256":hashlib.sha256((repo/"mcp/myrmeon_mcp_server.py").read_bytes()).hexdigest(), "scope":"data"}
    def save(name,value):
        (out/(name+".json")).write_text(json.dumps(value,ensure_ascii=False,indent=2),encoding="utf-8")
    async with Client(params,mode="legacy",read_timeout_seconds=60) as client:
        async def call(name,args,label):
            result=await client.call_tool(name,args)
            doc=result.structured_content or {}
            save(label,doc)
            if result.is_error or not doc.get("ok"):
                raise AssertionError(f"{label}: {doc or str(result.content)[:350]}")
            return doc
        listed=await client.list_tools()
        assert {"discover_polymarket_markets","read_polymarket_book","read_polymarket_trades"} <= {t.name for t in listed.tools}
        initial=await call("discover_polymarket_markets",{"limit":4,"closed":False},"gamma-page1")
        assert initial["markets"] and initial["next_cursor"]
        following=await call("discover_polymarket_markets",{"limit":4,"cursor":initial["next_cursor"],"closed":False},"gamma-page2")
        assert {r["id"] for r in initial["markets"]}.isdisjoint(r["id"] for r in following["markets"])
        summary["pages"]=[len(initial["markets"]),len(following["markets"])]
        for v,info in json.loads((raw/"scope-and-public-reads.json").read_bytes())["markets"].items():
            name=json.loads(info["outcomes"])[0]
            book=await call("read_polymarket_book",{"market_id":info["id"],"outcome":name},v+"-book")
            assert book["market"]["version"]==v and book["book"]["asset_id"]==info["selected"]==book["claim"]["asset_id"]
            history=await call("read_polymarket_trades",{"condition_id":info["condition"],"limit":4},v+"-history")
            summary[v]={"outcome":name,"asset_id":info["selected"],"market":info["id"],
                        "instrument":book["claim"]["instrument"],"levels":[len(book["book"][s]) for s in ("bids","asks")],
                        "trades":len(history["trades"]), "book_sha256":book["book_source"]["body_sha256"]}
    save("result",summary)
    print(json.dumps(summary,ensure_ascii=False))

if __name__=="__main__":
    p=argparse.ArgumentParser()
    for arg in ("repo","bins","raw","out"): p.add_argument("--"+arg,type=Path,required=True)
    a=p.parse_args()
    asyncio.run(main(a.repo.resolve(),a.bins.resolve(),a.raw.resolve(),a.out.resolve()))
