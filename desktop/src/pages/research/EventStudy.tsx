import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { experimentRequest } from "../../api";

type Point = number[];
type Layer = {
  name:string; kind:string; points:Point[]; count:number; gaps:[number,number][];
  gap_count:number; continuous:boolean; execution?:boolean;
};
type Mark = {name:string; seconds:number; price:number|null};
type Result = {
  run_id?:string; scenario?:number; experiment_id?:string; task_id?:string; report_sha256?:string;
  event_id:string; anchor:string; mode:string; status:string; population:number; layers:Layer[]; marks:Mark[];
  at_ns?:string; side?:string; same_sample?:number; invalid?:number;
  omitted?: {name:string; reason:string}[];
  variants?:{delay:number; paired:number; same:number; delta:number|null; sample:number|null;
    price?:string; scenario:number; reason?:string}[];
};
type Props = {
  zh:boolean; taskId?:string; report?:string; run?:string; scenario?:number; experiment?:string; event?:string;
};

const fmt=(n:number|null|undefined,d=5)=>n==null?"—":Number(n.toFixed(d)).toString();
const time=(n:number)=> (n>0?"+":"")+fmt(n,9)+" s";
const desc:Record<string,[string,string]>={
  AMBIGUOUS_TRADE:["同刻成交顺序不明","Ambiguous trade order"], EXPIRED:["已到期","Expired"],
  CLOSED:["已关闭","Closed"], OUTSIDE_HOLDOUT:["超出验证区间","Outside holdout"],
  EVENT:["研究事件","Research event"], SIGNAL:["信号","Signal"], ORDER:["委托创建","Order created"], TARGET:["计划到达","Target"],
  ESTIMATE:["估价","Estimate"], SKIPPED:["跳过","Skipped"], FILL:["模拟成交","Replay fill"],
  VISIBLE:["回报可见","Report visible"], ARRIVAL:["到达","Arrival"], SIGNAL_MID:["信号参考中价","Signal reference mid"],
  OUTCOME:["所选方向盘口","Outcome book"], PROXY:["成交代理","Trade proxy"], BOOK:["盘口中价","Book midpoint"],
  ASK:["卖一","Ask"], BID:["买一","Bid"], MID:["中价","Mid"], PRICE:["价格","Price"], TRADE:["成交价","Trade price"],
  INDICATOR:["指标","Indicator"], PROBABILITY:["概率","Probability"], REFERENCE:["参考值","Reference"],
};
const label=(k:string,zh:boolean)=>desc[k]?.[zh?0:1]??k;
const tone=(name:string)=> "var(--"+name+")";
const accent=tone("accent"), green=tone("ok"), blue=tone("event-blue"), muted=tone("secondary");
const left=77;

function useWidth(){
  const ref=useRef<HTMLDivElement>(null);
  const [width,setWidth]=useState(760);
  useEffect(()=>{
    const node=ref.current;
    if (!node) return;
    const observer=new ResizeObserver(([e])=>setWidth(Math.max(330,Math.floor(e.contentRect.width))));
    observer.observe(node);
    return ()=>observer.disconnect();
  },[]);
  return {width,ref};
}

function scale(values:number[],top:number,bottom:number) {
  const lo=Math.min(...values),hi=Math.max(...values);
  const pad=(hi-lo)*.12 || Math.abs(hi)*.01 || 1;
  const span=hi-lo+2*pad;
  return {
    y:(v:number)=>bottom-(v-lo+pad)/span*(bottom-top),
    grid:Array.from({length:5},(_,i)=>hi+pad-i*span/4),
    digits:Math.max(0,Math.min(9,2-Math.floor(Math.log10(span)))),
  };
}

function Grid({axis,width}:{axis:ReturnType<typeof scale>;width:number}) {
  return <>{axis.grid.map((v,i)=><g key={i}>
    <line x1={left} x2={width-28} y1={axis.y(v)} y2={axis.y(v)} stroke="var(--border-soft)"/>
    <text x={left-10} y={axis.y(v)+4} textAnchor="end">{fmt(v,axis.digits)}</text>
  </g>)}</>;
}

function Single({data,zh}:{data:Result;zh:boolean}){
  const {width,ref}=useWidth();
  const [cursor,setCursor]=useState<number>();
  const layers=data.layers.filter(l=>l.points.length);
  const refLayer=data.run_id ? layers.find(l=>l.kind==="REFERENCE"):undefined;
  const main=layers.length>1 && refLayer ? layers.filter(l=>l!==refLayer):layers;
  const samples=layers.flatMap(l=>l.points.map(p=>p[0]));
  const ticks=[0,...samples,...data.marks.map(m=>m.seconds)];
  const lo=Math.min(...ticks),hi=Math.max(...ticks);
  const span=hi-lo||1, start=lo-span*.035, end=hi+span*.035;
  const x=(s:number)=>left+(s-start)/(end-start)*(width-left-28);
  const target=data.marks.find(m=>m.name==="TARGET");
  const estimate=data.marks.find(m=>m.name==="ESTIMATE"||m.name==="SKIPPED");
  const origin=label(data.anchor,zh);
  const early=target && data.run_id ? main[0]?.points.filter(p=>p[0]>=0 && p[0]<target.seconds).slice(-1)[0]:undefined;
  const nearest=cursor==null?undefined:samples.reduce<number|undefined>((a,b)=>a==null||Math.abs(cursor-b)<Math.abs(cursor-a)?b:a,undefined);
  const stamps=Array.from(new Set([0,lo,hi,...(width>560?[lo+span*.25,lo+span*.5,lo+span*.75]:[])]))
    .reduce<number[]>((a,b)=>a.every(t=>Math.abs(x(t)-x(b))>76)?[...a,b]:a,[]);
  return <div ref={ref} className="ev-plots">
    <div className="ev-key"><b>{origin} · 0 s</b>{data.marks.map((m,i)=>
      <span key={i} className={["FILL","ESTIMATE"].includes(m.name)?"ev-main":""}>
        {label(m.name,zh)} {time(m.seconds)}{m.price!=null?" @ "+fmt(m.price,8):""}</span>)}</div>
    {!main.length && <p>{zh?"该窗口没有可核验的序列。仅显示记录。":"No verified series in this window. Record only."}</p>}
    {main.map(l=>{
      const book=l.kind==="BOOK", refs=refLayer && l!==refLayer ? refLayer.points:[];
      const values=book?l.points.flatMap(p=>p.slice(1,4)):l.points.map(p=>p[1]);
      const fills=data.marks.filter(m=>m.price!=null && ((m.name==="FILL" && l.execution) ||
        (m.name==="ESTIMATE" && l.kind!=="REFERENCE")));
      const axis=scale([...values,...refs.map(p=>p[1]),...fills.map(m=>m.price!)],28,202);
      const {y}=axis;
      const legends=book?["BID","ASK","MID"]:[l.kind];
      const colors=book?[green,accent,muted]:[blue];
      const reading=l.points.find(p=>p[0]===nearest);
      const refTime=refs.find(p=>p[0]===nearest);
      const labelY=(p:Point)=>{
        const quote=l.points.find(v=>v[0]===p[0]);
        return quote && y(quote[book?2:1])<y(p[1]) && y(p[1])<177 ? 21 : -13;
      };
      const heading=data.run_id ? label(l.name,zh):l.name;
      const hasVolume=l.kind==="TRADE" && l.points.every(p=>p[2]>0);
      const volume=hasVolume?Math.max(...l.points.map(p=>p[2])):0;
      const bottom=volume?242:202;
      return <div className="ev-trace" key={l.name}>
        <div className="ev-key"><b>{heading}</b>
          {legends.map((s,i)=><span key={s} style={{color:colors[i]}}>● {label(s,zh)} {reading && fmt(reading[i+1],8)}</span>)}
          {refs.length>0 && <span style={{color:blue}}>◆ {label("SIGNAL_MID",zh)} {refTime && fmt(refTime[1],8)}</span>}
          {hasVolume && <span>{zh?"逐笔量":"Trade size"} {reading && fmt(reading[2],8)}</span>}
          <span>{l.points.length!==l.count?l.points.length+"/":""}{l.count} {zh?"个观测":"observations"}
            {l.gap_count>0 && " · "+l.gap_count+(zh?" 处缺口":" gaps")}</span>
        </div>
        <svg role="img" aria-label={heading} width="100%" height={bottom+31} viewBox={`0 0 ${width} ${bottom+31}`}
          onPointerLeave={()=>setCursor(undefined)} onPointerMove={e=>{
            const box=e.currentTarget.getBoundingClientRect();
            setCursor(start+((e.clientX-box.left)*width/box.width-left)/(width-28-left)*(end-start));
          }}>
          {target && estimate && estimate.seconds>target.seconds && <rect x={x(target.seconds)} y="24" width={x(estimate.seconds)-x(target.seconds)} height={bottom-24} fill={accent} opacity=".08"/>}
          <Grid axis={axis} width={width}/>
          {l.gaps.filter(([a,b])=>b>=start && a<=end).map(([a,b],i)=><rect key={i} x={x(Math.max(a,start))} y="24" height={bottom-24} width={Math.max(2,x(Math.min(b,end))-x(Math.max(a,start)))} fill="var(--bad)" opacity=".2"><title>{time(a)} – {time(b)}</title></rect>)}
          <line x1={x(0)} x2={x(0)} y1="23" y2={bottom} stroke={muted} strokeDasharray="5 4"/>
          <text x={x(0)} y="15" textAnchor={x(0)>width-90?"end":"middle"}>{origin}</text>
          {data.marks.map((m,i)=><line key={i} x1={x(m.seconds)} x2={x(m.seconds)} y1="24" y2={bottom}
            stroke={m.name==="VISIBLE"?blue:accent} strokeDasharray="3 4" opacity=".75"><title>{label(m.name,zh)} {time(m.seconds)}</title></line>)}
          {stamps.map(t=><text key={t} x={x(t)} y={bottom+21} textAnchor={x(t)>width-44?"end":"middle"}>{time(Number(t.toPrecision(4)))}</text>)}
          {l.continuous && legends.map((s,i)=><polyline key={s} points={l.points.map(p=>x(p[0])+","+y(p[i+1])).join(" ")} fill="none" stroke={colors[i]} strokeWidth="1.4"/>)}
          {l.points.map((p,i)=><g key={i}>
            {book && <line x1={x(p[0])} x2={x(p[0])} y1={y(p[1])} y2={y(p[2])} stroke={muted}/>}
            {volume>0 && <line x1={x(p[0])} x2={x(p[0])} y1={bottom} y2={bottom-p[2]/volume*30} stroke={blue} strokeWidth="3" opacity=".55"/>}
            {legends.map((s,j)=><circle key={s} cx={x(p[0])} cy={y(p[j+1])} r={j===2?1.6:l.points.length>35?2:3.7} fill={colors[j]}>
              <title>{time(p[0])} · {label(s,zh)} {fmt(p[j+1],8)}</title></circle>)}
          </g>)}
          {refs.map(([t,v],i)=><g key={i} transform={`translate(${x(t)},${y(v)})`}>
            <path d="M0 -6L6 0L0 6L-6 0Z" fill={blue}/>
            <text textAnchor="middle" y={labelY([t,v])} style={{fill:blue,fontWeight:600}}>{fmt(v,6)}</text>
          </g>)}
          {fills.map((m,i)=><g key={i} transform={`translate(${x(m.seconds)},${y(m.price!)})`}>
            <circle r="7" fill="none" stroke={accent} strokeWidth="2"/>
            {i===0 && <text x={x(m.seconds)>width/2?-10:10} textAnchor={x(m.seconds)>width/2?"end":"start"} y={refs.some(p=>Math.abs(x(p[0])-x(m.seconds))<78 && Math.abs(y(p[1])-y(m.price!))<32) && y(m.price!)<173?23:-13} style={{fill:accent,fontWeight:600}}>{fmt(m.price,8)}</text>}
          </g>)}
          {nearest!=null && <g pointerEvents="none">
            <line x1={x(nearest)} x2={x(nearest)} y1="22" y2={bottom} stroke={blue} opacity=".6"/>
            <text x={x(nearest)+(nearest<=0?-5:5)} textAnchor={nearest<=0?"end":"start"} y={bottom-5} style={{fill:blue}}>{time(nearest)}</text>
          </g>}
        </svg>
      </div>;
    })}
    {early && <span className="small muted">{time(early[0])} {zh?"早于设定延迟，未用于估价。":"precedes the target and was excluded from pricing."} </span>}
    {target && estimate && <strong className="ev-main">{zh?"目标至采样间隔 ":"Target to sample "}{fmt(estimate.seconds-target.seconds,9)} s</strong>}
    {main.length>0 && <span className="small muted"> {zh?"横轴为相对秒数，散点之间的行情未知。":"Relative seconds. No path is inferred between discrete points."}</span>}
  </div>;
}
function Comparison({data:d,zh}:{data:Result;zh:boolean}) {
  if(!d.variants || d.variants.length<2)return null;
  const n=d.variants[0].paired;
  return <details className="ev-compare">
    <summary>{zh?"延迟对照":"Delay comparison"} · {zh?"共同可报价 ":"Paired quotes "}{n}
      {n>0 && <> · {zh?"所有延迟共用同一采样 ":"Same sample at every delay "}{d.same_sample} / {n}</>}</summary>
    <div className="table-wrap"><table><thead><tr>
      <th>{zh?"设定":"Target"}</th>
      <th>{zh?"本笔采样":"Sample"}</th><th>{zh?"本笔估价":"Price"}</th><th>{zh?"状态":"Status"}</th>
      <th>{zh?"与当前同一采样":"Same vs selected"}</th>
      <th>{zh?"含费单位成本差均值":"Mean unit cost Δ incl. fee"}</th>
    </tr></thead><tbody>{d.variants.map(v=><tr key={v.scenario} className={v.scenario===d.scenario?"ev-main":""}>
      <td>{v.delay} s</td><td>{v.sample==null?"—":time(v.sample)}</td><td>{v.price??"—"}</td><td>{v.reason??"—"}</td>
      <td>{v.same} / {v.paired}</td><td>{fmt(v.delta,8)}</td>
    </tr>)}</tbody></table></div>
    <p className="muted small">{zh?"后两列使用同组、同费率与加价下共同可报价的信号，相对当前情景。报价不代表成交。":"Last two columns use common quotes versus the selected scenario at equal fees and markup. Quotes do not imply fills."}</p>
  </details>;
}

export function EventStudy({zh,run,scenario,taskId,report,event,experiment}:Props){
  const [offset,setOffset]=useState(0);
  const [opened,setOpened]=useState(!taskId);
  const input={
    ...(run?{run_id:run,scenario,event_id:event}:taskId?{task_id:taskId,report_sha256:report,event_id:event}:{experiment_id:experiment,offset}),
  };
  const query=useQuery({
    queryKey:["event-study",input], enabled:opened,
    queryFn:async()=>{
      const d=await experimentRequest<Result>("events",input);
      if((run && (d.run_id!==run||d.scenario!==scenario)) || (experiment && d.experiment_id!==experiment)
        || (taskId && (d.task_id!==taskId || d.report_sha256!==report))
        || d.event_id!==(event??String(offset)))throw Error("EVENT_IDENTITY_MISMATCH");
      return d;
    },retry:false,refetchOnWindowFocus:false,
  });
  const d=query.data;
  const typed=!taskId&&!run;
  if(!opened)return <button onClick={()=>setOpened(true)}>{zh?"单笔复盘":"Review order"}</button>;
  return <section className="ev-study">
    {typed&&d&&d.population>1&&<div className="ev-tools">
      <button disabled={!offset} onClick={()=>setOffset(offset-1)}>‹</button>
      {offset+1} / {d.population}
      <button disabled={offset+1>=d.population} onClick={()=>setOffset(offset+1)}>›</button>
    </div>}
    {query.error?<p role="alert" className="error">{zh?"图表不可用，仍可查阅实验记录。":"Chart unavailable. The experiment record is still available."} {String(query.error)} <button onClick={()=>void query.refetch()}>{zh?"重试":"Retry"}</button></p>:
      !d?<p role="status">{zh?"正在核验事件证据…":"Checking event evidence…"}</p>:<>
        {d.status!=="VERIFIED" && <p className="warn-text">{d.status==="DECLARED"?
          (zh?"外部声明的时间与观测，文件摘要已核对。":"Declared external observations. File digest checked.") :
          (zh?"证据受限，未核验部分不绘制。":"Evidence limited. Unverified series omitted.")+" "+d.status}</p>}
        {!!d.invalid && <p>{zh?"已排除无效盘口 ":"Invalid books excluded "}{d.invalid}</p>}
        {!!d.omitted?.length && <p className="small muted">
          {zh?"以下序列仅在图中省略，原始研究资料已保留。":"Omitted from the chart only. Original evidence is retained."}{" "}
          {d.omitted.map(i=>i.name+" ("+i.reason+")").join(" · ")}
        </p>}
        {typed && <p>{d.side || label(d.anchor,zh)} · {d.at_ns} ns</p>}
        <Single key={d.event_id} data={d} zh={zh}/>
        <Comparison data={d} zh={zh}/>
      </>}
  </section>;
}
