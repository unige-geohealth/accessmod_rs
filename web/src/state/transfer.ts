// Process state of an upload followed by a command (project.create,
// dataset.import): an explicit state machine, driven by the click handler
// that starts it, never by an effect.
import { useI18n } from "@accessmod/ui/i18n";
import { useCallback, useReducer } from "react";
import { api, issuesOf } from "../api/client";
import type { TaskRef } from "../api/tasks";
import type { Api } from "../generated/types";
import { jobPanel } from "./job-panel";
import { byteSize } from "./size";

export type Transfer =
  | { state: "idle" }
  | { state: "uploading"; fraction: number }
  | { state: "processing"; task: TaskRef | null }
  | { state: "done" }
  | { state: "failed"; issues: string[] };

export type TransferMessage =
  | { type: "start" }
  | { type: "progress"; fraction: number }
  | { type: "uploaded" }
  | { type: "queued"; task: TaskRef }
  | { type: "done" }
  | { type: "failed"; issues: string[] }
  | { type: "reset" };

export const IDLE: Transfer = { state: "idle" };

export function updateTransfer(state: Transfer, message: TransferMessage): Transfer {
  switch (message.type) {
    case "start":
      return busy(state) ? state : { state: "uploading", fraction: 0 };
    case "progress":
      return state.state === "uploading" ? { state: "uploading", fraction: Math.min(1, Math.max(0, message.fraction)) } : state;
    case "uploaded":
      return state.state === "uploading" ? { state: "processing", task: null } : state;
    case "queued":
      return state.state === "processing" ? { state: "processing", task: message.task } : state;
    case "done":
      return busy(state) ? { state: "done" } : state;
    case "failed":
      // Once its job is queued, the job's end is notified, a failure too
      // (docs/ui.md, "Notifications"): nothing more to say here.
      if (state.state === "processing" && state.task !== null) return IDLE;
      return busy(state) ? { state: "failed", issues: message.issues } : state;
    case "reset":
      return busy(state) ? state : IDLE;
  }
}

/** Uploads started in this window, numbering each for the job panel. */
let uploads = 0;

export const busy = (t: Transfer) => t.state === "uploading" || t.state === "processing";

export type UploadCheck =
  | { kind: "limit"; total: number; limit: number }
  | { kind: "disk"; total: number; required: number; free: number };

/**
 * Pre-flight check of a file selection against the server's upload limit and
 * free disk space (staging + unpacking/importing requires roughly 2x the size).
 */
export function checkUpload(totalBytes: number, limits: Api.UploadLimits): UploadCheck | null {
  if (limits.max_bytes != null && totalBytes > limits.max_bytes) {
    return { kind: "limit", total: totalBytes, limit: limits.max_bytes };
  }
  const required = totalBytes * 2;
  if (limits.free_disk_bytes != null && required > limits.free_disk_bytes) {
    return { kind: "disk", total: totalBytes, required, free: limits.free_disk_bytes };
  }
  return null;
}

function formatMessage(template: string, ...args: string[]): string {
  let i = 0;
  return template.replace(/%s/g, () => args[i++] ?? "");
}

/**
 * A transfer and the function starting one: upload `files`, then run
 * `command` on the upload; it tells `queued` the task it queued (whose
 * end is notified). The job panel follows the upload, then that task.
 */
export function useTransfer() {
  const { t } = useI18n();
  const [state, dispatch] = useReducer(updateTransfer, IDLE);
  const start = useCallback(async (files: File[], command: (upload: Api.Upload, queued: (task: TaskRef) => void) => Promise<unknown>) => {
    const totalBytes = files.reduce((sum, file) => sum + file.size, 0);
    if (totalBytes > 0) {
      try {
        const limits = await api.uploadLimits();
        const refusal = checkUpload(totalBytes, limits);
        if (refusal !== null) {
          const message =
            refusal.kind === "limit"
              ? formatMessage(t("upload.exceeds_limit"), byteSize(refusal.total), byteSize(refusal.limit))
              : formatMessage(t("upload.insufficient_disk"), byteSize(refusal.free), byteSize(refusal.required), byteSize(refusal.total));
          dispatch({ type: "start" });
          dispatch({ type: "failed", issues: [message] });
          return;
        }
      } catch {
        // Fall through to the upload itself if the pre-flight probe fails.
      }
    }
    dispatch({ type: "start" });
    // The upload and then its job show in the job panel too.
    const number = ++uploads;
    jobPanel.dispatch({ type: "upload", upload: number });
    try {
      const upload = await api.upload(files, (fraction) => {
        dispatch({ type: "progress", fraction });
        jobPanel.dispatch({ type: "progress", upload: number, fraction });
      });
      dispatch({ type: "uploaded" });
      await command(upload, (task) => {
        dispatch({ type: "queued", task });
        jobPanel.dispatch({ type: "follow", task, upload: number });
      });
      dispatch({ type: "done" });
    } catch (error) {
      // Refused before any job: the form says why, the panel closes.
      jobPanel.dispatch({ type: "drop", upload: number });
      dispatch({ type: "failed", issues: issuesOf(error, t) });
    }
  }, [t]);
  // A command on no upload (an export, an archive): straight to processing.
  const run = useCallback(async (command: (queued: (task: TaskRef) => void) => Promise<unknown>) => {
    dispatch({ type: "start" });
    dispatch({ type: "uploaded" });
    try {
      await command((task) => {
        dispatch({ type: "queued", task });
        jobPanel.dispatch({ type: "follow", task });
      });
      dispatch({ type: "done" });
    } catch (error) {
      dispatch({ type: "failed", issues: issuesOf(error, t) });
    }
  }, [t]);
  const reset = useCallback(() => dispatch({ type: "reset" }), []);
  return { state, start, run, reset };
}
