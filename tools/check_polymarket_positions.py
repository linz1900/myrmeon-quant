"""Cross-check both position ABIs with eth-abi. No signer, RPC or blockchain transaction."""
import argparse
import json
from pathlib import Path
from eth_abi import encode
from eth_utils import keccak

def main(out):
    collateral="0xC011a7E12a19f7B1f670d46F03B03f3342E82DFB"
    ctf_condition=bytes.fromhex("ab"*32)
    pm_condition=bytes.fromhex("01"+"a5"*30)
    vectors=[]
    for v,neg,to in (("v1",False,"0xAdA100Db00Ca00073811820692005400218FcE1f"),
                     ("v1",True,"0xadA2005600Dec949baf300f4C6120000bDB6eAab"),
                     ("v2",False,"0x12121212006e4CD160D18e3f00711DA5c3372600")):
        condition=ctf_condition if v=="v1" else pm_condition+bytes(1)
        ids=[str(int.from_bytes(pm_condition+bytes([i]),"big")) for i in range(2)]
        gamma={"id":"1077","conditionId":"0x"+condition.hex(),"version":v,"negRisk":neg,"outcomes":'["Yes","No"]',
               "clobTokenIds":'["17","18"]',"positionIds":ids}
        for operation in ["split","merge","redeem"]:
            if v=="v1":
                name={"split":"splitPosition","merge":"mergePositions","redeem":"redeemPositions"}[operation]
                types=["address","bytes32","bytes32","uint256[]"]
                args=[collateral,bytes(32),condition,[2] if operation=="redeem" else [1,2]]
                if operation!="redeem":types.append("uint256");args.append(1234567)
            else:
                name=operation;types=["bytes31"];args=[pm_condition]
                if operation=="redeem":types.append("uint256");args.append(1)
                types.append("uint256");args.append(1234567)
            selector=keccak(text=name+"("+",".join(types)+")")[:4]
            vectors.append({"market":gamma,"op":operation,"target":to,"calldata":"0x"+(selector+encode(types,args)).hex()})
    out.write_text(json.dumps(vectors,indent=2)+"\n")
    print(len(vectors),"offline position calls")

if __name__=="__main__":
    p=argparse.ArgumentParser();p.add_argument("output",type=Path);main(p.parse_args().output)
