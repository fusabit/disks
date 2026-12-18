import "@fontsource/inter/400.css";
import "@fontsource/inter/500.css";
import "@fontsource/inter/600.css";
import "@fontsource/space-grotesk/500.css";
import "@fontsource/space-grotesk/700.css";
import "./styles.css";

import { api, inApp, onDisksChanged, onMenu } from "./api";
import { demoInventory } from "./demo";
import { h } from "./dom";
import { bestUsedFor, diskTitle, formatBytes, locationLabel, onWindows, protectionSummary, schemeLabel, setPlatform, UNALLOCATED } from "./format";
import { icon } from "./icons";
import { runIntro } from "./logo";
import { applyChanges, canMake, canMoveAtAll, checkForErrors, confirmDiscard, discardMoveDialog, formatDialog, loadFsLimits, mountNow, ejectNow, newPartitionDialog, newTableDialog, renameDialog, resizeDialog, resumeMoveDialog, snapStep } from "./actions";
import { currentTheme, initTheme, setThemePref, themeSwitch } from "./theme";
import { createMenuBar } from "./menubar";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { attachTooltip } from "./tooltip";
import type { ApfsContainer, ApfsVolume, Disk, DiskPreview, FsKey, FsKind, Inventory, NewFs, Operation, Partition, PendingMove, Plan, ResizeInfo, Supported } from "./types";
import { dialogOpen, openContextMenu, alertDialog, type MenuEntry } from "./ui";
import { loadViewPrefs, setShowIdentifiers, viewMenu } from "./view";

const APFS_TIP =
  "macOS shows each APFS container as its own virtual disk, so its number doesn't follow the partition order.";
const MIB = 1024 * 1024;

const appEl = document.getElementById("app")!;
const listEl = document.getElementById("disk-list")!;
const detailEl = document.getElementById("detail")!;
const queueEl = document.getElementById("queue")!;
const statusEl = document.getElementById("status")!;
const pillEl = document.getElementById("mode-pill")!;
const refreshBtn = document.getElementById("refresh") as HTMLButtonElement;
const undoBtn = document.getElementById("undo") as HTMLButtonElement;
const discardBtn = document.getElementById("discard") as HTMLButtonElement;
const applyBtn = document.getElementById("apply") as HTMLButtonElement;

// ---------------------------------------------------------------- state

let inventory: Inventory | null = null;
/** Reading a physical disk's partitions through the helper. */
let reading = false;
let scannedAt: Date | null = null;
/** Pending changes, in order. Nothing is written until Apply. */
let queue: Operation[] = [];
/** The queue before each change, so Undo also brings back changes a
 *  later one made pointless (core::queue removed them). */
let history: Operation[][] = [];
/** "2 earlier changes removed because …", shown in the queue panel until
 *  the queue changes again. */
let queueNote: string | null = null;
/** Moves a disconnection interrupted, by the disk's identifier now. */
let interrupted = new Map<string, PendingMove>();
/** The queue as planned by core against the last full scan. */
let plan: Plan | null = null;
let applying = false;
let selectedDiskId: string | null = null;
/** Set once the user chose a disk; until then the best one is picked. */
let userPicked = false;
/** Selected row per disk: a partition id, "new:<step>" or "free:<offset>". */
const selectedRow = new Map<string, string>();
/** Fits the map's labels again when its width changes. */
const mapObserver = new ResizeObserver((entries) => {
  for (const e of entries) fitLabels(e.target as HTMLElement);
});
const demo = !inApp;
/** The app offers no change at all (Windows, first version: it only lists
 *  disks). Known before the first scan. */
let readOnly = false;
const READ_ONLY = "Fusabit Disks for Windows only lists disks so far: changes are not available yet.";
const view = loadViewPrefs();

// Theme first, so the first paint is right. Then start discovery and the
// intro in parallel: the intro never waits for the disks.
document.getElementById("theme-slot")!.replaceWith(themeSwitch(initTheme()));
// Each file system's partition sizes, for New Partition and Format.
void loadFsLimits();
document.getElementById("view-slot")!.replaceWith(viewMenu(view, () => render()));
refreshBtn.prepend(icon("refresh"));
refreshBtn.addEventListener("click", () => void load());
undoBtn.addEventListener("click", undo);
discardBtn.addEventListener("click", discard);
applyBtn.addEventListener("click", () => void apply());
// Our own context menus replace the WebView's everywhere except text fields.
document.addEventListener("contextmenu", (e) => {
  const t = e.target as HTMLElement;
  if (!t.closest("input, textarea")) e.preventDefault();
});
onMenu(onMenuItem);
/** Windows: the menu bar inside the window (macOS has the native one). */
let menuBar: ReturnType<typeof createMenuBar> | null = null;
function installMenuBar(): void {
  if (menuBar || !inApp || !onWindows()) return;
  menuBar = createMenuBar({
    onAction: onMenuItem,
    showIdentifiers: () => view.showIdentifiers,
    setShowIdentifiers: (on) => {
      setShowIdentifiers(view, on);
      render();
    },
    theme: currentTheme,
    setTheme: setThemePref,
  });
  appEl.prepend(menuBar.element);
  appEl.classList.add("with-menubar");
  document.getElementById("undo")!.title = "Undo the last queued change (Ctrl+Z)";
}
onDisksChanged(scheduleRescan);
void start();
runIntro(appEl, document.getElementById("corner-logo")!);

async function start(): Promise<void> {
  if (demo) {
    pillEl.textContent = "Demo data";
    return load();
  }
  // Before the first scan: whether anything may be changed at all.
  const info = await api.info().catch(() => null);
  if (info) {
    setPlatform(info.platform);
    installMenuBar();
    readOnly = info.readOnly;
    pillEl.textContent = info.dryRun ? "Dry run: commands are only printed" : "";
    pillEl.hidden = !pillEl.textContent;
  }
  // A quick layout-only scan first (about 20 ms): an idle USB disk can take
  // seconds to answer the detailed queries. Every disk stays locked until
  // the full scan below arrives.
  try {
    const quick = await api.listQuick();
    if (!inventory) {
      inventory = quick;
      pickDisk();
      render();
    }
  } catch {
    // The full scan reports errors.
  }
  await load();
}

/** macOS reported a disk change: scan again once things settle (one
 *  plug-in gives several events). While Apply, a read or a dialog runs,
 *  the scan waits; Apply scans when it ends anyway. */
let rescanTimer: number | undefined;
let loading = false;
function scheduleRescan(): void {
  window.clearTimeout(rescanTimer);
  rescanTimer = window.setTimeout(() => {
    if (applying || reading || loading || dialogOpen() || detailEl.querySelector(".map-divider.dragging")) {
      scheduleRescan();
      return;
    }
    void load();
  }, 800);
}

async function load(): Promise<void> {
  if (applying) return;
  loading = true;
  refreshBtn.disabled = true;
  if (!inventory) {
    detailEl.replaceChildren(h("p", { class: "muted center" }, "Reading disks…"));
  }
  try {
    inventory = demo ? demoInventory : await api.list();
    scannedAt = new Date();
    if (!demo && onWindows() && readerNote == null) readerNote = await api.readerNote().catch(() => null);
    const pending = demo ? [] : await api.interruptedMoves().catch(() => [] as PendingMove[]);
    interrupted = new Map(pending.map((m) => [m.disk, m]));
    rebindQueue();
    pickDisk();
    await replan();
    render();
  } catch (err) {
    inventory = null;
    plan = null;
    listEl.replaceChildren();
    detailEl.replaceChildren(
      h("div", { class: "notice error" }, h("strong", {}, "Could not read the disk list."), h("p", {}, String(err))),
    );
    statusEl.textContent = "Disk scan failed";
    syncControls();
  } finally {
    loading = false;
    refreshBtn.disabled = applying;
  }
}

function pickDisk(): void {
  if (inventory && (!userPicked || !inventory.disks.some((d) => d.id === selectedDiskId))) {
    // Sidebar order (external, images, internal); unlocked disks first.
    const rank = (d: Disk) => (d.protection.isProtected ? 10 : 0) + (d.location === "internal" && !d.isVirtual ? 2 : d.isVirtual ? 1 : 0);
    selectedDiskId = [...inventory.disks].sort((a, b) => rank(a) - rank(b))[0]?.id ?? null;
  }
}

/** Plan the queue against the last full scan (core validates everything). */
async function replan(): Promise<void> {
  if (demo || readOnly || !inventory || inventory.detailsPending) {
    plan = null;
    return;
  }
  plan = await api.plan(queue);
}

// ---------------------------------------------------------------- queue

/** Validate `op` after the queue; queue it if core accepts it. */
export async function enqueue(op: Operation, select?: (p: Plan) => string | null): Promise<string | null> {
  const next = await api.plan([...queue, op]);
  if (next.error) return next.error.message;
  const planned = await addToQueue(op, next);
  const key = select?.(planned);
  if (key) selectedRow.set(op.disk, key);
  selectedDiskId = op.disk;
  render();
  return null;
}

/** Queue `op` (already planned as `next` after the queue): core drops
 *  earlier changes it makes pointless. Returns the plan of the new queue. */
async function addToQueue(op: Operation, next: Plan): Promise<Plan> {
  const s = demo ? { ops: [...queue, op], removed: 0, note: null } : await api.queueAdd(queue, op);
  setQueue(s.ops, s.note);
  plan = s.ops.length === queue.length && s.removed === 0 ? next : await api.plan(s.ops);
  return plan;
}

function setQueue(next: Operation[], note: string | null = null): void {
  history.push(queue);
  queue = next;
  queueNote = note;
}

/** Plan a candidate without queueing it (for live validation in dialogs). */
export function tryOperation(op: Operation): Promise<Plan> {
  return api.plan([...queue, op]);
}

function undo(): void {
  if (queue.length === 0 || applying) return;
  queue = history.pop() ?? queue.slice(0, -1);
  queueNote = null;
  void replan().then(render);
}

function discard(): void {
  if (queue.length === 0 || applying) return;
  confirmDiscard(queue.length, () => {
    queue = [];
    history = [];
    queueNote = null;
    void replan().then(render);
  });
}

async function apply(): Promise<void> {
  if (queue.length === 0 || applying || !inventory) return;
  await replan();
  render();
  if (!plan) return;
  if (plan.error) {
    alertDialog("This change can't be applied", `Step ${plan.error.step + 1}: ${plan.error.message}`);
    return;
  }
  applyChanges({
    inventory,
    queue,
    plan,
    setApplying(on) {
      applying = on;
      render();
    },
    finished(next) {
      queue = next;
      history = [];
      queueNote = null;
      void load();
    },
  });
}

/** Queued operations name partitions by identifier, which macOS changes
 *  when a table changes: after a scan, each one is matched again by where
 *  its partition starts (operations that were kept after "Stop after
 *  this step"). */
function rebindQueue(): void {
  if (!inventory) return;
  const rebind = (ops: Operation[]) =>
    ops.map((op) => {
      if (!("partition" in op) || op.partition == null || !("offset" in op) || op.offset == null) return op;
      const d = inventory!.disks.find((x) => x.id === op.disk);
      const p = d?.partitions.find((x) => x.offset === op.offset);
      return p && p.id !== op.partition ? { ...op, partition: p.id } : op;
    });
  queue = rebind(queue);
  history = history.map(rebind);
}

function resumeMove(d: Disk): void {
  const move = interrupted.get(d.id);
  if (!move || applying) return;
  resumeMoveDialog({
    disk: d,
    move,
    setApplying(on) {
      applying = on;
      render();
    },
    finished: () => void load(),
  });
}

function discardMove(d: Disk): void {
  const move = interrupted.get(d.id);
  if (!move || applying) return;
  discardMoveDialog({ disk: d, move, finished: () => void load() });
}

// ---------------------------------------------------------------- locks

/** Why changes to `d` are off right now, or null if they are allowed. */
function lockReason(d: Disk): string | null {
  if (demo) return "Demo data: changes are turned off outside the app.";
  if (readOnly) return READ_ONLY;
  if (applying) return "Changes are being applied.";
  if (!inventory || inventory.detailsPending || !plan) return "Disk details are still loading.";
  if (d.protection.isProtected) {
    const { lines } = protectionSummary(d.protection.reasons);
    return `This disk is locked. ${lines[0] ?? ""}`.trim();
  }
  const move = interrupted.get(d.id);
  if (move) return `The move of ${move.name} was interrupted. Resume it (or discard it) before any other change to this disk.`;
  return null;
}

/** Why `part` can't be changed: its disk's lock, or its own (Windows locks
 *  the partitions it needs, `Partition.locked`). */
function partLockReason(d: Disk, part: Partition | undefined): string | null {
  return lockReason(d) ?? (part?.locked ? `This partition is locked: ${part.locked}.` : null);
}

/** Why the partition table of `d` can't be replaced (Windows: the disk
 *  Windows runs from, `Disk.tableLocked`). */
function tableLockReason(d: Disk): string | null {
  return lockReason(d) ?? (d.tableLocked ? `The partition table can't be replaced: ${d.tableLocked}.` : null);
}

/** Checks are read-only, so only protection and loading stop them. */
function checkLockReason(d: Disk): string | null {
  if (demo) return "Demo data: checks are turned off outside the app.";
  if (readOnly) return READ_ONLY;
  if (applying) return "Changes are being applied.";
  if (!inventory || inventory.detailsPending) return "Disk details are still loading.";
  if (d.protection.isProtected) return lockReason(d);
  return null;
}

// ---------------------------------------------------------------- rows (preview)

type RowKind = "existing" | "new" | "free" | "deleted";
interface Row {
  key: string;
  kind: RowKind;
  offset: number;
  size: number;
  fs: FsKind;
  name: string;
  part?: Partition;
  step?: number;
  /** Free space that a queued change frees up. */
  pending?: boolean;
  repair?: boolean;
  /** Queued format (fs and name show the new ones). */
  formatted?: boolean;
  /** Queued rename (name shows the new one). */
  renamed?: boolean;
  resized?: boolean;
}

/** Shown for a partition without a name, whatever its file system (as
 *  core's `NO_NAME`). */
const NO_NAME = "No name";

/** Without a plan (demo, quick scan): the disk as it is, in order. */
function localLayout(d: Disk): DiskPreview {
  let cursor = 0;
  const regions: DiskPreview["regions"] = d.partitions.map((p) => {
    const offset = p.offset ?? cursor;
    cursor = offset + p.size;
    return { offset, size: p.size, content: { kind: "existing", partition: p.id } };
  });
  if (d.size - cursor >= MIB) regions.push({ offset: cursor, size: d.size - cursor, content: { kind: "free" } });
  return {
    disk: d.id,
    scheme: "gpt",
    newTable: null,
    regions,
    deleted: [],
    repairs: [],
    formats: [],
    renames: [],
    resized: [],
    resize: [],
    newPartitionBlocked: null,
    offsetsKnown: false,
  };
}

function previewOf(d: Disk): DiskPreview {
  return plan?.previews.find((p) => p.disk === d.id) ?? localLayout(d);
}

/** Free space too small to see (alignment gaps) is left out. */
function visibleFree(d: Disk, size: number): boolean {
  return size >= d.size * 0.005;
}

function rowsOf(d: Disk): Row[] {
  const pv = previewOf(d);
  const deleted = new Set(pv.deleted);
  const rows: Row[] = [];
  for (const r of pv.regions) {
    const c = r.content;
    if (c.kind === "existing") {
      const part = d.partitions.find((p) => p.id === c.partition);
      if (!part) continue;
      const fmt = pv.formats.find((f) => f.partition === part.id);
      const rn = pv.renames.find((x) => x.partition === part.id);
      rows.push({
        key: part.id,
        kind: "existing",
        offset: r.offset,
        size: r.size,
        fs: fmt?.fs ?? part.fs,
        name: rn ? rn.name || NO_NAME : fmt ? fmt.name || NO_NAME : part.displayName,
        part,
        repair: pv.repairs.includes(part.id),
        formatted: !!fmt,
        renamed: !!rn,
        resized: pv.resized.includes(part.id),
      });
    } else if (c.kind === "new") {
      rows.push({ key: `new:${c.step}`, kind: "new", offset: r.offset, size: r.size, fs: c.fs, name: c.name || NO_NAME, step: c.step });
    } else if (visibleFree(d, r.size)) {
      const pending =
        pv.newTable !== null ||
        d.partitions.some((p) => deleted.has(p.id) && p.offset != null && p.offset >= r.offset && p.offset < r.offset + r.size);
      rows.push({ key: `free:${r.offset}`, kind: "free", offset: r.offset, size: r.size, fs: UNALLOCATED, name: "Free space", pending });
    }
  }
  return rows;
}

/** Table rows: the preview plus the partitions it removes, struck through. */
function tableRowsOf(d: Disk): Row[] {
  const rows = rowsOf(d);
  const pv = previewOf(d);
  for (const id of pv.deleted) {
    const part = d.partitions.find((p) => p.id === id);
    if (!part) continue;
    const at = part.offset ?? 0;
    const idx = rows.findIndex((r) => r.offset > at || (r.kind === "free" && r.offset <= at && at < r.offset + r.size));
    const row: Row = { key: part.id, kind: "deleted", offset: at, size: part.size, fs: part.fs, name: part.displayName, part };
    if (idx < 0) rows.push(row);
    else rows.splice(idx, 0, row);
  }
  return rows;
}

function currentKey(d: Disk): string | null {
  const rows = tableRowsOf(d);
  const saved = selectedRow.get(d.id);
  if (saved && rows.some((r) => r.key === saved)) return saved;
  const parts = rows.filter((r) => r.kind === "existing" || r.kind === "new");
  const largest = [...parts].sort((a, b) => b.size - a.size)[0];
  return largest?.key ?? rows.find((r) => r.kind === "free")?.key ?? null;
}

function selectedDisk(): Disk | null {
  return inventory?.disks.find((d) => d.id === selectedDiskId) ?? null;
}

function selectedRowOf(d: Disk): Row | null {
  const key = currentKey(d);
  return tableRowsOf(d).find((r) => r.key === key) ?? null;
}

function resizeInfoOf(d: Disk, partition: string): ResizeInfo | null {
  return previewOf(d).resize.find((r) => r.partition === partition) ?? null;
}

/** Said where limits are estimated (a physical disk only root can read). */
const ESTIMATED_NOTE = "Limits are estimated without administrator rights; they are checked when you press Apply.";

/** Resize… does something: core gives no reason why nothing is possible
 *  (estimated limits on a physical disk count: the helper checks them at
 *  Apply). */
function canOfferResize(info: ResizeInfo | null): boolean {
  return !!info && !info.reason && !info.unavailable && (info.min < info.max || canMoveAtAll(info));
}

function pendingCount(diskId: string): number {
  return queue.filter((o) => o.disk === diskId).length;
}

// ---------------------------------------------------------------- render

function render(): void {
  syncControls();
  if (!inventory) return;
  renderList(inventory);
  renderQueue();
  appEl.classList.toggle("show-ids", view.showIdentifiers);
  mapObserver.disconnect();
  const disk = selectedDisk();
  detailEl.replaceChildren(
    ...(demo
      ? [h("div", { class: "notice demo" }, "Demo data: running in a plain browser, not in the app. These are not your disks.")]
      : []),
    ...[renderReaderNote()].filter((n): n is HTMLElement => !!n),
    disk ? renderDisk(disk) : h("p", { class: "muted center" }, "No disks found."),
    ...inventory.unattachedContainers.map(renderUnattached),
  );
  statusEl.textContent = statusText();
}

function statusText(): string {
  if (!inventory) return "Reading disks…";
  if (applying) return "Applying changes…";
  const n = inventory.disks.length;
  const disks = `${n} disk${n === 1 ? "" : "s"}`;
  if (inventory.detailsPending) return `${disks} · reading disk details…`;
  const time = scannedAt?.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) ?? "";
  const pending =
    queue.length === 0
      ? "No pending changes"
      : `${queue.length} pending change${queue.length === 1 ? "" : "s"}: nothing is written until you press Apply`;
  return `${disks} · scanned at ${time} · ${pending}`;
}

/** Toolbar buttons and menu bar items follow the queue and the selection. */
function syncControls(): void {
  const busy = applying || reading;
  undoBtn.disabled = busy || queue.length === 0;
  discardBtn.disabled = busy || queue.length === 0;
  applyBtn.disabled = busy || queue.length === 0 || !plan || !!plan.error;
  applyBtn.querySelector(".count")!.textContent = queue.length ? String(queue.length) : "";
  refreshBtn.disabled = busy;
  if (demo) return;
  const d = selectedDisk();
  const row = d ? selectedRowOf(d) : null;
  const canChange = !!d && !lockReason(d);
  const canCheck = !!d && !checkLockReason(d);
  const live = row?.kind === "existing";
  const info = live && d ? resizeInfoOf(d, row.key) : null;
  const sup = live && d ? supportsOf(d, row) : null;
  const mounted = !!row && live && mountPointsOf(row.part).length > 0;
  const canChangePart = canChange && !(live && row.part?.locked);
  const menuState: Parameters<typeof api.setMenu> = [
    {
      undo: !busy && queue.length > 0,
      refresh: !busy,
      "disk.new-table": !!d && !tableLockReason(d),
      "disk.check": canCheck,
      "disk.identify": !busy && !identifyLockReason(),
      "disk.eject": !!d && canEject(d) && !ejectLockReason(d),
      "partition.new": canChange && row?.kind === "free" && !previewOf(d!).newPartitionBlocked,
      "partition.delete": canChangePart && live,
      "partition.format": canChangePart && live && !!sup?.format,
      "partition.rename": canChangePart && live && canRename(d, row),
      "partition.resize": canChangePart && live && (canOfferResize(info) || (!!info && !!d && !!row.part && !!recreateOf(d, row.part, info))),
      "partition.check": canCheck && row?.kind === "existing" && !isDeleted(d!, row.key),
      "partition.mount": canChangePart && !!row && !!d && canMount(d, row),
    }, {
      "partition.mount": mounted ? "Unmount" : "Mount",
      "partition.resize": info?.sizeLabel ?? "Resize/Move…",
    }, {
      // Shown only where the file system supports it (core's `supported`);
      // with no partition selected, every item shows (disabled).
      "partition.format": !live || !!sup?.format,
      "partition.rename": !live || !!sup?.rename,
      "partition.resize": !live || !!info?.sizeAction,
      "partition.check": !live || !!sup?.check,
      "partition.mount": !live || mounted || !!sup?.mount,
      // Not for the internal disk.
      "disk.eject": !d || canEject(d),
    }];
  menuBar?.setState(...menuState);
  void api.setMenu(...menuState).catch(() => {});
}

/** What the partition's file system supports (core's `supported`, the
 *  one rule for menus, map and details panel). Null for anything but a
 *  partition as it is now. */
function supportsOf(d: Disk, row: Row | null): Supported | null {
  if (!row || row.kind !== "existing" || !row.part) return null;
  return resizeInfoOf(d, row.key)?.supports ?? null;
}

/** Mount and Unmount apply to partitions as they are now (not to queued
 *  new ones or free space): Unmount whenever it is mounted, Mount for
 *  every file system the OS can mount (core's `supports.mount`). */
function canMount(d: Disk, row: Row): boolean {
  if (row.kind !== "existing" || !row.part) return false;
  return mountPointsOf(row.part).length > 0 || !!supportsOf(d, row)?.mount;
}

/** Rename is offered where core knows the file system's name rules. A
 *  partition only root can read is read first. */
function canRename(d: Disk, row: Row | null): boolean {
  return !!supportsOf(d, row)?.rename;
}

/** "Mount" or "Unmount", whichever applies; runs at once (no queue). */
function mountEntry(d: Disk, row: Row, lock: string | null): MenuEntry[] {
  if (!canMount(d, row)) return [];
  const mounted = mountPointsOf(row.part).length > 0;
  return [{ label: mounted ? "Unmount" : "Mount", disabled: !!lock, onSelect: () => toggleMount(d, row) }];
}

function toggleMount(d: Disk, row: Row): void {
  if (!row.part || partLockReason(d, row.part)) return;
  void mountNow({
    disk: d,
    partition: row.part.id,
    name: row.part.displayName,
    mount: mountPointsOf(row.part).length === 0,
    done: () => void load(),
  });
}

function isDeleted(d: Disk, partitionId: string): boolean {
  return previewOf(d).deleted.includes(partitionId);
}

// ---------------------------------------------------------------- sidebar

function renderList(inv: Inventory): void {
  const groups: [string, Disk[]][] = [
    ["External", inv.disks.filter((d) => d.location !== "internal" && !d.isVirtual)],
    ["Disk images", inv.disks.filter((d) => d.isVirtual)],
    ["Internal", inv.disks.filter((d) => d.location === "internal" && !d.isVirtual)],
  ];
  listEl.replaceChildren(
    ...groups
      .filter(([, ds]) => ds.length > 0)
      .flatMap(([label, ds]) => [
        h("div", { class: "group-label" }, label),
        ...ds.map((d) => {
          const pending = pendingCount(d.id);
          const pick = () => {
            selectedDiskId = d.id;
            userPicked = true;
            render();
          };
          return h(
            "button",
            {
              type: "button",
              class: `disk-item${d.id === selectedDiskId ? " selected" : ""}`,
              "aria-current": d.id === selectedDiskId ? "true" : "false",
              onclick: pick,
              oncontextmenu: (e: Event) => {
                pick();
                const me = e as MouseEvent;
                openContextMenu(me.clientX, me.clientY, diskMenu(d));
              },
            },
            h(
              "span",
              { class: "disk-item-title" },
              d.protection.isProtected ? icon("lock", "icon lock") : null,
              h("span", { class: "ellipsis" }, diskTitle(d)),
            ),
            h(
              "span",
              { class: "disk-item-sub" },
              `${d.id} · ${formatBytes(d.size)}`,
              pending ? h("span", { class: "pending-badge" }, `${pending} pending`) : null,
            ),
          );
        }),
      ]),
  );
}

// ---------------------------------------------------------------- context menus

function lockedEntries(reason: string | null): MenuEntry[] {
  return reason ? [{ note: reason }, "separator"] : [];
}

function diskMenu(d: Disk): MenuEntry[] {
  const lock = lockReason(d);
  const checkLock = checkLockReason(d);
  return [
    { header: diskTitle(d) },
    ...lockedEntries(lock ?? checkLock),
    ...(interrupted.has(d.id)
      ? [
          { label: "Resume Interrupted Move…", disabled: applying, onSelect: () => resumeMove(d) },
          { label: "Discard Interrupted Move…", disabled: applying, danger: true, onSelect: () => discardMove(d) },
          "separator" as const,
        ]
      : []),
    { label: "New Partition Table…", disabled: !!tableLockReason(d), onSelect: () => newTable(d) },
    ...(!lock && tableLockReason(d) ? [{ note: tableLockReason(d)! }] : []),
    { label: "Check Disk for Errors", disabled: !!checkLock, onSelect: () => check(d, null) },
    ...(canEject(d)
      ? [
          "separator" as const,
          { label: "Eject", disabled: !!ejectLockReason(d), onSelect: () => eject(d) },
          ...(ejectLockReason(d) && !lock ? [{ note: ejectLockReason(d)! }] : []),
        ]
      : []),
  ];
}

/** Eject is offered for every disk but the internal one. */
function canEject(d: Disk): boolean {
  return d.location !== "internal";
}

/** Why Eject is off now: locked, queued changes, Apply running. */
function ejectLockReason(d: Disk): string | null {
  if (demo) return "Demo data: changes are turned off outside the app.";
  if (readOnly) return READ_ONLY;
  if (applying) return "Changes are being applied.";
  if (d.protection.isProtected) return lockReason(d);
  const locked = d.partitions.find((p) => p.locked);
  if (locked) return `This disk can't be ejected: ${locked.locked}.`;
  const n = pendingCount(d.id);
  if (n > 0) return `This disk has ${n} pending change${n === 1 ? "" : "s"}. Apply or discard ${n === 1 ? "it" : "them"} before ejecting.`;
  return null;
}

/** Eject now (not queued): every volume unmounted and the disk or disk
 *  image detached. Names the apps that keep it busy. */
function eject(d: Disk): void {
  if (!canEject(d) || ejectLockReason(d)) return;
  void ejectNow({ disk: d, name: diskTitle(d), done: () => void load() });
}

function rowMenu(d: Disk, row: Row): MenuEntry[] {
  const lock = lockReason(d);
  const checkLock = checkLockReason(d);
  const last = queue.length > 0 && queue[queue.length - 1].disk === d.id;
  const entries: MenuEntry[] = [];
  switch (row.kind) {
    case "free": {
      const blocked = previewOf(d).newPartitionBlocked;
      entries.push(
        { header: `Free space · ${formatBytes(row.size)}` },
        ...lockedEntries(lock),
        { label: "New Partition…", disabled: !!lock || !!blocked, onSelect: () => newPartition(d, row) },
        ...(blocked && !lock ? [{ note: blocked }] : []),
      );
      break;
    }
    case "existing": {
      const info = resizeInfoOf(d, row.key);
      const sup = supportsOf(d, row);
      const part = d.partitions.find((p) => p.id === row.key);
      const lock = partLockReason(d, part);
      // Only what the file system supports is shown (core's `supported`);
      // what it supports but can't do now is shown disabled, with why.
      const sizeAction = info?.sizeAction ?? null;
      const noResize =
        !info || (part && recreateOf(d, part, info)) ? null : (info.reason ?? info.unavailable ?? null);
      entries.push(
        { header: row.name },
        ...lockedEntries(lock ?? checkLock),
        ...(sup?.format ? [{ label: "Format…", disabled: !!lock, onSelect: () => formatPartition(d, row) }] : []),
        ...(sup?.rename ? [{ label: "Rename…", disabled: !!lock, onSelect: () => renamePartition(d, row) }] : []),
        ...(sizeAction
          ? [
              { label: info?.sizeLabel ?? "Resize/Move…", disabled: !!lock || !!noResize, onSelect: () => resizePartition(d, row) },
              ...(noResize && !lock ? [{ note: noResize }] : []),
              ...(info?.estimated && !noResize && !lock ? [{ note: ESTIMATED_NOTE }] : []),
            ]
          : []),
        { label: "Delete Partition", danger: true, disabled: !!lock, onSelect: () => deletePartition(d, row.key) },
        "separator",
        ...mountEntry(d, row, lock),
        ...(sup?.check ? [{ label: "Check Partition for Errors", disabled: !!checkLock, onSelect: () => check(d, row.key) }] : []),
      );
      break;
    }
    case "new":
      entries.push(
        { header: `${row.name} (new)` },
        { note: "Created when you press Apply." },
        { label: "Delete Partition", danger: true, disabled: applying || row.step == null, onSelect: () => deleteNew(d, row) },
        { label: "Undo Last Change", disabled: !last || applying, onSelect: undo },
      );
      break;
    case "deleted":
      entries.push(
        { header: `${row.name} (deleted)` },
        { note: "Deleted when you press Apply." },
        { label: "Undo Last Change", disabled: !last || applying, onSelect: undo },
      );
      break;
  }
  return [
    ...entries,
    "separator",
    { label: "New Partition Table…", disabled: !!tableLockReason(d), onSelect: () => newTable(d) },
    { label: "Check Disk for Errors", disabled: !!checkLock, onSelect: () => check(d, null) },
  ];
}

function onRowContext(d: Disk, row: Row, e: Event): void {
  e.preventDefault();
  selectedRow.set(d.id, row.key);
  render();
  const me = e as MouseEvent;
  openContextMenu(me.clientX, me.clientY, rowMenu(d, row));
}

/** The second click of a double-click. Taken from the click's own count
 *  (not a `dblclick` listener): the first click re-renders the map and
 *  the table, so the second lands on a new element. */
function isDoubleClick(e: Event): boolean {
  return (e as MouseEvent).detail === 2;
}

/** Double-click: New Partition on free space, Format on a partition that
 *  can be formatted. Nothing on a locked disk, on EFI System or Recovery
 *  partitions, or on queued new or deleted ones. Only opens the dialog;
 *  nothing is queued until Add to Queue. */
function onRowDoubleClick(d: Disk, row: Row): void {
  if (lockReason(d) || (row.kind === "existing" && row.part?.locked)) return;
  if (row.kind === "free") {
    if (!previewOf(d).newPartitionBlocked) newPartition(d, row);
  } else if (row.kind === "existing" && supportsOf(d, row)?.format) {
    formatPartition(d, row);
  }
}

// ---------------------------------------------------------------- actions

function newTable(d: Disk): void {
  if (tableLockReason(d)) return;
  const count = rowsOf(d).filter((r) => r.kind === "existing" || r.kind === "new").length;
  newTableDialog(d, count, (scheme) => enqueue({ kind: "newPartitionTable", disk: d.id, scheme }, firstFree(d.id)));
}

function newPartition(d: Disk, row: Row): void {
  if (lockReason(d) || row.kind !== "free") return;
  const step = queue.length;
  void newPartitionDialog({
    disk: d,
    free: { offset: row.offset, size: row.size },
    tryOp: tryOperation,
    submit: (op) => enqueue(op, () => `new:${step}`),
  });
}

function formatPartition(d: Disk, row: Row): void {
  if (partLockReason(d, row.part) || !row.part) return;
  const part = row.part;
  formatDialog({
    disk: d,
    part,
    size: row.size,
    tryOp: tryOperation,
    submit: (op) => enqueue(op, () => part.id),
  });
}

/** Rename… : a new name for the partition's file system, queued like
 *  any other change. A partition only root can read (its file system is
 *  not known yet) gets a name that suits ext and NTFS alike; the helper
 *  checks it against the real file system at Apply. */
function renamePartition(d: Disk, row: Row): void {
  if (partLockReason(d, row.part) || !row.part || !canRename(d, row)) return;
  const part = row.part;
  renameDialog({
    disk: d,
    part,
    fs: row.fs,
    current: currentName(d, part),
    tryOp: tryOperation,
    submit: (op) => enqueue(op, () => part.id),
  });
}

/** The name a partition has after the queue: a queued rename's, a queued
 *  format's, or its own ("" for none). */
function currentName(d: Disk, part: Partition): string {
  const pv = previewOf(d);
  const rn = pv.renames.find((x) => x.partition === part.id);
  const fmt = pv.formats.find((x) => x.partition === part.id);
  if (rn) return rn.name;
  if (fmt) return fmt.name;
  return part.displayName === NO_NAME ? "" : part.displayName;
}

/** A resize (and move, with `start`) of a partition from where the queue
 *  leaves it. Core merges successive resizes of one partition into one
 *  from its place now to the final one (none if it ends where it was). */
function resizeOp(d: Disk, part: Partition, size: number, start?: number): Operation {
  const op: Operation = { kind: "resizePartition", disk: d.id, partition: part.id, offset: part.offset, size };
  if (start != null && start !== resizeInfoOf(d, part.id)?.start) op.newStart = start;
  return op;
}

async function queueResize(d: Disk, part: Partition, size: number, start?: number): Promise<string | null> {
  const op = resizeOp(d, part, size, start);
  const next = await api.plan([...queue, op]);
  if (next.error) return next.error.message;
  await addToQueue(op, next);
  selectedRow.set(d.id, part.id);
  selectedDiskId = d.id;
  render();
  return null;
}

function resizePartition(d: Disk, row: Row): void {
  if (partLockReason(d, row.part) || !row.part) return;
  const part = row.part;
  const info = resizeInfoOf(d, part.id);
  if (info && !info.reason && info.unavailable && !recreateOf(d, part, info)) {
    alertDialog(`Can't ${(info.sizeLabel ?? "resize").replace("…", "").toLowerCase()} this partition`, info.unavailable);
    return;
  }
  if (!info || !info.sizeAction || (!canOfferResize(info) && !recreateOf(d, part, info))) return;
  resizeDialog({
    disk: d,
    part,
    info,
    tryResize: (start, size) => api.plan([...queue, resizeOp(d, part, size, start)]),
    submit: ({ start, size }) => queueResize(d, part, size, start),
    recreate: recreateOf(d, part, info),
  });
}

/** File systems "Recreate empty" can make again (core's NewFs). */
const RECREATE: Partial<Record<FsKey, NewFs>> = {
  exfat: "exfat",
  fat32: "fat32",
  fat16: "fat16",
  hfsplus: "hfsPlus",
  ext4: "ext4",
  ext3: "ext3",
  ext2: "ext2",
  ntfs: "ntfs",
};

/** "Recreate empty" for a partition known to hold no files: delete it and
 *  create it again, same file system and name, at the new place and size. */
function recreateOf(d: Disk, part: Partition, info: ResizeInfo) {
  const fs = RECREATE[part.fs.key];
  const pending = queue.some((o) => o.disk === d.id && "partition" in o && o.partition === part.id);
  if (!fs || !canMake(fs) || part.hasFiles !== false || info.moveReason || pending || part.offset == null) return null;
  const name = part.volumeName ?? "";
  const ops = (start: number, size: number): Operation[] => [
    { kind: "deletePartition", disk: d.id, partition: part.id, offset: part.offset },
    { kind: "createPartition", disk: d.id, offset: start, size, fs, name, start },
  ];
  return {
    fs,
    name,
    tryRecreate: (start: number, size: number) => api.plan([...queue, ...ops(start, size)]),
    submit: async ({ start, size }: { start: number; size: number }) => {
      const next = await api.plan([...queue, ...ops(start, size)]);
      if (next.error) return next.error.message;
      setQueue([...queue, ...ops(start, size)]);
      plan = next;
      selectedRow.set(d.id, `new:${queue.length - 1}`);
      selectedDiskId = d.id;
      render();
      return null;
    },
  };
}

function deletePartition(d: Disk, id: string): void {
  if (partLockReason(d, d.partitions.find((p) => p.id === id))) return;
  const part = d.partitions.find((p) => p.id === id);
  void enqueue({ kind: "deletePartition", disk: d.id, partition: id, offset: part?.offset }, (p) => {
    const pv = p.previews.find((x) => x.disk === d.id);
    const at = part?.offset ?? -1;
    const free = pv?.regions.find((r) => r.content.kind === "free" && r.offset <= at && at < r.offset + r.size);
    return free ? `free:${free.offset}` : null;
  }).then((err) => {
    if (err) alertDialog("Can't delete this partition", err);
  });
}

/** Deleting a partition the queue would create takes it out of the queue. */
function deleteNew(d: Disk, row: Row): void {
  if (row.step == null || applying) return;
  const step = row.step;
  void (async () => {
    let s;
    try {
      s = await api.queueRemoveCreated(queue, step);
    } catch (err) {
      alertDialog("Can't delete this new partition", String(err));
      return;
    }
    setQueue(s.ops, s.note);
    await replan();
    const free = previewOf(d).regions.find((r) => r.content.kind === "free" && r.offset <= row.offset && row.offset < r.offset + r.size);
    if (free) selectedRow.set(d.id, `free:${free.offset}`);
    render();
  })();
}

function firstFree(diskId: string): (p: Plan) => string | null {
  return (p) => {
    const free = p.previews.find((x) => x.disk === diskId)?.regions.find((r) => r.content.kind === "free");
    return free ? `free:${free.offset}` : null;
  };
}

function check(d: Disk, partition: string | null): void {
  if (checkLockReason(d)) return;
  const part = partition ? d.partitions.find((p) => p.id === partition) : null;
  checkForErrors({
    title: part ? `Check “${part.displayName}”` : `Check ${diskTitle(d)}`,
    disk: d,
    partition,
    canRepair: !lockReason(d),
    repair: (p) =>
      enqueue({ kind: "repair", disk: d.id, partition: p, offset: d.partitions.find((x) => x.id === p)?.offset }),
  });
}

function onMenuItem(id: string): void {
  // Windows menu bar only (macOS: the native menu does these itself).
  switch (id) {
    case "about":
      void api.openAbout();
      return;
    case "exit":
      void getCurrentWindow().close();
      return;
    case "help.website":
      void api.openLink("website");
      return;
    case "help.repository":
      void api.openLink("repository");
      return;
  }
  if (id === "undo") {
    // In a text field, Cmd+Z undoes typing; elsewhere the last change.
    const t = document.activeElement;
    if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement) {
      document.execCommand("undo");
      return;
    }
    if (!dialogOpen()) undo();
    return;
  }
  if (dialogOpen()) return;
  if (id === "refresh") {
    void load();
    return;
  }
  if (id === "disk.identify") {
    void identifyTypes();
    return;
  }
  const d = selectedDisk();
  if (!d) return;
  const row = selectedRowOf(d);
  switch (id) {
    case "disk.new-table":
      newTable(d);
      break;
    case "disk.check":
      check(d, null);
      break;
    case "disk.eject":
      eject(d);
      break;
    case "partition.new":
      if (row?.kind === "free") newPartition(d, row);
      break;
    case "partition.delete":
      if (row?.kind === "existing") deletePartition(d, row.key);
      break;
    case "partition.format":
      if (row?.kind === "existing" && supportsOf(d, row)?.format) formatPartition(d, row);
      break;
    case "partition.rename":
      if (row?.kind === "existing" && canRename(d, row)) renamePartition(d, row);
      break;
    case "partition.resize":
      if (row?.kind === "existing") resizePartition(d, row);
      break;
    case "partition.check":
      if (row?.kind === "existing" && supportsOf(d, row)?.check) check(d, row.key);
      break;
    case "partition.mount":
      if (row && canMount(d, row)) toggleMount(d, row);
      break;
  }
}

// ---------------------------------------------------------------- queue panel

function renderQueue(): void {
  const steps = plan?.steps ?? [];
  const head = h(
    "div",
    { class: "queue-head" },
    h("h2", {}, "Pending changes"),
    h("span", { class: "queue-count" }, String(queue.length)),
  );
  if (queue.length === 0) {
    queueEl.replaceChildren(
      head,
      ...(queueNote ? [h("p", { class: "queue-note", role: "status" }, queueNote)] : []),
      h("p", { class: "queue-empty" }, "No pending changes. Right-click a disk, a partition or free space to queue one."),
    );
    queueEl.classList.add("empty");
    return;
  }
  queueEl.classList.remove("empty");
  const items = queue.map((op, i) => {
    const failed = plan?.error?.step === i;
    return h(
      "li",
      { class: `queue-item${failed ? " failed" : ""}` },
      h("span", { class: "queue-num" }, String(i + 1)),
      h(
        "span",
        { class: "queue-text" },
        steps[i]?.summary ?? `${op.disk}: ${op.kind}`,
        failed ? h("span", { class: "queue-error" }, plan!.error!.message) : null,
      ),
    );
  });
  queueEl.replaceChildren(
    head,
    ...(queueNote ? [h("p", { class: "queue-note", role: "status" }, queueNote)] : []),
    h("ol", { class: "queue-list" }, ...items),
  );
}

// ---------------------------------------------------------------- disk view

function renderDisk(d: Disk): HTMLElement {
  const facts: [string, string][] = [
    ["Device", d.deviceNode],
    ["Size", `${formatBytes(d.size)} (${d.size.toLocaleString("en-US")} bytes)`],
    ["Partition table", schemeLabel(d.scheme)],
    ["Connection", [locationLabel(d), d.bus].filter(Boolean).join(" · ")],
  ];
  if (d.imagePath) facts.push(["Image file", d.imagePath]);
  if (d.blockSize) facts.push(["Block size", `${d.blockSize} bytes`]);

  const key = currentKey(d);
  const pv = previewOf(d);
  const lock = lockReason(d);
  return h(
    "section",
    { class: "disk" },
    h("h1", {}, diskTitle(d)),
    h("dl", { class: "facts" }, ...facts.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, v)])),
    d.protection.isProtected ? renderProtection(d) : null,
    renderInterrupted(d),
    pv.newTable
      ? h(
          "div",
          { class: "notice pending-note", role: "note" },
          h("strong", {}, `Pending: new ${pv.newTable === "gpt" ? "GPT" : "MBR"} partition table.`),
          h("p", {}, "Every partition that is on this disk now is erased when you press Apply."),
        )
      : null,
    h(
      "div",
      { class: "section-head" },
      h("h2", {}, pendingCount(d.id) ? "Layout after pending changes" : "Layout"),
      lock && !demo
        ? h("span", { class: "locked-chip", title: lock }, icon("lock", "icon lock"), d.protection.isProtected ? "Locked" : lockShort(d))
        : null,
    ),
    renderMap(d, key),
    renderLegend(d),
    renderDetails(d, key),
    h("h2", {}, "Partitions"),
    renderTable(d, key),
  );
}

function lockShort(d: Disk): string {
  if (readOnly) return "Read-only";
  if (applying) return "Applying…";
  if (interrupted.has(d.id)) return "Interrupted move";
  if (!plan || inventory?.detailsPending) return "Loading details…";
  return "Locked";
}

/** A move a disconnection interrupted: resume it, or discard it. */
function renderInterrupted(d: Disk): HTMLElement | null {
  const m = interrupted.get(d.id);
  if (!m || demo) return null;
  return h(
    "div",
    { class: "notice interrupted", role: "alert" },
    h("strong", {}, `Interrupted move: ${m.name} (${m.fs}, ${formatBytes(m.len)})`),
    h(
      "p",
      {},
      "The disk was disconnected while this partition was being moved. Its progress is saved on this Mac. Resume the move to finish it; until then no other change to this disk is possible. Don't open the partition in the meantime.",
    ),
    h(
      "div",
      { class: "notice-actions" },
      h("button", { class: "btn btn-primary", disabled: applying, onclick: () => resumeMove(d) }, "Resume Interrupted Move…"),
      h("button", { class: "btn btn-danger", disabled: applying, onclick: () => discardMove(d) }, "Discard…"),
    ),
  );
}

function renderProtection(d: Disk): HTMLElement {
  const { lines, systemMounts } = protectionSummary(d.protection.reasons);
  return h(
    "div",
    { class: "notice protected", role: "note" },
    h(
      "div",
      { class: "notice-title" },
      icon("lock", "icon lock"),
      h("strong", {}, "Protected disk: Fusabit Disks will never change it."),
    ),
    h("ul", {}, ...lines.map((l) => h("li", {}, l))),
    systemMounts.length > 1
      ? h(
          "details",
          {},
          h("summary", {}, "Show the mounted system volumes"),
          h("ul", { class: "mono-list" }, ...systemMounts.map((m) => h("li", {}, h("code", {}, m)))),
        )
      : null,
  );
}

function select(d: Disk, key: string, focusMap = false): void {
  selectedRow.set(d.id, key);
  render();
  if (focusMap) detailEl.querySelector<HTMLElement>(`.seg[data-id="${CSS.escape(key)}"]`)?.focus();
}

function renderMap(d: Disk, key: string | null): HTMLElement {
  const rows = rowsOf(d);
  if (rows.length === 0) {
    return h("div", { class: "map" }, h("div", { class: "seg fs-free empty" }, h("span", { class: "seg-fs" }, "Empty: no partitions")));
  }
  const keys = rows.map((r) => r.key);
  const map = h("div", {
    class: "map",
    role: "listbox",
    "aria-label": `Partitions of ${diskTitle(d)}`,
    "aria-orientation": "horizontal",
    onkeydown: (e: Event) => {
      const ke = e as KeyboardEvent;
      if (ke.key === "ContextMenu" || (ke.key === "F10" && ke.shiftKey)) {
        const row = rows.find((r) => r.key === key);
        const el = detailEl.querySelector<HTMLElement>(`.seg[data-id="${CSS.escape(key ?? "")}"]`);
        if (row && el) {
          ke.preventDefault();
          const r = el.getBoundingClientRect();
          openContextMenu(r.left + 12, r.bottom - 8, rowMenu(d, row));
        }
        return;
      }
      if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(ke.key)) return;
      ke.preventDefault();
      const cur = Math.max(0, keys.indexOf(key ?? ""));
      const next = ke.key === "Home" ? 0 : ke.key === "End" ? keys.length - 1 : cur + (ke.key === "ArrowRight" ? 1 : -1);
      if (next >= 0 && next < keys.length) select(d, keys[next], true);
    },
  });
  // Each segment sits in a wrapper that takes its share of the width; the
  // handles are positioned on the wrapper's own edges, so they sit
  // exactly on the partition's edges at any width.
  const wraps = rows.map((r) => h("div", { class: "seg-wrap", style: `flex-grow:${r.size}` }, segment(d, r, key)));
  map.append(...wraps);
  // Both edges of every partition that can be resized or moved, with the
  // same limits as the Move/Resize dialog: the right edge resizes (end
  // moves), the left edge moves the start (end kept). Free space next to
  // an edge is shown changing; where there is none, it appears while
  // dragging. Limits only root can read (a physical disk) are read when a
  // drag starts.
  if (!lockReason(d)) {
    for (let i = 0; i < rows.length; i++) {
      const row = rows[i];
      if (row.kind !== "existing" || !row.part) continue;
      const info = resizeInfoOf(d, row.key);
      // No handles where the file system can't resize or move (core's
      // `size_action`), nor where it can't now.
      if (!info || !info.sizeAction || info.reason || info.unavailable) continue;
      const prev = rows[i - 1]?.kind === "free" ? { row: rows[i - 1], el: wraps[i - 1] } : null;
      const next = rows[i + 1]?.kind === "free" ? { row: rows[i + 1], el: wraps[i + 1] } : null;
      // A fixed size (exFAT) has no edges: the dialog moves it.
      const fixed = info.min === info.max && info.max === info.current;
      // Core's range for the start edge (the dialog uses the same).
      const canStart = info.edgeMinStart < info.edgeMaxStart;
      if (!info.moveReason && !fixed && canStart) {
        const edge = startDivider(d, map, row, info, wraps[i], prev);
        edge.classList.add("at-start");
        if (i > 0 && !prev) edge.classList.add("pair");
        wraps[i].append(edge);
      }
      if (info.min < info.max) {
        const edge = divider(d, map, row, info, wraps[i], next);
        edge.classList.add("at-end");
        if (i < rows.length - 1 && !next) edge.classList.add("pair");
        wraps[i].append(edge);
      }
    }
  }
  requestAnimationFrame(() => fitLabels(map));
  mapObserver.observe(map);
  return map;
}

/** Keeps every segment's text whole: what does not fit is left out step by
 *  step (badges, the name after the size, the size, the file system), never
 *  cut with "…". The full text stays in the tooltip. */
function fitSegment(seg: HTMLElement): void {
  const levels = ["fit-1", "fit-2", "fit-3", "fit-4"];
  seg.classList.remove(...levels);
  const overflows = () =>
    [...seg.querySelectorAll<HTMLElement>(".seg-fs, .seg-size")].some((x) => x.offsetParent !== null && x.scrollWidth > x.clientWidth + 0.5);
  for (const level of levels) {
    if (!overflows()) return;
    seg.classList.remove(...levels);
    seg.classList.add(level);
  }
}

function fitLabels(root: ParentNode): void {
  root.querySelectorAll<HTMLElement>(".seg").forEach(fitSegment);
}

/** The size line of a segment: "300 MB · Data", or just the size where the
 *  name does not fit (`.fit-2`). */
function sizeLine(size: number, name: string): (string | HTMLElement)[] {
  return [formatBytes(size), ...(name ? [h("span", { class: "seg-name" }, ` · ${name}`)] : [])];
}

function setSizeLine(wrap: HTMLElement, size: number, name: string): void {
  const seg = wrap.querySelector<HTMLElement>(".seg");
  const el = seg?.querySelector(".seg-size");
  if (!seg || !el) return;
  el.replaceChildren(...sizeLine(size, name));
  fitSegment(seg);
}

/** Free space that appears next to a partition while one of its edges is
 *  dragged away from a neighbour (not part of the layout until queued). */
function ghostFree(): HTMLElement {
  return h(
    "div",
    { class: "seg-wrap ghost", "aria-hidden": "true" },
    h("div", { class: "seg fs-free pending ghost" }, h("span", { class: "seg-size" })),
  );
}

/** The left edge of a partition with free space before it: drag (or arrow
 *  keys) to move its start; its end stays, so it grows or shrinks.
 *  Releasing only queues the change (a move: its data will be copied). */
function startDivider(
  d: Disk,
  map: HTMLElement,
  right: Row,
  info: ResizeInfo,
  rightEl: HTMLElement,
  free: { row: Row; el: HTMLElement } | null,
): HTMLElement {
  const part = right.part!;
  const end = info.start + info.current;
  const freeSize = free?.row.size ?? 0;
  let freeEl: HTMLElement | null = free?.el ?? null;
  const MIB = 1048576;
  const step = Math.max(MIB, Math.round(snapStep(d.size) / MIB) * MIB);
  // Core's range for the start edge, the same the dialog uses.
  const lo = info.edgeMinStart;
  const hi = info.edgeMaxStart;
  // Where the partition starts on the disk now (before the queue): a drag
  // back there lands exactly on it, so the queue drops the change.
  const original = part.offset != null && part.offset + part.size === end ? part.offset : null;
  const snap = (s: number) => {
    if (Math.abs(s - info.start) < step / 2) return info.start;
    if (original != null && original >= lo && original <= hi && Math.abs(s - original) < step / 2) return original;
    if (s - lo < step / 2) return lo;
    return Math.min(hi, Math.max(lo, Math.round(s / step) * step));
  };
  const el = h("div", {
    class: "map-divider",
    role: "separator",
    tabindex: "0",
    "aria-orientation": "vertical",
    "aria-label": `Move the start of ${right.name}`,
    "aria-valuemin": String(lo),
    "aria-valuemax": String(hi),
    "aria-valuenow": String(info.start),
    "aria-valuetext": `${formatBytes(info.current)}`,
    "data-start-for": right.key,
    title: `Drag to move the start of ${right.name} (its end stays; its data is copied)${info.estimated ? ". " + ESTIMATED_NOTE : ""}`,
  });
  let start = info.start;
  let tip: HTMLElement | null = null;
  const show = (s: number, x: number, y: number) => {
    start = s;
    const size = end - s;
    const gap = Math.max(0, freeSize + s - info.start);
    rightEl.style.flexGrow = String(size);
    if (!freeEl) {
      freeEl = ghostFree();
      rightEl.before(freeEl);
    }
    freeEl.style.flexGrow = String(gap);
    freeEl.hidden = gap <= 0;
    setSizeLine(rightEl, size, right.name);
    setSizeLine(freeEl, gap, "");
    el.setAttribute("aria-valuenow", String(s));
    el.setAttribute("aria-valuetext", formatBytes(size));
    tip ??= document.body.appendChild(h("div", { class: "map-tip", role: "status" }));
    tip.textContent = `${right.name}: ${formatBytes(size)}${s !== info.start ? " (moved: data is copied)" : ""}`;
    tip.style.left = `${x}px`;
    tip.style.top = `${y}px`;
  };
  const commit = () => {
    tip?.remove();
    tip = null;
    el.classList.remove("dragging");
    if (start === info.start) {
      if (!free) freeEl?.remove();
      freeEl = free?.el ?? null;
      return;
    }
    void queueResize(d, part, end - start, start).then((err) => {
      if (err) {
        alertDialog("Can't move this partition", err);
        render();
      } else {
        detailEl.querySelector<HTMLElement>(`.map-divider[data-start-for="${CSS.escape(right.key)}"]`)?.focus();
      }
    });
  };
  let startX = 0;
  el.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    e.stopPropagation();
    el.setPointerCapture(e.pointerId);
    el.classList.add("dragging");
    el.focus();
    startX = e.clientX;
  });
  el.addEventListener("pointermove", (e) => {
    if (!el.hasPointerCapture(e.pointerId)) return;
    const width = map.getBoundingClientRect().width;
    const s = snap(info.start + ((e.clientX - startX) / Math.max(width, 1)) * d.size);
    show(s, e.clientX, el.getBoundingClientRect().top);
  });
  el.addEventListener("pointerup", (e) => {
    if (el.hasPointerCapture(e.pointerId)) el.releasePointerCapture(e.pointerId);
    commit();
  });
  el.addEventListener("keydown", (e) => {
    const k = step * (e.shiftKey ? 10 : 1);
    let s: number | null = null;
    if (e.key === "ArrowRight") s = snap(start + k);
    else if (e.key === "ArrowLeft") s = snap(start - k);
    else if (e.key === "Home") s = lo;
    else if (e.key === "End") s = info.start;
    if (s == null) return;
    e.preventDefault();
    e.stopPropagation();
    const r = el.getBoundingClientRect();
    show(s, r.left + r.width / 2, r.top);
  });
  el.addEventListener("keyup", (e) => {
    if (["ArrowRight", "ArrowLeft", "Home", "End"].includes(e.key)) commit();
  });
  el.addEventListener("blur", () => {
    tip?.remove();
    tip = null;
  });
  return el;
}

/** Drag (or arrow keys) to resize; sizes update live, snapping to round MB.
 *  Releasing only queues the resize. */
function divider(
  d: Disk,
  map: HTMLElement,
  left: Row,
  info: ResizeInfo,
  leftEl: HTMLElement,
  free: { row: Row; el: HTMLElement } | null,
): HTMLElement {
  const part = left.part!;
  const total = left.size + (free?.row.size ?? 0);
  let rightEl: HTMLElement | null = free?.el ?? null;
  const step = snapStep(d.size);
  const clamp = (n: number) => Math.min(info.max, Math.max(info.min, n));
  // The size that puts the end where it is on the disk now (before the
  // queue): a drag back there lands exactly on it.
  const originalEnd = part.offset != null ? part.offset + part.size - info.start : null;
  const snap = (n: number) => {
    if (info.max - n < step / 2) return info.max;
    if (originalEnd != null && originalEnd >= info.min && originalEnd <= info.max && Math.abs(n - originalEnd) < step / 2) return originalEnd;
    if (n - info.min < step / 2) return info.min;
    return clamp(Math.round(n / step) * step);
  };
  const el = h("div", {
    class: "map-divider",
    role: "separator",
    tabindex: "0",
    "aria-orientation": "vertical",
    "aria-label": `Resize ${left.name}`,
    "aria-valuemin": String(info.min),
    "aria-valuemax": String(info.max),
    "aria-valuenow": String(left.size),
    "aria-valuetext": formatBytes(left.size),
    "data-for": left.key,
    title: `Drag to resize ${left.name} (${formatBytes(info.min)} to ${formatBytes(info.max)})${info.estimated ? ". " + ESTIMATED_NOTE : ""}`,
  });
  let size = left.size;
  let tip: HTMLElement | null = null;
  const show = (n: number, x: number, y: number) => {
    size = n;
    leftEl.style.flexGrow = String(n);
    if (!rightEl) {
      rightEl = ghostFree();
      leftEl.after(rightEl);
    }
    rightEl.style.flexGrow = String(Math.max(0, total - n));
    rightEl.hidden = total - n <= 0;
    setSizeLine(leftEl, n, left.name);
    setSizeLine(rightEl, Math.max(0, total - n), "");
    el.setAttribute("aria-valuenow", String(n));
    el.setAttribute("aria-valuetext", formatBytes(n));
    tip ??= document.body.appendChild(h("div", { class: "map-tip", role: "status" }));
    tip.textContent = `${left.name}: ${formatBytes(n)}`;
    tip.style.left = `${x}px`;
    tip.style.top = `${y}px`;
  };
  const commit = () => {
    tip?.remove();
    tip = null;
    el.classList.remove("dragging");
    if (size === left.size) {
      if (!free) rightEl?.remove();
      rightEl = free?.el ?? null;
      return;
    }
    void queueResize(d, part, size).then((err) => {
      if (err) {
        alertDialog("Can't resize this partition", err);
        render();
      } else {
        detailEl.querySelector<HTMLElement>(`.map-divider[data-for="${CSS.escape(left.key)}"]`)?.focus();
      }
    });
  };
  let startX = 0;
  el.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    e.stopPropagation();
    el.setPointerCapture(e.pointerId);
    el.classList.add("dragging");
    el.focus();
    startX = e.clientX;
  });
  el.addEventListener("pointermove", (e) => {
    if (!el.hasPointerCapture(e.pointerId)) return;
    const width = map.getBoundingClientRect().width;
    const n = snap(left.size + ((e.clientX - startX) / Math.max(width, 1)) * d.size);
    const r = el.getBoundingClientRect();
    show(n, e.clientX, r.top);
  });
  el.addEventListener("pointerup", (e) => {
    if (el.hasPointerCapture(e.pointerId)) el.releasePointerCapture(e.pointerId);
    commit();
  });
  el.addEventListener("keydown", (e) => {
    const k = step * (e.shiftKey ? 10 : 1);
    let n: number | null = null;
    if (e.key === "ArrowRight") n = snap(size + k);
    else if (e.key === "ArrowLeft") n = snap(size - k);
    else if (e.key === "Home") n = info.min;
    else if (e.key === "End") n = info.max;
    if (n == null) return;
    e.preventDefault();
    e.stopPropagation();
    const r = el.getBoundingClientRect();
    show(n, r.left + r.width / 2, r.top);
  });
  el.addEventListener("keyup", (e) => {
    if (["ArrowRight", "ArrowLeft", "Home", "End"].includes(e.key)) commit();
  });
  el.addEventListener("blur", () => {
    tip?.remove();
    tip = null;
  });
  return el;
}

function segment(d: Disk, row: Row, key: string | null): HTMLElement {
  const selected = row.key === key;
  const status = row.kind === "new" ? "new, pending" : row.pending ? "freed by a pending change" : "";
  const mounts = row.kind === "existing" || row.kind === "deleted" ? mountPointsOf(row.part) : [];
  const mounted = mounts.length ? `mounted at ${mounts.join(", ")}` : "";
  const label = [row.fs.label, row.kind === "free" ? "" : row.name, formatBytes(row.size), mounted, status].filter(Boolean).join(", ");
  const classes = ["seg", `fs-${row.fs.key}`];
  if (selected) classes.push("selected");
  if (row.kind === "new") classes.push("new");
  if (row.pending) classes.push("pending");
  if (row.formatted) classes.push("formatted");
  if (row.resized) classes.push("resized");
  return h(
    "div",
    {
      class: classes.join(" "),
      role: "option",
      "aria-selected": String(selected),
      "aria-label": label,
      title: label,
      tabindex: selected ? "0" : "-1",
      "data-id": row.key,
      onclick: (e: Event) => {
        select(d, row.key, true);
        if (isDoubleClick(e)) onRowDoubleClick(d, row);
      },
      oncontextmenu: (e: Event) => onRowContext(d, row, e),
    },
    h(
      "span",
      { class: "seg-fs" },
      row.fs.label,
      row.kind === "new" ? h("span", { class: "badge" }, "New") : null,
      row.repair ? h("span", { class: "badge" }, "Repair") : null,
      row.formatted ? h("span", { class: "badge" }, "Format") : null,
      row.renamed ? h("span", { class: "badge" }, "Rename") : null,
      row.resized ? h("span", { class: "badge" }, "Resize") : null,
      mountedBadge(row, "badge mounted"),
      row.kind === "existing" && row.part?.locked
        ? attachTooltip(h("span", { class: "badge locked" }, icon("lock", "icon lock"), "Locked"), `Locked: ${row.part.locked}.`)
        : null,
    ),
    h("span", { class: "seg-size" }, ...sizeLine(row.size, row.kind === "free" ? "" : row.name)),
    mountedIcon(row),
  );
}

/** One entry per file system on this disk, in map order. */
function renderLegend(d: Disk): HTMLElement | null {
  const kinds = new Map<string, FsKind>();
  for (const r of rowsOf(d)) kinds.set(r.fs.key, r.fs);
  const marks = rowsOf(d).some((r) => r.kind === "new" || r.pending || r.formatted || r.resized);
  if (kinds.size === 0) return null;
  return h(
    "ul",
    { class: "legend", "aria-label": "File systems on this disk" },
    ...[...kinds.values()].map((k) => h("li", {}, swatch(k), k.label)),
    marks ? h("li", { class: "legend-pending" }, h("span", { class: "swatch pending-swatch", "aria-hidden": "true" }), "Pending change") : null,
  );
}

function swatch(fs: FsKind): HTMLElement {
  return h("span", { class: `swatch fs-${fs.key}`, "aria-hidden": "true" });
}

function idText(id: string): HTMLElement {
  return h("code", { class: "id-sub" }, id);
}

// ---------------------------------------------------------------- details panel

// ------------------------------------------------- identify partition types

/** Windows: the reader service could not be asked (said once per run). */
let readerNote: string | null = null;
let readerNoteClosed = false;

/** Windows: a partition only the device can tell, still Unknown. */
function unknownFs(p: Partition): boolean {
  return onWindows() && inApp && p.fs.key === "unknown" && p.detailsNeedAdmin && !p.locked;
}

/** Why "Identify partition types" can't run now; null when it can. */
function identifyLockReason(): string | null {
  if (demo || !onWindows()) return "Only on Windows.";
  if (applying || reading) return "Busy.";
  if (!inventory?.disks.some((d) => !d.protection.isProtected && d.partitions.some((p) => p.detailsNeedAdmin && !p.locked)))
    return "Every partition is identified.";
  return null;
}

/** "Unknown · Identify partition types" in the details panel. */
function identifyLink(p: Partition): HTMLElement {
  return h(
    "span",
    {},
    `${p.fs.label} · `,
    h("button", { type: "button", class: "link", disabled: !!identifyLockReason(), onclick: () => void identifyTypes() }, "Identify partition types"),
  );
}

/** The quiet note: the reader service could not be asked, so partitions
 *  Windows can't read show as Unknown; the way to read them anyway. */
function renderReaderNote(): HTMLElement | null {
  if (!readerNote || readerNoteClosed || demo) return null;
  return h(
    "div",
    { class: "notice quiet-note", role: "note" },
    h("p", {}, readerNote),
    h(
      "div",
      { class: "notice-actions" },
      h("button", { type: "button", class: "link", disabled: !!identifyLockReason(), onclick: () => void identifyTypes() }, "Identify partition types"),
      h("button", { type: "button", class: "link", onclick: () => { readerNoteClosed = true; render(); } }, "Dismiss"),
    ),
  );
}

/** Runs the helper read-only (one UAC prompt) and scans again: every
 *  partition Windows can't read shows its real file system until the app
 *  is closed. Nothing is written. */
async function identifyTypes(): Promise<void> {
  if (identifyLockReason() || dialogOpen()) return;
  reading = true;
  syncControls();
  statusEl.textContent = "Identifying partition types…";
  try {
    await api.identifyPartitions();
    readerNoteClosed = true;
  } catch (err) {
    alertDialog("Identify partition types", String(err));
  } finally {
    reading = false;
  }
  await load();
}

function renderDetails(d: Disk, key: string | null): HTMLElement {
  const row = tableRowsOf(d).find((r) => r.key === key);
  if (!row) return h("div", { class: "details muted" }, "Select a partition in the map to see its details.");

  if (row.kind === "free") {
    return detailsCard("Free space", fsChip(UNALLOCATED), [
      ["Size", `${formatBytes(row.size)} (${row.size.toLocaleString("en-US")} bytes)`],
      ["Contents", row.pending ? "Freed by a pending change." : "Not part of any partition."],
      ["Best used for", d.protection.isProtected ? "Nothing: this disk is protected." : bestUsedFor("free")],
    ]);
  }
  if (row.kind === "new") {
    return detailsCard(row.name, fsChip(row.fs), [
      ["File system", row.fs.label],
      ["Size", `${formatBytes(row.size)} (${row.size.toLocaleString("en-US")} bytes)`],
      ["Status", pendingTag("Pending: created when you press Apply")],
      ["Best used for", bestUsedFor(row.fs.key)],
    ]);
  }

  const p = row.part!;
  const c = p.apfsContainer;
  let used: number | null = p.freeSpace != null ? Math.max(0, p.size - p.freeSpace) : null;
  let usageNote = "";
  if (c) {
    used = c.volumes.reduce((n, v) => n + (v.capacityInUse ?? 0), 0);
    usageNote = `Shared by ${plural(c.volumes.length, "volume")}`;
  }
  const rows: [string, string | HTMLElement][] = [];
  if (row.kind === "deleted") rows.push(["Status", pendingTag("Pending: deleted when you press Apply")]);
  else if (row.formatted) rows.push(["Status", pendingTag(`Pending: erased and formatted as ${row.fs.label} “${row.name}” when you press Apply`)]);
  else if (row.repair) rows.push(["Status", pendingTag("Pending: repaired when you press Apply")]);
  if (row.renamed && !row.formatted) rows.push(["Rename", pendingTag(row.name === NO_NAME ? "Pending: its name is removed when you press Apply" : `Pending: renamed “${row.name}” when you press Apply`)]);
  if (row.resized) rows.push(["Resize", pendingTag(`Pending: ${row.size > p.size ? "grown" : "shrunk"} to ${formatBytes(row.size)} when you press Apply`)]);
  const info = row.kind === "existing" ? resizeInfoOf(d, p.id) : null;
  rows.push(
    ["File system", row.formatted ? `${p.fs.label} → ${row.fs.label}` : unknownFs(p) ? identifyLink(p) : p.fs.label],
    ["Size", `${formatBytes(p.size)} (${p.size.toLocaleString("en-US")} bytes)`],
    ...(info?.supports.resize && info.sizeReason && !lockReason(d)
      ? [["Resize range", info.sizeReason] as [string, string]]
      : info?.supports.resize && !info.reason && !lockReason(d)
      ? [["Resize range", `${info.estimated ? "About " : ""}${formatBytes(info.min)} to ${formatBytes(info.max)}${info.estimated ? " (estimated; checked when you press Apply)" : ""}`] as [string, string]]
        : []),
    ["Used / free", used != null ? usageBar(used, p.size, usageNote) : p.mountPoint ? "Unknown" : "Unknown (not mounted)"],
    ["Mount point", p.mountPoint ?? (c ? mountSummary(c) : "Not mounted")],
  );
  if (c) rows.push(["Container", containerInfo(c)]);
  rows.push(
    ["Identifier", idText(p.id)],
    ["Partition type (raw)", p.typeName ? h("code", { class: "raw" }, p.typeName) : "—"],
    ["Best used for", bestUsedFor(p.fs.key)],
  );
  return detailsCard(row.kind === "existing" ? row.name : p.displayName, fsChip(p.fs), rows);
}

function pendingTag(text: string): HTMLElement {
  return h("span", { class: "pending-text" }, text);
}

function fsChip(fs: FsKind): HTMLElement {
  return h("span", { class: `chip fs-${fs.key}` }, fs.label);
}

function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

function apfsTip(): HTMLElement {
  return attachTooltip(h("button", { type: "button", class: "info-btn", "aria-label": APFS_TIP }, icon("info")), APFS_TIP);
}

/** "APFS container disk3 · 6 volumes ⓘ" */
function containerInfo(c: ApfsContainer): HTMLElement {
  return h("span", { class: "container-info" }, "APFS container ", h("code", {}, c.id), ` · ${plural(c.volumes.length, "volume")}`, apfsTip());
}

function mountSummary(c: ApfsContainer): string {
  const mounted = c.volumes.filter((v) => v.mountPoint);
  if (mounted.length === 0) return "No volume mounted";
  const main = mounted.find((v) => v.mountPoint === "/") ?? mounted[0];
  const more = mounted.length - 1;
  return `${main.mountPoint} (${volumeName(main)})${more > 0 ? ` and ${more} more` : ""}`;
}

function volumeName(v: ApfsVolume): string {
  return v.name ?? "Unnamed volume";
}

function usageBar(used: number, size: number, note: string): HTMLElement {
  const pct = Math.min(100, Math.max(0, (used / Math.max(size, 1)) * 100));
  const free = Math.max(0, size - used);
  return h(
    "div",
    { class: "usage" },
    h(
      "div",
      { class: "usage-bar", role: "img", "aria-label": `${pct.toFixed(0)} percent used` },
      h("div", { class: "usage-fill", style: `width:${pct.toFixed(1)}%` }),
    ),
    h("span", { class: "usage-text" }, `${formatBytes(used)} used · ${formatBytes(free)} free`, note ? h("span", { class: "muted" }, ` · ${note}`) : null),
  );
}

function detailsCard(title: string, chip: HTMLElement, rows: [string, string | HTMLElement][]): HTMLElement {
  return h(
    "section",
    { class: "details", "aria-label": "Partition details" },
    h("div", { class: "details-head" }, h("h3", {}, title), chip),
    h("dl", { class: "details-grid" }, ...rows.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, v)])),
  );
}

// ---------------------------------------------------------------- table

/** Where a partition (or any volume of its APFS container) is mounted. */
function mountPointsOf(p: Partition | undefined): string[] {
  if (!p) return [];
  const points = [p.mountPoint, ...(p.apfsContainer?.volumes ?? []).map((v) => v.mountPoint)];
  return points.filter((m): m is string => !!m);
}

/** "Mounted" marker for a partition that is mounted now (not for queued
 *  rows), for every file system. */
function mountedBadge(row: Row, cls: string): HTMLElement | null {
  if (row.kind === "new" || row.kind === "free") return null;
  const points = mountPointsOf(row.part);
  return points.length ? attachTooltip(h("span", { class: cls }, "Mounted"), `Mounted at ${points.join(", ")}`) : null;
}

/** The compact form of "Mounted" in a map segment too narrow for the
 *  badge (shown by CSS once `fitSegment` hides the badges): a small icon
 *  with the same tooltip. */
function mountedIcon(row: Row): HTMLElement | null {
  if (row.kind === "new" || row.kind === "free") return null;
  const points = mountPointsOf(row.part);
  if (!points.length) return null;
  const text = `Mounted at ${points.join(", ")}`;
  return attachTooltip(h("span", { class: "seg-mounted", role: "img", "aria-label": text }, icon("mounted")), text);
}

function statusTags(row: Row): (HTMLElement | null)[] {
  return [
    mountedBadge(row, "tag mounted"),
    row.kind === "new" ? h("span", { class: "tag pending" }, "New") : null,
    row.kind === "deleted" ? h("span", { class: "tag pending" }, "Delete") : null,
    row.repair ? h("span", { class: "tag pending" }, "Repair") : null,
    row.formatted ? h("span", { class: "tag pending" }, "Format") : null,
    row.renamed ? h("span", { class: "tag pending" }, "Rename") : null,
    row.resized ? h("span", { class: "tag pending" }, "Resize") : null,
  ];
}

/**
 * Two presentations of the same rows. Neither renumbers anything:
 * - default: human names first, identifiers small and muted, APFS volumes
 *   indented under their partition;
 * - "Show identifiers": identifiers first, raw partition types, and a row
 *   per APFS container.
 * Rows follow the preview: new partitions and free space appear where they
 * will be, deleted partitions are struck through.
 */
function renderTable(d: Disk, key: string | null): HTMLElement {
  const tech = view.showIdentifiers;
  const columns = tech
    ? ["Identifier", "Name", "File system", "Partition type (raw)", "Mount point", "Size"]
    : ["Name", "File system", "Mount point", "Size"];
  const rows: HTMLElement[] = [];
  for (const r of tableRowsOf(d)) {
    const p = r.part;
    const c = p?.apfsContainer ?? null;
    const cls = [r.key === key ? "selected" : "", r.kind === "deleted" ? "deleted" : "", r.kind === "new" ? "new" : "", r.kind === "free" ? "free" : ""]
      .filter(Boolean)
      .join(" ");
    const attrs = {
      class: cls,
      onclick: (e: Event) => {
        select(d, r.key);
        if (isDoubleClick(e)) onRowDoubleClick(d, r);
      },
      oncontextmenu: (e: Event) => onRowContext(d, r, e),
    };
    const mount = r.kind === "existing" || r.kind === "deleted" ? (p?.mountPoint ?? (c ? "" : "Not mounted")) : "";
    const name = r.kind === "free" ? "Free space" : r.name;
    rows.push(
      tech
        ? h(
            "tr",
            attrs,
            h(
              "td",
              { class: "id-cell" },
              swatch(r.fs),
              p ? h("code", {}, p.id) : h("span", { class: "muted" }, r.kind === "new" ? "new" : "—"),
              c ? h("span", { class: "container-link" }, " → container ", h("code", {}, c.id)) : null,
            ),
            h("td", {}, r.name, ...statusTags(r)),
            h("td", {}, r.fs.label),
            h("td", {}, p?.typeName ? h("code", { class: "raw" }, p.typeName) : "—"),
            h("td", {}, mount),
            h("td", { class: "num" }, formatBytes(r.size)),
          )
        : h(
            "tr",
            attrs,
            h("td", { class: "name-cell" }, swatch(r.fs), h("span", { class: "name" }, name), ...statusTags(r), p ? idText(p.id) : null),
            h("td", {}, r.fs.label),
            h("td", {}, mount),
            h("td", { class: "num" }, formatBytes(r.size)),
          ),
    );
    if (c && r.kind !== "deleted") rows.push(...volumeRows(c, tech, () => select(d, r.key)));
  }
  if (rows.length === 0) {
    rows.push(h("tr", {}, h("td", { colspan: String(columns.length), class: "muted" }, "This disk has no partitions.")));
  }
  const head = h("thead", {}, h("tr", {}, ...columns.map((t) => h("th", t === "Size" ? { class: "num" } : {}, t))));
  return h("div", { class: "table-wrap" }, h("table", { class: `parts${tech ? " tech" : ""}` }, head, h("tbody", {}, ...rows)));
}

function volumeRows(c: ApfsContainer, tech: boolean, onPick?: () => void): HTMLElement[] {
  const pick: Record<string, () => void> = onPick ? { onclick: onPick } : {};
  const usedText = (v: ApfsVolume) => (v.capacityInUse != null ? `${formatBytes(v.capacityInUse)} used` : "—");
  const systemTag = (v: ApfsVolume) => (v.osInternal ? h("span", { class: "tag" }, "system") : null);
  if (!tech) {
    return c.volumes.map((v) =>
      h(
        "tr",
        { class: "sub", ...pick },
        h("td", { class: "name-cell" }, h("span", { class: "name" }, volumeName(v)), systemTag(v), idText(v.id)),
        h("td", {}, "APFS"),
        h("td", {}, v.mountPoint ?? "Not mounted"),
        h("td", { class: "num" }, usedText(v)),
      ),
    );
  }
  return [
    h(
      "tr",
      { class: "sub head" },
      h(
        "td",
        { colspan: "6" },
        h("span", { class: "container-info" }, "APFS container ", h("code", {}, c.id), ` · ${plural(c.volumes.length, "volume")} share ${formatBytes(c.size)}`, apfsTip()),
      ),
    ),
    ...c.volumes.map((v) =>
      h(
        "tr",
        { class: "sub", ...pick },
        h("td", {}, h("code", {}, v.id)),
        h("td", {}, v.name ?? "—", systemTag(v)),
        h("td", {}, "APFS volume"),
        h("td", {}, ""),
        h("td", {}, v.mountPoint ?? "Not mounted"),
        h("td", { class: "num" }, usedText(v)),
      ),
    ),
  ];
}

function renderUnattached(c: ApfsContainer): HTMLElement {
  return h(
    "section",
    { class: "disk" },
    h("h2", {}, "APFS container"),
    h("p", { class: "muted" }, containerInfo(c), ` Stored on ${c.physicalStores.join(", ") || "an unlisted device"}.`),
    h("div", { class: "table-wrap" }, h("table", { class: "parts" }, h("tbody", {}, ...volumeRows(c, view.showIdentifiers)))),
  );
}
