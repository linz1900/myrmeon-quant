import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { experimentRequest } from "../../api";
import type { Language } from "../../i18n";

import { reasonLabel, StudyEntries, type StudyPage } from "./EntryContext";

type Input = { input_id: string; sha256: string };

type Browse = (scenario?: number, reason?: string, offset?: number) => void;

function Results({page, language, read, reason, offset, onSelect}: {
  page: StudyPage; language: Language; read: Browse; reason: string; offset: number;
  onSelect?: (id: string) => void;
}) {
  const zh=language==="zh";
  const s=page.scenario;
  return <>
    <div className="toolbar">
      <select aria-label={zh?"情景":"Scenario"} value={s.scenario} onChange={e=>read(Number(e.target.value))}>
        {Array.from({length:page.scenario_count},(_,i)=><option key={i} value={i}>#{i}</option>)}
      </select>
      <span>{s.delay} s · {typeof s.curve==="string"?s.curve:JSON.stringify(s.curve)} · +{s.extra}</span>
      <select aria-label={zh?"信号筛选":"Signal filter"} value={reason} onChange={e=>read(s.scenario,e.target.value)}>
        <option value="">{zh?"全部信号":"All signals"} ({s.signals})</option>
        {Object.entries(s.reasons).map(([k,n])=><option key={k} value={k}>{reasonLabel(k,zh)} ({n})</option>)}
      </select>
      {onSelect && <button type="button" onClick={()=>onSelect(page.experiment_id)}>{zh?"关联实验":"Linked experiment"}</button>}
    </div>
    <p>{page.evidence} · {zh?"信号 / 可用 / 共同配对 / 估算成交":"Signals / available / paired / estimated"} ·
      {" "}{s.signals} / {s.available} / {s.paired.n} / {s.estimated}</p>
    <div className="entry-params">
      <span>{zh?"期末总额（未结按成本）":"Ending capital (open at cost)"} <b>{s.total_at_cost}</b></span>
      <span>{zh?"费用":"Fees"} <b>{s.fees}</b></span>
      <span>{zh?"胜 / 已结":"Wins / settled"} <b>{s.wins} / {s.settled}</b></span>
      <span>{zh?"未结":"Unsettled"} <b>{s.unsettled}</b></span>
      <span>{zh?"最大回撤":"Max drawdown"} <b>{(100*Number(s.drawdown)).toFixed(2)}%</b></span>
    </div>
    {s.sampling_warning && <p className="warn-text" role="alert">{zh?"采样偏差警告":"Sampling bias warning"}</p>}
    <StudyEntries key={[page.run_id,s.scenario,reason,offset].join("-")} page={page} language={language}/>
    {page.matched>0 && <div className="toolbar">
      <button type="button" disabled={!offset} onClick={()=>read(s.scenario,reason)}>{zh?"首页":"First"}</button>
      <button type="button" disabled={!offset} onClick={()=>read(s.scenario,reason,Math.max(0,offset-20))}>{zh?"上一页":"Previous"}</button>
      <span>{offset+1}–{offset+page.rows.length} / {page.matched}</span>
      <button type="button" disabled={page.next_offset===null} onClick={()=>read(s.scenario,reason,page.next_offset!)}>{zh?"下一页":"Next"}</button>
    </div>}
    <details className="entry-details"><summary>{zh?"采样审计、情景与导出":"Audit, scenario and export"}</summary>
      <p>research-reports/{page.export.id}</p>
      <pre>{JSON.stringify({audit:page.audit,scenario:s,entry_rule:page.entry_rule},null,2)}</pre>
    </details>
  </>;
}

export function LinkedStudy({run, experiment, language}: {run:string; experiment:string; language:Language}) {
  const [params,setParams]=useState({scenario:0,reason:"",offset:0});
  const {scenario,reason,offset}=params;
  const query=useQuery({
    queryKey:["entry-study",experiment,run,params],
    queryFn:async()=>{
      const data=await experimentRequest<StudyPage>("study",{run_id:run,scenario,offset,limit:20,...(reason&&{reason})});
      if(data.run_id!==run || data.experiment_id!==experiment || data.state!=="REGISTERED" || data.scenario.scenario!==scenario)
        throw Error("STUDY_IDENTITY_MISMATCH");
      return data;
    }, retry:false,
  });
  const read:Browse=(scenario=0,reason="",offset=0)=>setParams({scenario,reason,offset});
  return query.error ? <p role="alert" className="error">{String(query.error)}
    <button onClick={()=>read()}>{language==="zh"?"返回首个情景":"First scenario"}</button></p> :
    query.data ? <Results {...{page:query.data,language,read,reason,offset}}/> :
      <p role="status">{language==="zh"?"核对逐笔记录…":"Verifying entries…"}</p>;
}

const defaultRules = JSON.stringify({anchors:[[300,420]], delays:[2,30], extras:["0","0.01"],
  curves:["archive"], evidence:"NEXT_BOOK", max_age:30, wait:30, fraction:"0.05", retain:"0.25"}, null, 2);

export function Study({language, onSelect}: {language: Language; onSelect: (id: string) => void}) {
  const zh = language === "zh";
  const cache = useQueryClient();
  const [inputs, setInputs] = useState<Input[]>([]);
  const [next, setNext] = useState<number | null>(null);
  const [source, setSource] = useState("");
  const [rules, setRules] = useState(defaultRules);
  const [id,setId] = useState("");
  const [page,setPage] = useState<StudyPage>();
  const [busy,setBusy] = useState(false);
  const [error,setError] = useState("");
  const [offset,setOffset] = useState(0);
  const [reason,setReason] = useState("");
  async function perform(fn: () => Promise<void>) {
    setBusy(true); setError("");
    try { await fn(); } catch(e) { setError(String(e)); } finally { setBusy(false); }
  }
  function reset() { setId(""); setPage(undefined); setReason(""); }
  function list(offset=0) {
    void perform(async () => {
      const data = await experimentRequest<{inputs:Input[];next_offset:number|null}>("study",{offset});
      setInputs(data.inputs); setNext(data.next_offset); setSource(data.inputs[0]?.input_id || ""); reset();
      if (!data.inputs.length) setError(zh ? "请先在 research-reports/study-inputs 下保存 JSON 样本。" : "Add a JSON cohort under research-reports/study-inputs.");
    });
  }
  function read(scenario=0, filter="", offset=0, run=false) {
    void perform(async () => {
      const data=await experimentRequest<StudyPage>(run?"evaluate":"study", run?{run_id:id}:
        {run_id:id,scenario,offset,...(filter && {reason:filter})});
      if (data.state==="FROZEN") throw Error(zh?"已冻结，尚未评估":"Frozen, not evaluated");
      setPage(data); setReason(filter); setOffset(offset);
      if (run) void cache.invalidateQueries({queryKey:["runs"]});
    });
  }
  return <details className="panel">
    <summary>{zh?"用外部样本估算成交":"Estimate fills from external samples"}</summary>
    <fieldset disabled={busy}>
      <p>{zh?"选择样本并锁定规则，再评估并登记。结果根据后续首笔报价估算，与平台回测分开记录。":
        "Choose a sample and lock the rules before evaluation. Estimates use the next quote and are recorded separately from platform backtests."}</p>
      <div className="toolbar">
        <button type="button" onClick={()=>list()}>{zh?"查看样本":"View samples"}</button>
        {!!inputs.length && <select aria-label={zh?"外部样本":"External sample"} value={source} onChange={e=>{setSource(e.target.value);reset();}}>
          {inputs.map(x=><option key={x.input_id} value={x.input_id}>{x.input_id} · {x.sha256.slice(0,10)}</option>)}
        </select>}
        {next!==null && <button type="button" onClick={()=>list(next)}>{zh?"下一页":"Next"}</button>}
      </div>
      <details className="study-rules">
        <summary>{rules===defaultRules ? (zh?"查看或修改默认规则":"Review or edit default rules") : (zh?"查看已修改的规则":"Review edited rules")}</summary>
        <label className="field">{zh?"估算规则（JSON，时间单位为秒）":"Estimate rules (JSON, times in seconds)"}
          <textarea rows={7} spellCheck={false} value={rules} onChange={e=>{setRules(e.target.value);reset();}}/>
        </label>
      </details>
      <div className="toolbar">
        <button type="button" disabled={!source} onClick={()=>void perform(async()=>{
          const data=await experimentRequest<{run_id:string}>("freeze",{...inputs.find(x=>x.input_id===source),rules:JSON.parse(rules)});
          setId(data.run_id);setPage(undefined);setReason("");
        })}>{zh?"锁定输入":"Lock inputs"}</button>
      </div>
      <p>{zh?"锁定后会自动填入运行 ID。已有估算记录可直接输入 ID 查看。":"Locking fills in the run ID. To read an existing estimate, paste its ID below."}</p>
      <div className="toolbar">
        <input className="run-lookup" aria-label={zh?"外部估算运行 ID":"External estimate run ID"} placeholder={zh?"外部估算运行 ID":"External estimate run ID"} value={id} onChange={e=>{reset();setId(e.target.value.trim());}}/>
        <button type="button" disabled={!id} onClick={()=>read(0,"",0,true)}>{zh?"评估并登记":"Evaluate and register"}</button>
        <button type="button" disabled={!id} onClick={()=>read()}>{zh?"查看已有估算":"View existing estimate"}</button>
      </div>
      {error && <p role="alert">{error}</p>}
      {page && <Results {...{page,language,read,reason,offset,onSelect}}/>}
    </fieldset>
  </details>;
}
