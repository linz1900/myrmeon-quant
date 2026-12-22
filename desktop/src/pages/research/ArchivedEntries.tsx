import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { experimentRequest } from "../../api";
import { clock, numberText, Picker, Step } from "./EntryContext";

type Archive = {
  experiment_id: string; sha256: string; group: string | null; offset: number;
  groups: {id:string; table:string; labels:Record<string,string>; count:number}[];
  rows: Record<string,string>[];
};

function LedgerPage({data, zh}: {data: Archive; zh:boolean}) {
  const [index,select]=useState(0);
  const r=data.rows[index];
  if (!r) return null;
  const flag=r.up ?? r.side ?? r.up_side;
  const side=flag==="1"?(zh?"看涨":"Up"):flag==="0"?(zh?"看跌":"Down"):flag;
  const offset=r.true_offset ?? r.seconds ?? r.offset ?? r.first_sec;
  const executed=r.executed==="0" || (r.status && r.status!=="fill") ? false :
    r.executed==="1" || Number(r.qty??r.quantity)>0;
  const quantity=r.qty??r.quantity;
  const amount=r.principal??r.paid??r.cost;
  const result=r.net??r.pnl;
  return <>
    <Picker {...{zh,select}} selected={index} labels={data.rows.map(x=>[x.asset,x.market,clock(x.true_slot??x.original_slot??x.slot)].join(" · "))}/>
    <div className="entry-path">
      <Step title={zh?"合约起点 · UTC":"Slot start · UTC"} value={r.asset.toUpperCase()+" · "+side}>
        {clock(r.true_slot??r.original_slot??r.slot)}<br/>#{r.market}
      </Step>
      <Step title={zh?"原始账本 · 外部模拟":"Archived simulation"} value={executed?(zh?"记录买入":"Recorded buy"):(zh?"无买入证据":"No recorded buy")}>
        {offset!=null && <>{zh?"样本偏移 ":"Sample offset "}{offset} s<br/></>}
        {r.signal_second!=null && <>{zh?"信号偏移 ":"Signal offset "}{r.signal_second} s<br/></>}
        {zh?"预算 ":"Budget "}{numberText(r.cap??r.budget)}
      </Step>
      <Step title={zh?"原表成本":"Recorded cost"} value={executed ? numberText(amount) : "—"}>
        {zh?"份数 ":"Shares "}{numberText(quantity)} · {zh?"费用 ":"Fee "}{numberText(r.fee)}
      </Step>
      <Step title={zh?"净损益":"Net P&L"} value={numberText(result)}>
        {zh?"账本总额 ":"Ledger total "}{numberText(r.total)}
      </Step>
    </div>
    <details><summary>{zh?"本条原始记录":"Original entry"}</summary><pre>{JSON.stringify(r,null,2)}</pre></details>
  </>;
}

export function ArchivedEntries({experiment, evidence, zh}: {
  experiment:string; evidence:{id:string;sha256:string}[]; zh:boolean;
}) {
  const [file,setFile]=useState(-1);
  const [group,setGroup]=useState("");
  const [offset,setOffset]=useState(0);
  const ref=evidence[file];
  const query=useQuery({
    queryKey:["archived-entries",experiment,file,group,offset],
    queryFn:async()=>{
      const data=await experimentRequest<Archive>("read",{experiment_id:experiment,
        ledger_page:{evidence:file,...(group && {group}),offset}});
      if(data.experiment_id!==experiment || data.sha256!==ref.sha256 || (data.group??"")!==group || data.offset!==offset)
        throw Error("LEDGER_IDENTITY_MISMATCH");
      return data;
    },enabled:!!ref,retry:false,refetchOnWindowFocus:false,
  });
  const data=query.data;
  const count=data?.groups.find(g=>g.id===group)?.count??0;
  return <section className="entry-context">
    <h3>{zh?"历史账本 · 外部模拟":"Archived ledgers · External simulation"}</h3>
    <p>{zh?"同一证据包可能包含多组实验。请按原表、样本和规则选择，未记录的数值显示为 —。":
      "An archive may contain multiple experiments. Select a table, sample and rule. A dash marks missing values."}</p>
    <div className="toolbar">
      <select aria-label={zh?"选择证据包":"Choose evidence archive"} value={file} onChange={e=>{
        setFile(Number(e.target.value));setGroup("");setOffset(0);
      }}>
        <option value={-1}>{zh?"查看证据包中的账本…":"Browse archived ledgers…"}</option>
        {evidence.map((x,i)=>x.id.toLowerCase().endsWith(".zip") && <option key={i} value={i}>{x.id.split("/").at(-1)}</option>)}
      </select>
      {data && (data.groups.length ? <select aria-label={zh?"选择账本分组":"Choose ledger group"} value={group}
        onChange={e=>{setGroup(e.target.value);setOffset(0);}}>
        <option value="">{zh?"选择样本与规则…":"Choose sample and rule…"}</option>
        {data.groups.map(g=><option key={g.id} value={g.id}>{g.table} · {Object.entries(g.labels).map(([k,v])=>k+"="+v).join(" · ")} ({g.count})</option>)}
      </select> : <span>{zh?"未发现支持的逐笔 CSV，请查阅原报告。":"No supported ledger CSV. See original report."}</span>)}
    </div>
    {query.isFetching && <p role="status">{zh?"正在核对原始账本…":"Checking archived ledgers…"}</p>}
    {query.error && <p className="error" role="alert">{String(query.error)}{" "}
      <button onClick={()=>{setOffset(0);setGroup("");setFile(-1);}}>{zh?"返回":"Back"}</button>
    </p>}
    {data && count>0 && <>
      <LedgerPage key={file+group+offset} data={data} zh={zh}/>
      <div className="toolbar">
        <button disabled={!offset} onClick={()=>setOffset(offset-20)}>{zh?"上一页":"Previous"}</button>
        {offset+1}–{offset+data.rows.length} / {count}
        <button disabled={offset+data.rows.length>=count} onClick={()=>setOffset(offset+20)}>{zh?"下一页":"Next"}</button>
      </div>
    </>}
  </section>;
}
