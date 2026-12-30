import type { RunRow } from "../../api";
import { t, utc, type Language } from "../../i18n";

export function RunTable({
  language,
  runs,
  onOpen,
}: {
  language: Language;
  runs: RunRow[];
  onOpen: (taskId: string) => void;
}) {
  return (
    <div className="table-wrap">
      <table>
        <caption className="visually-hidden">{t(language, "runs")}</caption>
        <thead>
          <tr>
            <th scope="col">{t(language, "runId")}</th>
            <th scope="col">strategy</th>
            <th scope="col">state</th>
            <th scope="col">outcome</th>
            <th scope="col">created (UTC)</th>
            <th scope="col">
              <span className="visually-hidden">{t(language, "open")}</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {runs.map((row) => (
            <tr key={row.task_id}>
              <td className="mono">{row.task_id}</td>
              <td>
                {row.strategy_id ?? "—"} {row.strategy_version ? `· ${row.strategy_version}` : ""}
              </td>
              <td>{row.state}</td>
              <td>{row.result_verdict ?? "—"}</td>
              <td>{utc(row.created_at_ns)}</td>
              <td>
                <button className="ghost" onClick={() => onOpen(row.task_id)}>
                  {t(language, "open")}
                </button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
