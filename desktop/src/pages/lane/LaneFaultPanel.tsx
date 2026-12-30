import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { laneFaults, type LaneFault } from "../../api";
import { t, type Language } from "../../i18n";

type Props = { laneId: string; language: Language };

function FaultList({ title, rows, zh }: { title: string; rows: LaneFault[]; zh: boolean }) {
  return <>
    <strong>{title}</strong>
    {!rows.length ? <p className="muted">{zh ? "未读取到相关记录。" : "No matching records read."}</p> :
      <ol className="small" style={{ maxHeight: 240, overflow: "auto" }}>
        {rows.slice(0, 30).map(row => {
          const time = new Date(Number(BigInt(row.observed_at_ns) / 1_000_000n)).toISOString();
          return <li key={row.event_id}>
            <time dateTime={time} title={row.observed_at_ns + " ns"}>{time.replace("T", " ").replace("Z", " UTC")}</time>
            {" · "}{row.source}{" · "}{row.phase}{" · "}{row.kind}
            <div>{row.reason}{" · "}<code>{row.event_id}</code></div>
          </li>;
        })}
      </ol>}
  </>;
}

export function LaneFaultSnapshot({ laneId, language }: Props) {
  const zh = language === "zh";
  const { data, isFetching, isPending, isError, refetch } = useQuery({
    queryKey: ["lane-faults", laneId],
    queryFn: async ({ signal }) => {
      // Tauri can finish after the user closes or switches lanes. Discard that result.
      const snapshot = await laneFaults(laneId);
      signal.throwIfAborted();
      return snapshot;
    },
    retry: false, gcTime: 0, refetchOnMount: "always",
    refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  if (isFetching || isPending) return <p role="status">{t(language, "loading")}</p>;
  return <>
    <button type="button" className="ghost" onClick={() => void refetch()}>
      {zh ? "刷新诊断" : "Refresh diagnostics"}
    </button>
    {isError || !data ? <p role="alert">{zh ? "诊断读取失败，请刷新重试。" : "Could not read diagnostics. Refresh to retry."}</p> :
      <>
        <p>{data.mode} · {data.scope} · {data.logical_run} · {zh ? `已读取 ${data.files_read} 个文件` : `Files read ${data.files_read}`}</p>
        {data.partial && <p role="alert" className="warn-block">{zh
          ? "诊断记录不完整，可能遗漏故障。" : "Incomplete diagnostics. Some faults may be missing."}</p>}
        <FaultList title={zh ? "本次运行" : "This run"} rows={data.run} zh={zh} />
        <FaultList title={zh ? "共享故障（未归属到具体运行）" : "Shared faults (no run assigned)"} rows={data.shared} zh={zh} />
      </>}
  </>;
}

export function LaneFaultPanel(props: Props) {
  const [open, setOpen] = useState(false);
  const zh = props.language === "zh";
  return <details className="readonly-strip" style={{ overflowWrap: "anywhere" }}
    onToggle={event => setOpen(event.currentTarget.open)}>
    <summary>{zh ? "当前已准备运行的故障诊断" : "Fault diagnostics for the current prepared run"}</summary>
    <p className="muted">{zh ? "只读快照，独立于所选历史记录。每组最多显示最近 30 条。"
      : "Read-only snapshot, independent of the selected saved history. Up to 30 recent records per group."}</p>
    {open && <LaneFaultSnapshot {...props} />}
  </details>;
}
