import { type ReactNode, useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  composeStrategy,
  registerDataset,
  registerTarget,
  researchDatasets,
  researchStrategies,
  researchTargets,
  type DatasetRow,
  type StrategyRow,
  type TargetRow,
} from "../../api";
import { t, type Language } from "../../i18n";

import { CoveragePreview, PredictionSegments, type Selection } from "./PredictionSegments";

const DATASET_PAGE_SIZE = 50;
const FORMATS = [
  "SYNTHETIC_SPOT_BOOK_JSONL",
  "SYNTHETIC_SPOT_OBSERVATION_JSONL",
  "NORMALIZED_MARKET_EVENT_JSONL",
  "NORMALIZED_MARKET_EVENT_PARQUET",
  "BINANCE_TRADES_ZIP",
  "BINANCE_AGG_TRADES_ZIP",
];

const DEFAULT_BINDING = {
  schema: "myrmeon-source-binding/1",
  alias: "book",
  venue: "sim",
  product: "SPOT",
  instrument: "BTCUSDT",
  channel: "BOOK_SNAPSHOT",
  schema_version: "synthetic-spot/1",
  required_fields: ["best_bid", "best_ask"],
  required_depth: 1,
  freshness_ns: 0,
  authorized_scope: "data:controlled:read",
};

function readFile(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error("FILE_READ_FAILED"));
    reader.onload = () => {
      const text = String(reader.result ?? "");
      const base64 = text.includes(",") ? text.slice(text.indexOf(",") + 1) : text;
      resolve(base64);
    };
    reader.readAsDataURL(file);
  });
}

export function CustomSetup({ language, blocked, onSubmit }: {
  language: Language;
  blocked: boolean;
  onSubmit: (submit: Record<string, unknown>, current: () => boolean) => Promise<void>;
}) {
  const revision = useRef(0);
  useEffect(() => () => { revision.current++; }, []);
  const queryClient = useQueryClient();
  const [fault, setFault] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [registered, setRegistered] = useState<{ dataset_id: string; alias: string; sha256: string } | null>(null);
  const [composed, setComposed] = useState<string | null>(null);
  const [target, setTarget] = useState<string | null>(null);
  const [datasetForm, setDatasetForm] = useState({
    dataset_id: "desk-book-v1", label: "Desktop uploaded book", format: FORMATS[0],
    provenance: "USER_PROVIDED", rules_version: "operator-declared/1",
    binding: JSON.stringify(DEFAULT_BINDING, null, 2),
  });
  const [strategyText, setStrategyText] = useState(() =>
    JSON.stringify({
      strategy_id: "desk-strategy", strategy_version: "v1",
      execution_scope: { venue: "sim", product: "SPOT", instrument: "BTCUSDT" },
      source_bindings: [DEFAULT_BINDING],
      component_plan: { plan_id: "raw-only", instances: [], edges: [], max_nodes: 8, max_depth: 4 },
      decision_triggers: ["BOOK_SNAPSHOT"], order_deadline_ns: 2_000_000_000,
      program: { schema: "myrmeon-strategy-ir/1", rules: [{ id: "observe", when: { kind: "ALWAYS" }, action: { kind: "NO_ORDER" } }] },
    }, null, 2));
  const [selection, setSelection] = useState<Selection>();
  const [diagnostic, setDiagnostic] = useState(false);
  const [settlement, setSettlement] = useState({available_at_ns: "", payout_per_share: "", evidence: ""});
  const [targetForm, setTargetForm] = useState({
    product: "SPOT", target_id: "desk-spot-v1", venue: "sim", instrument: "BTCUSDT", base: "BTC", quote: "USDT",
    capital: "500", fee_bps: "0",
  });
  const [submitForm, setSubmitForm] = useState({
    start_ns: "1700000000000000000", end_ns: "1700000100000000000", capital: "500",
  });
  const fileRef = useRef<HTMLInputElement | null>(null);

  const zh = language === "zh";
  const [search, setSearch] = useState("");
  const [query, setQuery] = useState("");
  const [offset, setOffset] = useState(0);
  const datasets = useQuery({
    queryKey: ["datasets", query, offset],
    queryFn: () => researchDatasets(query, offset, DATASET_PAGE_SIZE),
    retry: false,
    refetchOnWindowFocus: false,
  });
  const page = datasets.isSuccess ? datasets.data : undefined;
  useEffect(() => {
    if (page && offset > 0 && offset >= page.total) setOffset(0);
  }, [page, offset]);
  const filter = (value: string) => {
    setSearch(value);
    setQuery(value.trim());
    setOffset(0);
  };
  const strategies = useQuery({ queryKey: ["strategies"], queryFn: researchStrategies, retry: false });
  const targets = useQuery({ queryKey: ["targets"], queryFn: researchTargets, retry: false });

  const resetInput = () => {
    revision.current++;
    setRegistered(null);
    setSelection(undefined);
    setComposed(null);
    setDiagnostic(false);
    setFault(null);
    const version = revision.current;
    return () => revision.current === version;
  };

  const guard = async (label: string, action: (current: () => boolean) => Promise<void>) => {
    const version = revision.current;
    const current = () => revision.current === version;
    setFault(null);
    setBusy(label);
    try {
      await action(current);
    } catch (error) {
      if (current()) setFault(String(error));
    } finally {
      setBusy(null);
    }
  };

  const uploadDataset = () => {
    resetInput();
    return guard("dataset", async current => {
      const file = fileRef.current?.files?.[0];
      if (!file) throw new Error("选择要上传的数据文件（≤ 512 KiB）");
      if (file.size > 512 * 1024) throw new Error("文件超过 512 KiB；请由操作者登记后选择");
      const content_base64 = await readFile(file);
      if (!current()) return;
      const binding = JSON.parse(datasetForm.binding) as Record<string, unknown>;
      if (typeof binding.alias !== "string" || !binding.alias) throw new Error("BINDING_INVALID");
      const result = await registerDataset({ ...datasetForm, binding, content_base64 });
      if (!current()) return;
      if (result.dataset_id !== datasetForm.dataset_id) throw new Error("DATASET_IDENTITY_MISMATCH");
      setRegistered({ dataset_id: result.dataset_id, alias: binding.alias, sha256: result.sha256 });
      await queryClient.invalidateQueries({ queryKey: ["datasets"] });
    });
  };

  const validateStrategy = () =>
    guard("strategy", async current => {
      setComposed(null);
      const definition = JSON.parse(strategyText) as Record<string, unknown>;
      if (selection && JSON.stringify(definition.source_bindings) !== JSON.stringify(selection.source_bindings)) {
        throw new Error(language === "zh" ? "来源或时效已更改，请重新选择片段并预检。" : "Bindings changed. Reselect the segment to refresh coverage.");
      }
      if (registered && (!Array.isArray(definition.source_bindings) ||
          !definition.source_bindings.some(binding => binding.alias === registered.alias))) {
        throw new Error(language === "zh" ? "策略未引用已登记的来源别名。" : "The strategy must reference the registered source alias.");
      }
      const result = await composeStrategy(definition);
      if (!current()) return;
      setComposed(result.strategy_ref);
      await strategies.refetch();
    });

  const registerSimTarget = () =>
    guard("target", async current => {
      setTarget(null);
      const prediction = targetForm.product === "PREDICTION_CLAIM";
      if (!targetForm.fee_bps.trim()) throw new Error(t(language, "historicalFee"));
      const result = await registerTarget({
        target_id: targetForm.target_id,
        execution_scope: { venue: targetForm.venue, product: targetForm.product, instrument: targetForm.instrument },
        base: prediction ? targetForm.instrument : targetForm.base, quote: targetForm.quote, capital: targetForm.capital,
        ...(prediction && Object.values(settlement).some(Boolean) && {prediction_settlement: settlement}),
        fee_bps: Number(targetForm.fee_bps),
      });
      if (!current()) return;
      if (result.target_id !== targetForm.target_id) throw new Error("TARGET_IDENTITY_MISMATCH");
      setTarget(result.target_id);
      await targets.refetch();
    });

  const submitCustom = () =>
    guard("submit", async current => {
      if (!composed || !target || (!registered && !selection)) {
        throw new Error("先完成第 1–3 步：登记数据集、校验策略、登记模拟目标");
      }
      await onSubmit({
        strategy_ref: composed,
        target_id: target,
        datasets: selection?.datasets ?? [registered!],
        initial_capital: submitForm.capital,
        window: selection?.window ?? { start_ns: submitForm.start_ns, end_ns: submitForm.end_ns },
        ...(selection && {send_delay_ns: selection.send_delay_ns}),
      }, current);
    });

  const choose = (enabled: boolean, selected: boolean, apply: () => void) => (
    <button type="button" aria-pressed={selected} disabled={busy !== null || !enabled || selected}
      onClick={() => {
        revision.current++;
        setFault(null);
        apply();
      }}>
      {t(language, selected ? "selectedCatalogRow" : "useCatalogRow")}
    </button>
  );

  const table = (rows: ReactNode[][], headers: string[]) =>
    rows.length ? (
      <div className="table-wrap">
        <table>
          <thead>
            <tr>{headers.map((name) => <th key={name} scope="col">{name}</th>)}</tr>
          </thead>
          <tbody>
            {rows.map((cells, index) => (
              <tr key={index}>{cells.map((cell, column) => <td key={column}>{cell}</td>)}</tr>
            ))}
          </tbody>
        </table>
      </div>
    ) : null;

  return (
    <div className="custom-setup" onChangeCapture={() => { revision.current++; }}>
      {fault ? (
        <div className="fault" role="alert">
          <code>{fault}</code>
        </div>
      ) : null}
      <section>
        <h3>{t(language, "stepDataset")}</h3>
        <PredictionSegments language={language} disabled={!!busy}
          invalidate={resetInput} onSelect={data => {
          const instrument = data.source_bindings[0].instrument;
          const execution_scope = {venue: "polymarket", product: "PREDICTION_CLAIM", instrument};
          const plan = JSON.parse(strategyText);
          revision.current++;
          setStrategyText(JSON.stringify({...plan, execution_scope, source_bindings: data.source_bindings}, null, 2));
          setSelection(data);
          setDiagnostic(false);
          setRegistered(null);
          setTarget(null);
          setComposed(null);
          setSettlement({available_at_ns: "", payout_per_share: "", evidence: ""});
          setTargetForm({...execution_scope, base: instrument, quote: "pUSD", fee_bps: "", capital: "100",
            target_id: "pm-" + data.segment.segment_key!.slice(0, 20)});
          setSubmitForm({...data.window, capital: "100"});
          void queryClient.invalidateQueries({ queryKey: ["datasets"] });
        }} />
        {selection && <CoveragePreview data={selection} language={language} />}
        <div className="grid-2" onChangeCapture={resetInput}>
          <label className="field">
            <span>dataset_id</span>
            <input value={datasetForm.dataset_id} onChange={(event) => setDatasetForm({ ...datasetForm, dataset_id: event.target.value })} />
          </label>
          <label className="field">
            <span>{t(language, "label")}</span>
            <input value={datasetForm.label} onChange={(event) => setDatasetForm({ ...datasetForm, label: event.target.value })} />
          </label>
          <label className="field">
            <span>format</span>
            <select value={datasetForm.format} onChange={(event) => setDatasetForm({ ...datasetForm, format: event.target.value })}>
              {FORMATS.map((name) => <option key={name}>{name}</option>)}
            </select>
          </label>
          <label className="field">
            <span>provenance</span>
            <input value={datasetForm.provenance} onChange={(event) => setDatasetForm({ ...datasetForm, provenance: event.target.value })} />
          </label>
        </div>
        <label className="field">
          <span>binding JSON</span>
          <textarea onChangeCapture={resetInput} rows={8} value={datasetForm.binding} onChange={(event) => setDatasetForm({ ...datasetForm, binding: event.target.value })} />
        </label>
        <div className="toolbar">
          <input ref={fileRef} type="file" accept=".jsonl,.json,.parquet,.zip" aria-label={t(language, "dataFile")}
            onChange={resetInput} onClick={event => { resetInput(); event.currentTarget.value = ""; }} />
          <button type="button" onClick={uploadDataset} disabled={busy !== null}>
            {t(language, "registerDataset")}
          </button>
          {registered && <span className="ok-text small" title={registered.sha256}>
            {registered.dataset_id} · {registered.alias} · sha256 {registered.sha256.slice(0, 16)}…
          </span>}
        </div>
        <p className="muted small">{t(language, "registeredSpotHint")}</p>
        <form className="toolbar" role="search" onSubmit={event => { event.preventDefault(); filter(search); }}>
          <input type="search" maxLength={160} disabled={!!busy} value={search}
            aria-label={zh ? "搜索数据集" : "Search datasets"}
            placeholder={zh ? "编号、标签、标的或别名" : "ID, label, instrument or alias"}
            onChange={event => setSearch(event.target.value)} />
          <button type="submit" disabled={!!busy}>{zh ? "搜索" : "Search"}</button>
          {(query || search) && <button type="button" className="ghost" disabled={!!busy}
            onClick={() => filter("")}>{zh ? "清除搜索" : "Clear search"}</button>}
        </form>
        {datasets.isError ? <div className="fault" role="alert">
          {zh ? "无法读取数据集目录。" : "Could not load the dataset catalog."}{" "}
          <button type="button" disabled={datasets.isFetching} onClick={() => void datasets.refetch()}>
            {zh ? "重试" : "Retry"}
          </button>
        </div> : !page || (offset > 0 && offset >= page.total) ?
          <p role="status">{zh ? "正在读取数据集…" : "Loading datasets…"}</p> :
          !page.total ? <p role="status">{query
            ? (zh ? "没有匹配的数据集。" : "No matching datasets.")
            : (zh ? "尚未登记数据集。" : "No registered datasets.")}</p> :
          <div className="toolbar">
            <span role="status">{zh
              ? "第 " + (offset + 1) + "–" + (offset + page.datasets.length) + " 项，共 " + page.total + " 项"
              : "Datasets " + (offset + 1) + "–" + (offset + page.datasets.length) + " of " + page.total}</span>
            <button type="button" className="ghost" disabled={!!busy || offset === 0}
              onClick={() => setOffset(offset - DATASET_PAGE_SIZE)}>{zh ? "上一页" : "Previous datasets"}</button>
            <button type="button" className="ghost" disabled={!!busy || offset + DATASET_PAGE_SIZE >= page.total}
              onClick={() => setOffset(offset + DATASET_PAGE_SIZE)}>{zh ? "下一页" : "Next datasets"}</button>
          </div>}
        {table((page?.datasets ?? []).map((row: DatasetRow) => {
          const { dataset_id, alias, sha256 } = row;
          const ready = row.product === "SPOT" && row.availability === "LOCAL_AVAILABLE" &&
            !!alias && !!sha256 && /^[0-9a-f]{64}$/.test(sha256);
          return [dataset_id, row.label ?? "", row.instrument ?? "", alias ?? "", row.channel ?? "", row.availability ?? "", row.provenance ?? "",
            choose(ready, registered?.dataset_id === dataset_id && registered?.sha256 === sha256, () => {
              if (!ready) return;
              resetInput();
              setRegistered({ dataset_id, alias, sha256 });
              if (selection) setTarget(null);
            })];
        }), ["dataset", t(language, "label"), "instrument", "alias", "channel", "availability", "provenance", ""])}
      </section>

      <section>
        <h3>{t(language, "stepStrategy")}</h3>
        <textarea rows={14} value={strategyText} onChange={(event) => {setComposed(null); setStrategyText(event.target.value);}} />
        <div className="toolbar">
          <button type="button" onClick={validateStrategy} disabled={busy !== null}>{t(language, "validateStrategy")}</button>
          {composed && <span className="ok-text small" title={composed}>ref {composed.slice(0, 16)}…</span>}
        </div>
        {table((strategies.data?.strategies ?? []).map((row: StrategyRow) => {
          const ref = row.strategy_ref;
          const ready = !!registered && row.product === "SPOT" && row.source_alias === registered.alias &&
            !!ref && /^[0-9a-f]{64}$/.test(ref);
          return [row.strategy_id ?? "", row.strategy_version ?? "", (row.manifest_digest ?? "").slice(0, 12),
            <span title={ref ?? ""}>{ref?.slice(0, 16)}</span>,
            choose(ready, !!ref && composed === ref, () => { if (ready) setComposed(ref); })];
        }), ["strategy", "version", "manifest", "ref", ""])}
      </section>

      <section>
        <h3>{t(language, "stepTarget")}</h3>
        <label className="field">product<select value={targetForm.product} onChange={event => {
          setTarget(null);
          const product = event.target.value;
          setTargetForm(product === "SPOT"
            ? {...targetForm, product, target_id: "desk-spot-v1", venue: "sim", instrument: "BTCUSDT", base: "BTC", quote: "USDT", fee_bps: "0"}
            : {...targetForm, product, target_id: "desk-prediction-v1", venue: "polymarket", instrument: "", base: "", quote: "pUSD", fee_bps: ""});
        }}><option>SPOT</option><option>PREDICTION_CLAIM</option></select></label>
        {targetForm.product === "PREDICTION_CLAIM" && <>
          <p>{t(language, "settlementHelp")}</p>
          <div className="grid-3">{Object.entries(settlement).map(([key, value]) =>
            <label className="field" key={key}>{key}<input value={value} onChange={event => {
              setTarget(null);
              setSettlement({...settlement, [key]: event.target.value});
            }} /></label>)}</div>
        </>}
        <div className="grid-3">
          {(["target_id", "venue", "instrument", "base", "quote", "capital"] as const).map((key) => (
            <label className="field" key={key}>
              <span>{key}</span>
              <input disabled={targetForm.product === "PREDICTION_CLAIM" && ["venue", "base", "quote"].includes(key)}
                value={targetForm.product === "PREDICTION_CLAIM" && key === "base" ? targetForm.instrument : targetForm[key]}
                onChange={(event) => {setTarget(null); setTargetForm({ ...targetForm, [key]: event.target.value });}} />
            </label>
          ))}
          <label className="field">
            <span>{targetForm.product === "SPOT" ? "fee_bps" : t(language, "historicalFee")}</span>
            <input type="number" min={0} max={10000} value={targetForm.fee_bps} onChange={(event) => {setTarget(null); setTargetForm({ ...targetForm, fee_bps: event.target.value });}} />
          </label>
        </div>
        <div className="toolbar">
          <button type="button" onClick={registerSimTarget} disabled={busy !== null}>{t(language, "registerTarget")}</button>
          {target ? <span className="ok-text small">{target}</span> : null}
        </div>
        {table((targets.data?.targets ?? []).map((row: TargetRow) => [
          row.target_id, row.venue ?? "", row.product ?? "", row.instrument ?? "",
          choose(!selection && row.product === "SPOT", target === row.target_id, () => setTarget(row.target_id))]),
          ["target", "venue", "product", "instrument", ""])}
      </section>

      <section>
        <h3>{t(language, "stepSubmit")}</h3>
        {registered && composed && target && <p className="small">
          {registered.dataset_id} · <code title={composed}>ref {composed.slice(0, 16)}…</code> · {target}
        </p>}
        <div className="grid-3">
          <label className="field">
            <span>start_ns</span>
            <input readOnly={!!selection} value={submitForm.start_ns} onChange={(event) => setSubmitForm({ ...submitForm, start_ns: event.target.value })} />
          </label>
          <label className="field">
            <span>end_ns</span>
            <input readOnly={!!selection} value={submitForm.end_ns} onChange={(event) => setSubmitForm({ ...submitForm, end_ns: event.target.value })} />
          </label>
          <label className="field">
            <span>initial_capital</span>
            <input value={submitForm.capital} onChange={(event) => setSubmitForm({ ...submitForm, capital: event.target.value })} />
          </label>
        </div>
        <div className="toolbar">
          {!!selection?.coverage.issues.length && <label><input type="checkbox" checked={diagnostic} onChange={e => setDiagnostic(e.target.checked)} />
            {language === "zh" ? "仅作诊断回放，保留原生质量检查" : "Diagnostic replay only, subject to native quality checks"}</label>}
          <button type="button" onClick={submitCustom} disabled={blocked || busy !== null || !composed || !target || (!registered && !selection) || (!!selection?.coverage.issues.length && !diagnostic)}>
            {t(language, "submitCustom")}
          </button>
          {busy ? <span className="muted small" role="status">{busy}…</span> : null}
        </div>
      </section>
    </div>
  );
}
