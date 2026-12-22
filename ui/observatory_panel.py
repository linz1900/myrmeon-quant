"""Observed local agent activity, storage, and service diagnostics."""
from __future__ import annotations

from datetime import datetime, timezone

import streamlit as st

import backtest_client as mcp
from localization import tr
from research_panel import report_error
from run_instances import sources
from workbench_common import optional, read_table, realized_performance_rows, selection, t, time_ns
from workspace_panel import MODES, Workspace, mapping, objects, research_enabled, runtime_timeline


_LAYOUT_RESET = st.components.v2.component(
    "myrmeon_reset_layout",
    html='<button type="button"></button><span role="status"></span>',
    css="""button {
        font: 13px 'Segoe UI', sans-serif; color: #f0f1f2; background: #1e2124;
        border: 1px solid #40464c; border-radius: 5px; min-height: 34px; padding: 5px 11px; cursor: pointer;
    }
    button:hover { border-color: #f6aa36; }
    button:focus-visible { outline: 2px solid #f6aa36; outline-offset: 2px; }
    span { color: #b9bfc6; font: 13px 'Segoe UI', sans-serif; margin-inline-start: 10px; }""",
    js="""export default function ({parentElement, data}) {
        const button = parentElement.querySelector("button");
        const status = parentElement.querySelector("span");
        button.textContent = data.button;
        button.onclick = () => {
            try {
                Object.keys(localStorage).filter(key => key.startsWith("myrmeon:trade-layout:"))
                    .forEach(key => localStorage.removeItem(key));
                status.textContent = data.done;
            } catch {
                status.textContent = data.unavailable;
            }
        };
    }""",
)


def agents_page(catalog, creator, attribution, status_text, mode_text):
    st.title(t("代理", "Agents"), anchor=False)
    linked = attribution(list(catalog.native.values()))
    rows, approvals = [], []
    for instance in catalog.native.values():
        record = creator(instance.row)
        observer = linked.get(instance.key)
        version = f"{instance.strategy} · {instance.row['strategy_version']}"
        if record:
            rows.append((record.get("display_name"), t("由 Parent 标注的创建者", "Parent-attributed creator"),
                         version, mode_text(instance.source.mode), observer[1] if observer else None))
            approvals.append((record.get("display_name"), record.get("approved_by"), version, instance.scope))
        manager = instance.row.get("management_principal")
        if manager:
            rows.append((manager, t("登记的管理主体", "Registered management principal"),
                         version, mode_text(instance.source.mode), observer[1] if observer else None))
    st.caption(t("此页显示 Myrmeon 可观测的主体和本机任务。外部代理是否在线未核实。",
                 "This view shows observable principals and local tasks. External agent presence is unverified."))
    if rows:
        read_table((t("主体", "Principal"), t("关系", "Relationship"), t("策略 / 版本", "Strategy / Version"),
                    t("模式", "Mode"), t("关联任务", "Linked task")), list(dict.fromkeys(rows)))
    if approvals:
        with st.expander(t("已记录的创建者审批", "Recorded creator attestations")):
            read_table((t("创建者", "Creator"), t("审批主体", "Approver"), t("版本", "Version"),
                        t("控制范围", "Scope")), list(dict.fromkeys(approvals)))
    st.subheader(t("本机任务", "Local tasks"), anchor=False)
    if not research_enabled():
        st.caption(t("当前没有可读取的本机任务身份。", "No local task identity is available."))
        return
    try:
        activity = mcp.request("get_local_activity", timeout=15)
    except mcp.BacktestError as error:
        report_error(error)
        return
    st.caption(f"{t('当前授权主体', 'Authorized principal')}  {activity['principal']}")
    read_table((t("类型", "Type"), t("策略", "Strategy"), t("状态", "Status"), t("最后记录", "Last recorded"),
                t("任务编号", "Task ID")),
               [(t("回测", "Backtest") if row.get("task_type") == "BACKTEST" else t("策略部署", "Strategy installation"),
                 row.get("strategy_id"), status_text(row["state"]), time_ns(row.get("updated_at_ns") or row.get("created_at_ns")),
                 row.get("task_id")) for row in objects(activity.get("tasks"))],
               "当前范围暂无记录。")
    with st.expander(t("当前权限", "Current grants")):
        scope_labels = {
            "research": ("研究", "Research"), "data": ("数据", "Data"), "deploy": ("部署", "Deploy"),
            "capital": ("资本授权", "Capital"), "control": ("控制", "Control"),
        }
        scopes = ", ".join(t(*scope_labels.get(value, (value, value))) for value in activity.get("granted_scopes", []))
        read_table((t("项目", "Field"), t("详情", "Details")), [
            (t("有效权限范围", "Effective scopes"), scopes),
            (t("此次读取所用授权到期", "Expiry of the grant used for this read"),
             time_ns(activity.get("authorization_expires_at_ns"))),
        ])


def size_text(value):
    if type(value) not in (int, float):
        return None
    size = float(value)
    units = ("B", "KiB", "MiB", "GiB", "TiB")
    for unit in units[:-1]:
        if abs(size) < 1024:
            return f"{size:,.1f} {unit}" if unit != "B" else f"{size:,.0f} B"
        size /= 1024
    return f"{size:,.1f} {units[-1]}"


def storage_view():
    if not research_enabled():
        st.caption(t("当前没有可用的数据读取授权。", "A data read grant is unavailable."))
        return
    try:
        report = mcp.request("get_storage_usage", timeout=30)
    except mcp.BacktestError as error:
        if error.code == "STORAGE_UNAVAILABLE":
            st.info(t("当前本机存储清单不可用。", "The local storage inventory is unavailable."))
        else:
            report_error(error)
        return
    rows = []
    kinds = {
        "raw": ("原始行情", "Raw market archives"), "normalized": ("标准化行情", "Normalized market archives"),
        "journal": ("交易日志", "Journal"), "results": ("研究结果", "Research results"),
    }
    for kind, data in mapping(report.get("storage")).items():
        rate, free = data.get("net_growth_bytes_per_s"), data.get("free_bytes")
        estimated_days = free / rate / 86_400 if type(rate) in (int, float) and rate > 0 and type(free) is int else None
        row = (t(*kinds.get(kind, (kind, kind))), size_text(data.get("bytes")), data.get("files"), size_text(free),
               f"{size_text(rate)}/s" if rate is not None else None,
               f"{estimated_days:.1f} d" if estimated_days is not None else None,
               t(f"{data['retention_days']} 天", f"{data['retention_days']} days") if data.get("retention_days") else t("关闭", "Off"))
        rows.append(row)
    read_table((t("类别", "Category"), t("占用", "Size"), t("文件", "Files"), t("所在卷剩余", "Volume free"),
                t("净增长", "Net growth"), t("按此速率预计余量", "Remaining at this rate"), t("封存保留", "Retired retention")), rows)
    sample = report.get("sampled_unix_s")
    if type(sample) in (float, int):
        stamp = datetime.fromtimestamp(sample, timezone.utc)
        st.caption(t("采样时间", "Sampled") + f"  {stamp:%Y-%m-%d %H:%M:%S} UTC")
    st.caption(t("剩余容量按所在卷显示。保留规则只作用于已封存归档。",
                 "Free space is reported per volume. Retention applies only to retired archives."))


def diagnostics_view(status_text, mode_text):
    records = []
    for mode in MODES:
        configured = optional(lambda: sources(Workspace(mode)), quiet=True) or []
        for source in configured:
            if source.config.control_path is None:
                continue
            records.append((source, Workspace(mode, source.config)))
    if not records:
        st.caption(t("没有可验证的本机运行来源。", "No verifiable local runtime source is configured."))
        return

    def label(index):
        source, _ = records[index]
        return f"{mode_text(source.mode)} · {source.label or source.config.control_path.stem}"

    selected = selection(st.selectbox, t("观测来源", "Observation source"), range(len(records)),
                         key="diagnostic-source", format_func=label)
    source, workspace = records[selected]
    historical = st.button(t("按需核算历史损益", "Calculate historical P&L"), key="diagnostic-pnl")
    report = optional(lambda: workspace.status(historical_performance=historical))
    if report is None:
        return
    condition = lambda value: t("是", "Yes") if value is True else t("否", "No") if value is False else None
    if report.get("gateway_stopped") is True:
        st.error(tr("发送已停止") + " · STOP")
    if report.get("economic_restore_complete") is False:
        st.warning(tr("恢复中"))
    service_rows = [
        (t("交易服务", "Trading Service"), t("有回应", "Responded")),
        (t("经济恢复完成", "Economic state restored"), condition(report.get("economic_restore_complete"))),
        (t("发送已停止", "Order sending stopped"), condition(report.get("gateway_stopped"))),
        (t("Journal 写入阻塞", "Journal write blocked"), condition(report.get("journal_backpressure"))),
        (t("最近状态原因", "Last status reason"), report.get("restore_reason") or report.get("recovery_reason")),
    ]
    read_table((t("诊断项", "Check"), t("观测结果", "Observation")), service_rows)
    for performance in objects(report.get("strategy_performance")):
        with st.expander(t("策略损益", "Strategy P&L") + f" · {performance.get('strategy', '')}"):
            rows = realized_performance_rows(performance)
            if rows:
                read_table((t("项目", "Field"), t("读数", "Value")), rows)
            else:
                st.caption(" · ".join(performance.get("unavailable_reasons", [])))
    native = optional(lambda: runtime_timeline(workspace), quiet=True)
    if native and native.records:
        st.subheader(t("近期恢复记录", "Recent recovery observations"), anchor=False)
        read_table((t("时间", "Time"), t("事件", "Event"), t("原因", "Reason")),
                   [(time_ns(row.get("observed_at_ns")),
                     row.get("status") or row.get("type") or row.get("kind"),
                     row.get("reason")) for row in native.records])
    with st.expander(t("运行诊断字段", "Runtime fields")):
        fields = ("scope", "mode", "reader_sources", "restore_reason", "recovery_reason",
                  "journal_backpressure", "journal_flush_pending", "routed", "persisted", "drained",
                  "economic_restore_complete", "gateway_stopped")
        read_table((t("字段", "Field"), t("读数", "Value")),
                   [(field, report[field]) for field in fields if field in report and isinstance(report[field], (str, int, bool))])


def settings_page(status_text, mode_text):
    st.title(t("设置", "Settings"), anchor=False)
    sections = (("外观", "Appearance"), ("存储", "Storage"), ("诊断", "Diagnostics"))
    chosen = selection(st.segmented_control, t("设置分区", "Settings section"), sections,
                       key="settings-section", format_func=lambda row: t(*row), label_visibility="collapsed") or sections[0]
    if chosen[1] == "Storage":
        storage_view()
    elif chosen[1] == "Diagnostics":
        diagnostics_view(status_text, mode_text)
    else:
        st.caption(t("语言可在右上角切换；图表与记录统一使用 UTC。", "Switch language at the top right. Charts and records use UTC."))
        with st.container():
            st.write(t("图表布局", "Chart layout"))
            _LAYOUT_RESET(data={"button": t("重置已保存布局", "Reset saved layouts"),
                                "done": t("已清除布局。下次打开图表时使用默认布局。",
                                          "Saved layouts cleared. Default layout applies when the chart opens."),
                                "unavailable": t("浏览器不允许写入偏好。", "The browser does not allow preference storage.")},
                          key="settings-reset-layout")
