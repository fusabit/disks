// The only way the UI talks to the backend. The UI sends operations; it
// never builds commands. In a plain browser (demo data) nothing here is
// available and every change is disabled.

import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { AppInfo, ApplyReport, CheckResult, FsKey, FsLimits, Inventory, NameCheck, NewFs, NewPlacement, Operation, PendingMove, Plan, Simplified } from "./types";

export const inApp = isTauri();

export const api = {
  listQuick: () => invoke<Inventory>("list_disks_quick"),
  list: () => invoke<Inventory>("list_disks"),
  plan: (ops: Operation[]) => invoke<Plan>("plan_operations", { ops }),
  /** The queue with `op` added and earlier changes it makes pointless removed. */
  queueAdd: (ops: Operation[], op: Operation) => invoke<Simplified>("queue_add", { ops, op }),
  /** The queue without the new partition queued at `step`. */
  queueRemoveCreated: (ops: Operation[], step: number) => invoke<Simplified>("queue_remove_created", { ops, step }),
  checkName: (fs: NewFs, name: string) => invoke<NameCheck>("check_name", { fs, name }),
  /** Core's rename rules for a partition with file system `fs`. */
  checkRename: (fs: FsKey, name: string, unread = false) => invoke<NameCheck>("check_rename", { fs, name, unread }),
  /** Every file system New Partition and Format offer, with its sizes. */
  fsLimits: () => invoke<FsLimits[]>("new_fs_limits"),
  /** Where a new partition can go in a free region (core's `new_placement`). */
  newPlacement: (offset: number, size: number) => invoke<NewPlacement | null>("new_placement", { offset, size }),
  check: (disk: string, partition: string | null) => invoke<CheckResult>("check_for_errors", { disk, partition }),
  apply: (ops: Operation[]) => invoke<ApplyReport>("apply_operations", { ops }),
  /** "Stop after this step" while Apply runs. */
  stopAfterStep: () => invoke<void>("stop_after_step"),
  /** Stop a running check for errors (read-only: at once). */
  stopCheck: () => invoke<void>("stop_check"),
  interruptedMoves: () => invoke<PendingMove[]>("interrupted_moves"),
  resumeMove: (disk: string) => invoke<ApplyReport>("resume_move", { disk }),
  discardMove: (disk: string) => invoke<void>("discard_move", { disk }),
  info: () => invoke<AppInfo>("app_info"),
  /** Menu bar items: enabled, their text, and whether they are shown at
   *  all (items the selected partition's file system doesn't support are
   *  hidden). */
  setMenu: (enabled: Record<string, boolean>, labels?: Record<string, string>, visible?: Record<string, boolean>) =>
    invoke<void>("set_menu_state", { enabled, labels, visible }),
  /** Mount or unmount a partition now (not queued; no data changes).
   *  `inUse` lists apps that kept an unmount from happening. */
  setMounted: (disk: string, partition: string, mount: boolean) =>
    invoke<{ inUse: { partition: string; name: string; apps: string[] }[] }>("set_mounted", { disk, partition, mount }),
  /** Eject a whole disk now (every volume unmounted, the disk or image
   *  detached), like Finder. `inUse` lists apps that kept it from happening. */
  ejectDisk: (disk: string) =>
    invoke<{ inUse: { partition: string; name: string; apps: string[] }[] }>("eject_disk", { disk }),
  openLink: (which: "website" | "repository") => invoke<void>("open_link", { which }),
  /** Windows: the note, once, that the reader service could not be asked
   *  (partitions Windows can't read stay Unknown); null otherwise. */
  readerNote: () => invoke<string | null>("reader_note"),
  /** Windows: "Identify partition types": the helper (one UAC prompt)
   *  reads every unread partition's file system, kept until the app is
   *  closed. Returns how many partitions were read. */
  identifyPartitions: () => invoke<number>("identify_partitions"),
  /** Windows: the About window (on macOS the native menu opens it). */
  openAbout: () => invoke<void>("open_about"),
  /** Windows: the About page has loaded (the app's window test waits for it). */
  aboutReady: () => invoke<void>("about_ready"),
};

export interface Progress {
  step: number;
  total: number;
  summary: string;
  state: "running" | "done" | "failed";
  /** Bytes copied and verified so far while a partition is moved, of
   *  `bytes` (copy and verification together). */
  done?: number;
  bytes?: number;
}

/** macOS reports a disk change (plugged in, removed, mounted, unmounted,
 *  ejected). */
export function onDisksChanged(cb: () => void): void {
  if (inApp) void listen("disks-changed", () => cb());
}

export function onMenu(cb: (id: string) => void): void {
  if (inApp) void listen<string>("menu", (e) => cb(e.payload));
}

export function onProgress(cb: (p: Progress) => void): Promise<() => void> {
  return listen<Progress>("apply-progress", (e) => cb(e.payload));
}
