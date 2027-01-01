import { useEffect, useRef, useState } from "react";
import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { captureTrash, manageCapture } from "../../api";
import type { Dataset } from "../../marketOverview";
import type { Translate } from "./RecordingShared";

type Request = Parameters<typeof manageCapture>[0];
type Action = Request["action"];
type Identity = Omit<Request, "action">;
const notices = {
  TRASH: ["已移到回收站。文件仍占用磁盘空间。", "Moved to Trash. Files still use disk space."],
  RESTORE: ["录制已恢复到资料库。", "Recording restored to the library."],
  PURGE: ["已彻底删除录制文件。", "Recording files permanently deleted."],
  CAPTURE_CHANGED: ["录制记录已变更，请核对后再操作。", "Recording changed. Review the new details."],
  CAPTURE_BUSY: ["录制正在使用，请稍后重试。", "Recording in use. Try again later."],
  CAPTURE_UNAVAILABLE: ["未能确认结果，请核对资料库和回收站。", "Outcome unconfirmed. Check the library and Trash."],
} as const;

const trashKey = ["capture-trash"];
const mutationKey = ["capture-manage"];

export function useCaptureManagement(active: boolean, trashed: boolean, close: () => void) {
  const client = useQueryClient();
  const enabled = active && trashed;
  const [notice, setNotice] = useState<keyof typeof notices>();
  useEffect(() => setNotice(undefined), [trashed]);
  const list = useQuery({
    queryKey: trashKey, enabled, retry: false, gcTime: 0,
    queryFn: async () => {
      const result = await captureTrash();
      if (!Array.isArray(result?.items) || !result.items.every(row =>
        row && captureIdentity(row) && typeof row.instrument === "string" && typeof row.source_id === "string"
        && Array.isArray(row.channels) && row.channels.every(channel => typeof channel === "string"))) {
        throw Error("CAPTURE_UNAVAILABLE");
      }
      return result;
    },
    networkMode: "always", refetchOnWindowFocus: false, meta: { autoRefresh: enabled },
  });
  const submitted = useRef(false);
  const busy = useIsMutating({ mutationKey }) > 0;
  const update = useMutation({
    mutationKey, networkMode: "always", retry: false,
    mutationFn: async (input: Request) => {
      if ((await manageCapture(input)).ok !== true) throw Error("CAPTURE_UNAVAILABLE");
    },
    onSuccess: (_, input) => setNotice(input.action),
    onError: error => {
      const code = (error as { code?: string })?.code;
      setNotice(code === "CAPTURE_CHANGED" || code === "CAPTURE_BUSY" ? code : "CAPTURE_UNAVAILABLE");
    },
    onSettled: async () => {
      close();
      try {
        await Promise.all([client.invalidateQueries({ queryKey: trashKey }),
          client.invalidateQueries({ queryKey: ["market-overview"] })]);
      } finally {
        submitted.current = false;
      }
    },
  });
  return {
    items: enabled && !list.isError ? list.data?.items ?? [] : [],
    loading: enabled && list.isPending, incomplete: enabled && list.isError,
    notice: notice && notices[notice], busy,
    submit(request: Request) {
      if (busy || submitted.current || (request.action === "TRASH") === trashed) return;
      submitted.current = true;
      setNotice(undefined);
      update.mutate(request);
    },
  };
}

export function captureIdentity(row: Dataset): Identity | undefined {
  const { key, revision, capture_id } = row;
  if (row.kind !== "capture" || row.recording !== false ||
      !key || !/^[a-f0-9]{64}$/.test(key) || !revision || !/^[a-f0-9]{64}$/.test(revision) ||
      !capture_id || !/^[a-f0-9]{32}$/.test(capture_id)) return;
  return { key, revision, capture_id };
}

export function CaptureManagement({ row, identity, trashed, controls, tr }: {
  row: Dataset; identity: Identity; trashed: boolean; controls: ReturnType<typeof useCaptureManagement>; tr: Translate;
}) {
  const [confirm, setConfirm] = useState<Action>();
  const actions = {
    TRASH: tr("移到回收站", "Move to Trash"),
    RESTORE: tr("恢复录制", "Restore recording"),
    PURGE: tr("彻底删除", "Delete permanently"),
  };
  const descriptions = {
    TRASH: tr("此录制可从回收站恢复。移入回收站不会释放磁盘空间。",
      "You can restore this recording from Trash. Moving it there does not free disk space."),
    RESTORE: tr("将此录制移回资料库，不会重新开始录制。", "Return this recording to the library without restarting it."),
    PURGE: tr("将从磁盘彻底删除此录制的文件以释放空间。此操作无法撤销。",
      "Permanently delete this recording’s files to free disk space. This cannot be undone."),
  };
  const submitLabels = {
    TRASH: tr("确认移到回收站", "Confirm move to Trash"),
    RESTORE: tr("确认恢复", "Confirm restore"),
    PURGE: tr("确认彻底删除", "Confirm permanent deletion"),
  };
  const choose = (action: Action) => <button type="button" data-capture-action={action} className="ghost"
    disabled={controls.busy} onClick={() => setConfirm(action)}>{actions[action]}</button>;
  if (!confirm) return <div className="library-actions">
    {trashed ? <>{choose("RESTORE")}{choose("PURGE")}</> : choose("TRASH")}
  </div>;
  return <div className="import-confirm" role="group" aria-label={actions[confirm]}>
    <p><strong>{row.instrument}</strong> · {row.source_id} · {identity.capture_id}
      {row.recorded_bytes != null && " · " + row.recorded_bytes.toLocaleString() + " B"}</p>
    <p>{descriptions[confirm]}</p>
    <button type="button" className="ghost" disabled={controls.busy} onClick={() => setConfirm(undefined)}>{tr("取消", "Cancel")}</button>
    <button type="button" className={confirm === "RESTORE" ? "primary" : "danger"} data-capture-confirm={confirm}
      disabled={controls.busy} onClick={() => controls.submit({ ...identity, action: confirm })}>{submitLabels[confirm]}</button>
  </div>;
}
