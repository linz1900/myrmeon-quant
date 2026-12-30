"""Replay two real finalized Polygon receipts through the Rust adapter and check native amounts independently."""
import argparse
import copy
import hashlib
import json
import subprocess
from pathlib import Path
from eth_abi import encode
from eth_utils import keccak

ORDER = keccak(text="OrderFilled(bytes32,address,address,uint8,uint256,uint256,uint256,uint256,bytes32,bytes32)").hex()
SINGLE = keccak(text="TransferSingle(address,address,address,uint256,uint256)").hex()
BATCH = keccak(text="TransferBatch(address,address,address,uint256[],uint256[])").hex()
FIELDS = ("id","conditionId","version","outcomes","negRisk","clobTokenIds","positionIds")
read = lambda p: json.loads(p.read_bytes())


def main(reader, root, out):
    out.mkdir(parents=True, exist_ok=False)
    def write(name, obj):
        (out/name).write_text(json.dumps(obj, indent=2)+"\n",encoding="utf-8")
    def replay(request, good=True):
        result = subprocess.run([reader,"--polymarket-receipt"],input=json.dumps(request).encode(),capture_output=True)
        if not good:
            assert result.returncode and result.stderr
            return result.stderr.decode().strip()
        if result.returncode:
            raise ValueError(result.stderr.decode())
        return json.loads(result.stdout)
    matched=read(root/"chain-v2-02/matched.json")
    discovered=read(root/"open-markets/gamma-by-volume.json")["markets"]
    a=read(root/"sdk-03/v1-history.json")["trades"][0]
    b=next(t for t in read(root/"chain-v2-02"/matched["trades"])["data"] if t["transaction_hash"]==matched["tx"] and t["token_id"]==matched["token"])
    cases=[(a,next(m for m in discovered if m["id"]=="6311454"),root/"chain-v1/witness.json"),
           (b,read(root/"chain-v2-02"/matched["gamma"]),root/"chain-v2-02"/matched["receipt"])]
    result={"reader_sha256":hashlib.sha256(reader.read_bytes()).hexdigest(),"versions":{}}
    for trade,market,path in cases:
        version=market["version"]
        native=read(path); logs=native["receipt"]["logs"]
        token=trade["token_id"]; wallet=trade["proxy_wallet"].lower()
        exchange=("0xe3333700ca9d93003f00f0f71f8515005f6c00aa" if version=="v2" else
                  "0xe2222d279d744050d28e00520010520000310f59" if market["negRisk"] else "0xe111180000d2663c0091e4f400237545b87b996b")
        def words(log): return [int(log["data"][i:i+64],16) for i in range(2,len(log["data"]),64)]
        fill,=[l for l in logs if l["address"].lower()==exchange and l["topics"][0][2:]==ORDER and
               "0x"+l["topics"][2][-40:]==wallet and str(words(l)[1])==token]
        request={"market":{k:market[k] for k in FIELDS if k in market},"wallet":wallet,
                 "order_hash":fill["topics"][1],"asset_id":token,"tx":trade["transaction_hash"],"witness":native}
        write(version+"-request.json",request)
        seen=replay(request)
        assert seen["status"]=="FINALIZED_ORDER_FILL" and len(seen["fills"])==1
        event,=seen["fills"]; side,_,maker,taker,fee=words(fill)[:5]
        assert (event["side"],int(event["shares_1e6"]),int(event["gross_pusd_1e6"]),int(event["fee_pusd_1e6"]))==(
            ("BUY",taker,maker,fee) if side==0 else ("SELL",maker,taker,fee))
        def net(asset):
            return sum(((m["to"]==wallet)-(m["from"]==wallet))*int(m["amount_1e6"]) for m in seen["wallet_movements"] if m["asset"]==asset)
        assert net(token)==(taker if not side else -maker) and net("pUSD")==(-maker-fee if not side else taker-fee)
        assert replay(request)==seen
        write(version+"-observed.json",seen)
        obs={"status":seen["status"],"market":market["id"],"tx":request["tx"],"fills":len(seen["fills"]),
             "wallet_movements":len(seen["wallet_movements"]),"shares_net_1e6":net(token),"pusd_net_1e6":net("pUSD"),"fee_pusd_1e6":fee}
        adverse={}
        for label,status in (("missing_finality","AWAITING_FINALITY"),("wrong_canonical_block","NONCANONICAL"),
                             ("tx_reverted","TRANSACTION_REVERTED"),("other_order","NO_MATCHING_ORDER_LOG")):
            altered=copy.deepcopy(request);w=altered["witness"]
            if label=="missing_finality":w["finalized"]["number"]=hex(int(w["block"]["number"],16)-1)
            elif label=="wrong_canonical_block":w["block"]["hash"]="0x"+"bc"*32
            elif label=="tx_reverted":w["receipt"]["status"]="0x0"
            else:altered["order_hash"]="0x"+"ac"*32
            adverse[label]=v=replay(altered)
            assert v["status"]==status and not v["fills"]
        for label in ("wrong_wallet","duplicate_log","removed_log","wrong_chain"):
            altered=copy.deepcopy(request);w=altered["witness"]
            if label=="wrong_wallet":altered["wallet"]="0x"+"01"*20
            elif label=="duplicate_log":w["receipt"]["logs"].append(w["receipt"]["logs"][0])
            elif label=="removed_log":w["receipt"]["logs"][0]["removed"]=True
            else:w["chain_id"]="0x1"
            adverse[label]=replay(altered,False)
        # An independent ABI encoder turns one attributed transfer into a two-token batch.
        # Other receipt contents are historical. This branch is a constructed regression.
        grouped=copy.deepcopy(request)
        t=next(l for l in grouped["witness"]["receipt"]["logs"] if l["topics"][0][2:]==SINGLE and
               str(words(l)[0])==token and wallet[2:] in (s[-40:] for s in l["topics"][-2:]))
        qty=words(t)[1]; t["topics"][0]="0x"+BATCH
        t["data"]="0x"+encode(["uint256[]","uint256[]"],[[int(token)^1,int(token)],[3,qty]]).hex()
        v=replay(grouped)
        assert v["fills"]==seen["fills"] and any(m["batch_index"]=="1" and m["amount_1e6"]==str(qty) for m in v["wallet_movements"])
        adverse["constructed_batch"]={"batch_index":1,"amount":qty}
        write(version+"-counterexamples.json",adverse)
        obs["counterexamples"]=list(adverse)
        result["versions"][version]=obs
    write("result.json",result)
    print(json.dumps(result))

if __name__=="__main__":
    p=argparse.ArgumentParser()
    for arg in ("reader","root","out"):p.add_argument("--"+arg,type=Path,required=True)
    a=p.parse_args();main(a.reader,a.root,a.out)
