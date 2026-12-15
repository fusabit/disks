// Dialogs for the operations. Every change only goes into the queue; the
// one exception is the Apply dialog, which runs the queue after the user
// confirmed it. Checks are read-only and run at once.

import { api, onProgress, type Progress } from "./api";
import { h } from "./dom";
import { errorBlock } from "./details";
import { diskTitle, formatBytes } from "./format";
import type { CheckItem, CheckStatus, Disk, FsKey, FsKind, Inventory, NewFs, NewPlacement, Operation, Partition, PendingMove, Plan, ResizeInfo, TableScheme } from "./types";
import { openDialog, type Dialog } from "./ui";

const MIB = 1024 * 1024;
type Submit<T> = (value: T) => Promise<string | null>;

function segmented<T extends string>(
  label: string,
  options: { value: T; label: string }[],
  initial: T,
  onChange: (v: T) => void,
): HTMLElement {
  const group = h("div", { class: "segmented", role: "radiogroup", "aria-label": label });
  const buttons = options.map((o) =>
    h(
      "button",
      {
        type: "button",
        role: "radio",
        "aria-checked": String(o.value === initial),
        onclick: () => {
          for (const b of buttons) b.setAttribute("aria-checked", String(b === btn(o.value)));
          onChange(o.value);
        },
        "data-value": o.value,
      },
      o.label,
    ),
  );
  const btn = (v: T) => buttons.find((b) => b.dataset.value === v)!;
  group.append(...buttons);
  return group;
}

/** The Name field: an optional name with a live message from core under it
 *  (what is refused and why, or what an empty name becomes). */
function nameField(initial: string, getFs: () => NewFs): { input: HTMLInputElement; el: HTMLElement; refresh: () => void } {
  const input = h("input", { type: "text", class: "input", value: initial, spellcheck: "false", autocomplete: "off", "aria-label": "Name (optional)" }) as HTMLInputElement;
  const note = h("div", { class: "field-help name-note", "aria-live": "polite" });
  let seq = 0;
  const refresh = () => {
    const mine = ++seq;
    const fs = getFs();
    void api.checkName(fs, input.value).then((r) => {
      if (mine !== seq) return;
      const typed = input.value.trim();
      input.placeholder = NO_DEFAULT_NAME.includes(fs) ? "Optional" : "Optional (default name)";
      input.classList.toggle("invalid", !!r.error);
      note.className = `field-help name-note${r.error ? " form-error" : ""}`;
      if (r.error) note.textContent = r.error;
      else if (typed === "") note.textContent = r.effective ? `Left empty: it will be named “${r.effective}”.` : "Left empty: the partition gets no name.";
      else if (r.effective !== typed) note.textContent = `It will be saved as “${r.effective}”.`;
      else note.textContent = "";
    });
  };
  input.addEventListener("input", refresh);
  return { input, el: field("Name (optional)", input, note), refresh };
}

function field(label: string, control: HTMLElement, help?: HTMLElement | string): HTMLElement {
  return h("div", { class: "field" }, h("div", { class: "field-label" }, label), control, help ? h("div", { class: "field-help" }, help) : null);
}

// ---------------------------------------------------------------- new partition table

export function newTableDialog(d: Disk, partitions: number, submit: Submit<TableScheme>): void {
  let scheme: TableScheme = "gpt";
  const error = h("p", { class: "form-error", role: "alert" });
  const help = h("span", {});
  const setHelp = () => {
    help.textContent =
      scheme === "gpt"
        ? "GPT: the modern choice for Macs and PCs. Required for APFS."
        : "MBR: for older PCs and devices that don't understand GPT. FAT32 and exFAT only.";
  };
  setHelp();
  const what =
    partitions === 0
      ? "This disk has no partitions, so nothing is lost."
      : `It erases every partition on ${diskTitle(d)} (${partitions === 1 ? "1 partition" : `${partitions} partitions`}). All data on them is lost when you press Apply.`;
  openDialog({
    title: "New Partition Table",
    body: [
      field(
        "Partition table",
        segmented("Partition table", [{ value: "gpt", label: "GPT" }, { value: "mbr", label: "MBR" }], scheme, (v) => {
          scheme = v;
          setHelp();
        }),
        help,
      ),
      h("div", { class: "notice warn-box", role: "note" }, h("strong", {}, "This erases the whole disk."), h("p", {}, what)),
      h("p", { class: "muted small" }, "The change is only queued. Nothing is written until you press Apply and confirm."),
      error,
    ],
    buttons: [
      { label: "Cancel" },
      {
        label: "Add to Queue",
        kind: "danger",
        action: async () => {
          const err = await submit(scheme);
          error.textContent = err ?? "";
          return err ? false : undefined;
        },
      },
    ],
  });
}

// ---------------------------------------------------------------- new partition

/** Every file system New Partition and Format offer, in core's order
 *  (`NewFs::ALL`). The help says what each is for; the sizes come from
 *  core (`fsLimitText`). */
const FS_OPTIONS: { value: NewFs; label: string; help: string }[] = [
  { value: "apfs", label: "APFS", help: "Macs only. Needs a GPT partition table." },
  { value: "exfat", label: "exFAT", help: "Mac, Windows and Linux; files of any size." },
  { value: "fat32", label: "FAT32", help: "Works almost everywhere; files under 4 GB. Name: up to 11 capital letters." },
  { value: "fat16", label: "FAT16", help: "Old devices, cameras and small cards; files under 2 GB. Name: up to 11 capital letters." },
  { value: "hfsPlus", label: "HFS+", help: "Older Macs (Mac OS Extended, journaled). Name: up to 255 characters." },
  { value: "ntfs", label: "NTFS", help: "Windows. macOS can read it but not write to it. Name: up to 32 characters." },
  { value: "ext4", label: "ext4", help: "Linux. macOS can't open it without extra software. Name: up to 16 characters." },
  { value: "ext3", label: "ext3", help: "Linux, older systems (journaled). macOS can't open it without extra software. Name: up to 16 characters." },
  { value: "ext2", label: "ext2", help: "Linux, no journal: older systems and small flash media. macOS can't open it without extra software. Name: up to 16 characters." },
];

/** The file systems this platform can make: those core gave limits for
 *  (`new_fs_limits`; Windows: exFAT, FAT32, FAT16, NTFS). Every one
 *  before the limits are loaded (demo data in a plain browser). */
function fsOptions(): typeof FS_OPTIONS {
  return fsLimits.size === 0 ? FS_OPTIONS : FS_OPTIONS.filter((o) => fsLimits.has(o.value));
}

/** `fs` if this platform can make it, else exFAT. */
function offered(fs: NewFs): NewFs {
  return fsOptions().some((o) => o.value === fs) ? fs : "exfat";
}

/** File systems made without a name when the field is left empty. */
const NO_DEFAULT_NAME: NewFs[] = ["ext4", "ext3", "ext2", "ntfs"];

/** Colour class key of a new file system. */
function fsKey(fs: NewFs): FsKey {
  return fs === "hfsPlus" ? "hfsplus" : fs;
}

const MB = 1e6;

/** Partition sizes each file system takes, from core (`new_fs_limits`),
 *  loaded once at startup. Core checks them again on every change. */
const fsLimits = new Map<NewFs, { min: number; max: number | null }>();

export async function loadFsLimits(): Promise<void> {
  try {
    for (const l of await api.fsLimits()) fsLimits.set(l.fs, { min: l.min, max: l.max });
  } catch {
    // Demo data in a plain browser: core checks nothing there anyway.
  }
}

/** Smallest new partition per file system (core's `min_size`). */
export const minSizeFor = (f: NewFs): number => fsLimits.get(f)?.min ?? 16 * MIB;
/** Whether this platform can make `f` (Windows makes fewer than macOS). */
export const canMake = (f: NewFs): boolean => fsLimits.size === 0 || fsLimits.has(f);
/** Largest, or Infinity (core's `max_size`). */
const maxSizeFor = (f: NewFs): number => fsLimits.get(f)?.max ?? Infinity;

/** "FAT32: at least 274 MB" / "FAT16: 34.6 MB to 2.1 GB": core's limits
 *  (the smallest is the same one Resize/Move keeps, so the partition can
 *  be resized later). */
function fsSizeRange(f: NewFs): string {
  const label = FS_OPTIONS.find((o) => o.value === f)?.label ?? f;
  const max = maxSizeFor(f);
  return Number.isFinite(max)
    ? `${label}: ${formatBytes(minSizeFor(f))} to ${formatBytes(max)}`
    : `${label}: at least ${formatBytes(minSizeFor(f))}`;
}

function fsLimitText(f: NewFs): string {
  return `${fsSizeRange(f)}.`;
}

/** Marks the file-system buttons whose sizes don't fit `size` (they stay
 *  selectable; core then says why). */
function markFits(group: HTMLElement, size: number): void {
  for (const b of group.querySelectorAll<HTMLButtonElement>("button[data-value]")) {
    const f = b.dataset.value as NewFs;
    const fits = size >= minSizeFor(f) && size <= maxSizeFor(f);
    b.classList.toggle("no-fit", !fits);
    b.title = fits ? "" : `${b.textContent}: ${fsLimitText(f)}`;
  }
}

/** 1, 2 or 5 × 10ⁿ MB (decimal, like the sizes shown), about 1/200 of the range. */
/** One label above a size bar: its text and where its segment ends (in %
 *  of the bar). An empty text hides it. */
interface BarLabel {
  el: HTMLElement;
  end: number;
  text: string;
}

const LABEL_GAP = 10;

/** Puts each label so it ends where its segment ends; then shifts labels
 *  that would overlap the next one or leave the bar (labels in order, left
 *  to right). */
function placeLabels(row: HTMLElement, labels: BarLabel[]): void {
  for (const l of labels) {
    l.el.textContent = l.text;
    l.el.hidden = !l.text;
  }
  const width = row.clientWidth;
  if (!width) {
    requestAnimationFrame(() => row.isConnected && placeLabels(row, labels));
    return;
  }
  const shown = labels.filter((l) => l.text);
  const w = shown.map((l) => l.el.offsetWidth);
  const left = shown.map((l, i) => (l.end / 100) * width - w[i]);
  // From the right: never past the bar's end or into the next label.
  for (let i = shown.length - 1; i >= 0; i--) {
    const limit = i === shown.length - 1 ? width : left[i + 1] - LABEL_GAP;
    left[i] = Math.min(left[i], limit - w[i]);
  }
  // From the left: never before the bar's start or into the label before.
  for (let i = 0; i < shown.length; i++) {
    const limit = i === 0 ? 0 : left[i - 1] + w[i - 1] + LABEL_GAP;
    left[i] = Math.max(left[i], limit);
  }
  shown.forEach((l, i) => (l.el.style.left = `${left[i]}px`));
}

function labelRow(...labels: HTMLElement[]): HTMLElement {
  return h("div", { class: "size-labels", "aria-hidden": "true" }, ...labels);
}

export function snapStep(max: number): number {
  const target = Math.max(1, max / MB / 200);
  const p = 10 ** Math.floor(Math.log10(target));
  const n = [1, 2, 5, 10].find((m) => m * p >= target) ?? 10;
  return n * p * MB;
}

/** Where a new partition can go: core's `new_placement` (the same rule
 *  in a plain browser with demo data, where core is not there). */
async function placementIn(free: { offset: number; size: number }): Promise<NewPlacement> {
  const minStart = Math.ceil(free.offset / MIB) * MIB;
  const fallback = { minStart, maxEnd: Math.max(minStart, Math.floor((free.offset + free.size - MIB) / MIB) * MIB) };
  try {
    return (await api.newPlacement(free.offset, free.size)) ?? { minStart, maxEnd: minStart };
  } catch {
    return fallback;
  }
}

/** New Partition, placed anywhere in the free space: free space before,
 *  size and free space after, like Move/Resize (the same component), with
 *  core's placement range. */
export async function newPartitionDialog(opts: {
  disk: Disk;
  free: { offset: number; size: number };
  tryOp: (op: Operation) => Promise<Plan>;
  submit: Submit<Operation>;
}): Promise<void> {
  const { disk: d, free } = opts;
  const pl = await placementIn(free);
  let fs: NewFs = "exfat";
  const lo = pl.minStart;
  const hi = Math.max(pl.minStart, pl.maxEnd);
  /** The largest size at a start: up to the end of the free space. Sizes
   *  a file system can't take stay reachable, and core's check says why. */
  const maxAt = (s: number) => Math.max(0, hi - s);
  let name = "";

  const fsHelp = h("span", {});
  const nameFld = nameField(name, () => fs);
  const nameInput = nameFld.input;
  const summary = h("p", { class: "summary-line", "aria-live": "polite" });
  const sizeLimit = h("p", { class: "muted small size-limit" });
  /** "FAT32: at least 274 MB", and when the free space is smaller, so. */
  const sizeLimitText = () =>
    maxAt(lo) < minSizeFor(fs) ? `${fsSizeRange(fs)}: this free space is too small for it.` : `${fsSizeRange(fs)}.`;
  let dialog: Dialog | undefined;
  const op = (): Operation => ({
    kind: "createPartition",
    disk: d.id,
    offset: free.offset,
    size: ed.size,
    fs,
    name,
    // At the first MiB core places it there by itself.
    ...(ed.start !== lo ? { start: ed.start } : {}),
  });
  const check = liveCheck(summary, "Add to Queue", () => dialog, () => opts.tryOp(op()));
  const ed = placementEditor({
    lo,
    hi,
    start: lo,
    size: maxAt(lo),
    sizeLabel: "Size",
    fillClass: () => `size-fill fs-${fsKey(fs)} new`,
    // Never smaller than the file system's smallest size, dragged or
    // typed (core refuses it too).
    min: () => minSizeFor(fs),
    maxAt,
    fixedSize: () => false,
    canMove: () => true,
    edgeRange: (end) => [lo, Math.max(lo, Math.floor((end - minSizeFor(fs)) / MIB) * MIB)],
    home: null,
    fixedReason: () => "",
    onChange: () => {
      markFits(fsGroup, ed.size);
      check.run();
    },
  });
  nameInput.addEventListener("input", () => {
    name = nameInput.value;
    check.run();
  });
  const commit = () => {
    ed.commit();
    name = nameInput.value;
  };

  const setFs = (v: NewFs) => {
    const max = maxAt(ed.start);
    const wasMax = ed.size >= max || ed.size >= maxSizeFor(fs);
    fs = v;
    const help = `${FS_OPTIONS.find((o) => o.value === v)!.help} ${fsLimitText(v)}`;
    // A size that was "as large as possible" follows the new file
    // system's own largest size, and says so.
    const fsMax = maxSizeFor(v);
    let size = wasMax ? max : ed.size;
    if (wasMax && fsMax < max) {
      fsHelp.textContent = `${help} The size was set to its largest, ${formatBytes(fsMax)}.`;
      size = Math.floor(fsMax / MIB) * MIB;
    } else fsHelp.textContent = help;
    // Never below the new file system's smallest size.
    if (size < minSizeFor(v)) size = Math.min(minSizeFor(v), maxAt(ed.start));
    sizeLimit.textContent = sizeLimitText();
    nameFld.refresh();
    ed.set(ed.start, size);
    markFits(fsGroup, size);
    check.run();
  };
  const fsGroup = segmented("File system", fsOptions(), fs, setFs);

  dialog = openDialog({
    title: "New Partition",
    wide: true,
    body: [
      h("p", { class: "muted small" }, `In ${formatBytes(free.size)} of free space on ${diskTitle(d)}.`),
      field("File system", fsGroup, fsHelp),
      nameFld.el,
      ed.fields,
      sizeLimit,
      ed.labels,
      ed.bar,
      h("p", { class: "muted small" }, "Drag either edge, or drag the partition to place it at the start, the end or anywhere in the free space; or type the sizes."),
      summary,
      h("p", { class: "muted small" }, "The partition is only queued. Nothing is written until you press Apply and confirm."),
    ],
    buttons: [
      { label: "Cancel" },
      {
        label: "Add to Queue",
        kind: "primary",
        disabled: true,
        action: async () => {
          commit();
          if (!(await check.now())) return false;
          const err = await opts.submit(op());
          if (err) {
            summary.className = "summary-line form-error";
            summary.textContent = err;
            return false;
          }
          return undefined;
        },
      },
    ],
  });
  submitOnEnter(nameInput, () => dialog, "Add to Queue", commit, check);
  for (const el of ed.inputs) submitOnEnter(el, () => dialog, "Add to Queue", commit, check);
  ed.sync();
  setFs(fs);
  nameInput.focus();
  nameInput.select();
}

// ---------------------------------------------------------------- format

/** Live validation through core: `tryOp` plans the queue plus a candidate.
 *  A pending check leaves the button as it is: disabling it while the
 *  pointer is on its way (a field's blur re-checks) would swallow the click.
 *  The button's action calls `now()`, which checks the latest values. */
function liveCheck(summary: HTMLElement, button: string, getDialog: () => Dialog | undefined, plan: () => Promise<Plan>) {
  let seq = 0;
  let timer: number | undefined;
  let valid = false;
  async function now(): Promise<boolean> {
    window.clearTimeout(timer);
    const mine = ++seq;
    const p = await plan();
    if (mine !== seq) return false;
    valid = !p.error;
    summary.className = p.error ? "summary-line form-error" : "summary-line";
    summary.textContent = p.error ? p.error.message : (p.steps[p.steps.length - 1]?.summary ?? "");
    getDialog()?.setDisabled(button, !valid);
    return valid;
  }
  return {
    get valid() {
      return valid;
    },
    run(): void {
      valid = false;
      window.clearTimeout(timer);
      timer = window.setTimeout(() => void now(), 120);
    },
    now,
  };
}

/** Enter in a field: same as clicking the button, even while it waits for a check. */
function submitOnEnter(input: HTMLElement, getDialog: () => Dialog | undefined, button: string, commit: () => void, check: { now(): Promise<boolean> }): void {
  input.addEventListener("keydown", async (e) => {
    if (e.key !== "Enter" || e.isComposing) return;
    e.preventDefault();
    commit();
    if (await check.now()) getDialog()?.el.querySelector<HTMLButtonElement>(`button[data-label="${button}"]`)?.click();
  });
}

export function formatDialog(opts: {
  disk: Disk;
  part: Partition;
  size: number;
  tryOp: (op: Operation) => Promise<Plan>;
  submit: Submit<Operation>;
}): void {
  const { disk: d, part } = opts;
  const current: Partial<Record<FsKey, NewFs>> = {
    apfs: "apfs",
    exfat: "exfat",
    fat32: "fat32",
    fat16: "fat16",
    hfsplus: "hfsPlus",
    ext4: "ext4",
    ext3: "ext3",
    ext2: "ext2",
    ntfs: "ntfs",
  };
  let fs: NewFs = offered(current[part.fs.key] ?? "exfat");
  if (fs === "apfs" && d.scheme.kind === "mbr") fs = "exfat";
  let name = part.volumeName ?? "";

  const fsHelp = h("span", {});
  const nameFld = nameField(name, () => fs);
  const nameInput = nameFld.input;
  const summary = h("p", { class: "summary-line", "aria-live": "polite" });
  const op = (): Operation => ({ kind: "formatPartition", disk: d.id, partition: part.id, offset: part.offset, fs, name });
  let dialog: Dialog | undefined;
  const check = liveCheck(summary, "Add to Queue", () => dialog, () => opts.tryOp(op()));

  const setFs = (v: NewFs) => {
    fs = v;
    fsHelp.textContent = `${FS_OPTIONS.find((o) => o.value === v)!.help} ${fsLimitText(v)}`;
    nameFld.refresh();
    check.run();
  };
  const fsGroup = segmented("File system", fsOptions(), fs, setFs);
  markFits(fsGroup, opts.size);
  nameInput.addEventListener("input", () => {
    name = nameInput.value;
    check.run();
  });

  dialog = openDialog({
    title: "Format Partition",
    wide: true,
    body: [
      h("p", { class: "muted small" }, `${part.displayName} · ${part.fs.label} · ${formatBytes(opts.size)} on ${diskTitle(d)}.`),
      field("New file system", fsGroup, fsHelp),
      nameFld.el,
      h("div", { class: "notice warn-box", role: "note" }, h("strong", {}, "All data on this partition will be erased."), h("p", {}, "The partition keeps its place and size; everything stored on it is lost when you press Apply.")),
      summary,
      h("p", { class: "muted small" }, "The change is only queued. Nothing is written until you press Apply and confirm."),
    ],
    buttons: [
      { label: "Cancel" },
      {
        label: "Add to Queue",
        kind: "danger",
        disabled: true,
        action: async () => {
          name = nameInput.value;
          if (!(await check.now())) return false;
          const err = await opts.submit(op());
          if (err) {
            summary.className = "summary-line form-error";
            summary.textContent = err;
            return false;
          }
          return undefined;
        },
      },
    ],
  });
  submitOnEnter(nameInput, () => dialog, "Add to Queue", () => (name = nameInput.value), check);
  setFs(fs);
  nameInput.focus();
  nameInput.select();
}

// ---------------------------------------------------------------- rename

/** Rename…: a new name for the partition's file system, nothing else
 *  changes. The name is checked live by core (`rename_check`): the file
 *  system's own rules plus characters that cause problems on macOS,
 *  Windows or Linux. Only queued. */
export function renameDialog(opts: {
  disk: Disk;
  part: Partition;
  fs: FsKind;
  current: string;
  tryOp: (op: Operation) => Promise<Plan>;
  submit: Submit<Operation>;
}): void {
  const { disk: d, part, fs } = opts;
  // Only root can read it: likely ext or NTFS; checked again at Apply.
  const unread = part.detailsNeedAdmin && fs.key === "unknown";
  const canBeEmpty = unread || ["ext2", "ext3", "ext4", "ntfs"].includes(fs.key);
  const input = h("input", { type: "text", class: "input", value: opts.current, spellcheck: "false", autocomplete: "off", "aria-label": "New name" }) as HTMLInputElement;
  input.placeholder = canBeEmpty ? "No name" : "";
  const note = h("div", { class: "field-help name-note", "aria-live": "polite" });
  const summary = h("p", { class: "summary-line", "aria-live": "polite" });
  const op = (): Operation => ({ kind: "renamePartition", disk: d.id, partition: part.id, offset: part.offset, name: input.value });
  let dialog: Dialog | undefined;
  const check = liveCheck(summary, "Add to Queue", () => dialog, () => opts.tryOp(op()));
  let seq = 0;
  const refresh = () => {
    const mine = ++seq;
    void api.checkRename(fs.key, input.value, unread).then((r) => {
      if (mine !== seq) return;
      const typed = input.value.trim();
      input.classList.toggle("invalid", !!r.error);
      note.className = `field-help name-note${r.error ? " form-error" : ""}`;
      if (r.error) note.textContent = r.error;
      else if (typed === "") note.textContent = "Left empty: the partition gets no name.";
      else if (r.effective !== typed) note.textContent = `It will be saved as “${r.effective}”.`;
      else note.textContent = "";
    });
    check.run();
  };
  input.addEventListener("input", refresh);
  const rules: Partial<Record<FsKey, string>> = {
    apfs: "APFS: up to 255 characters.",
    hfsplus: "HFS+: up to 255 characters.",
    exfat: "exFAT: up to 11 characters.",
    fat32: "FAT32: up to 11 letters A–Z, digits and a few signs; stored in capitals.",
    fat16: "FAT16: up to 11 letters A–Z, digits and a few signs; stored in capitals.",
    fat12: "FAT12: up to 11 letters A–Z, digits and a few signs; stored in capitals.",
    ntfs: "NTFS: up to 32 characters; may be empty.",
    ext2: "ext2: up to 16 bytes; may be empty.",
    ext3: "ext3: up to 16 bytes; may be empty.",
    ext4: "ext4: up to 16 bytes; may be empty.",
  };
  dialog = openDialog({
    title: "Rename Partition",
    body: [
      h("p", { class: "muted small" }, `${part.displayName} · ${fs.label} · ${formatBytes(part.size)} on ${diskTitle(d)}.`),
      field("New name", input, note),
      h("p", { class: "field-help" }, `${rules[fs.key] ?? ""} Not allowed anywhere: \\ / : * ? " < > | and control characters.`),
      h("p", { class: "muted small" }, "Only the name changes; the data stays. The change is only queued. Nothing is written until you press Apply and confirm."),
      summary,
    ],
    buttons: [
      { label: "Cancel" },
      {
        label: "Add to Queue",
        kind: "primary",
        disabled: true,
        action: async () => {
          if (!(await check.now())) return false;
          const err = await opts.submit(op());
          if (err) {
            summary.className = "summary-line form-error";
            summary.textContent = err;
            return false;
          }
          return undefined;
        },
      },
    ],
  });
  submitOnEnter(input, () => dialog, "Add to Queue", () => {}, check);
  refresh();
  input.focus();
  input.select();
}

// ---------------------------------------------------------------- placement

/** Free space before, size and free space after, with a bar where either
 *  edge or the whole partition can be dragged: one component for the
 *  Move/Resize dialog and New Partition. The limits come from core
 *  (`ResizeInfo`, `NewPlacement`); starts snap to whole MiB. */
interface PlacementEditor {
  fields: HTMLElement;
  labels: HTMLElement;
  bar: HTMLElement;
  inputs: HTMLInputElement[];
  beforeInput: HTMLInputElement;
  sizeInput: HTMLInputElement;
  readonly start: number;
  readonly size: number;
  /** Sets both (already within the limits) and redraws. */
  set(start: number, size: number): void;
  /** Takes typed values as they stand (also while a field has focus). */
  commit(): void;
  /** Handles and fields follow `canMove` and `fixedSize`. */
  sync(): void;
  redraw(): void;
}

function placementEditor(o: {
  /** The span the partition may cover: its first start and last end. */
  lo: number;
  hi: number;
  start: number;
  size: number;
  sizeLabel: string;
  fillClass: () => string;
  min: () => number;
  /** The largest size at a start. */
  maxAt: (start: number) => number;
  /** Moved at its size, never resized (exFAT). */
  fixedSize: () => boolean;
  canMove: () => boolean;
  /** Where the start may go with the end kept at `end`. */
  edgeRange: (end: number) => [number, number];
  /** A partition's own start (maybe not a whole MiB): a start within a
   *  MiB of it stays there. Null for a new partition. */
  home: number | null;
  /** Why the start can't change, when it can't. */
  fixedReason: () => string;
  onChange: () => void;
}): PlacementEditor {
  const { lo, hi } = o;
  const span = Math.max(1, hi - lo);
  const step = snapStep(span);
  let start = o.start;
  let size = o.size;
  const input = (label: string) => h("input", { type: "text", class: "input size-input", inputmode: "decimal", "aria-label": label }) as HTMLInputElement;
  const beforeInput = input("Free space before");
  const sizeInput = input(o.sizeLabel);
  const afterInput = input("Free space after");
  const unitSelect = h("select", { class: "input unit", "aria-label": "Unit" }, h("option", { value: "MB" }, "MB"), h("option", { value: "GB" }, "GB")) as HTMLSelectElement;
  const before = h("div", { class: "size-rest size-before" });
  const fill = h("div", { class: o.fillClass() });
  const rest = h("div", { class: "size-rest" });
  const left = h("div", { class: "size-handle", role: "slider", tabindex: "0", "aria-label": "Start of the partition" });
  const right = h("div", { class: "size-handle", role: "slider", tabindex: "0", "aria-label": "End of the partition" });
  const beforeLabel = h("span", { class: "size-label free" });
  const sizeLbl = h("span", { class: "size-label" });
  const afterLabel = h("span", { class: "size-label free" });
  const labels = labelRow(beforeLabel, sizeLbl, afterLabel);
  const bar = h("div", { class: "size-bar" }, before, fill, rest, left, right);
  let edited = false;
  /** A start near the partition's own stays there. */
  const atHome = (s: number) => (o.home != null && Math.abs(s - o.home) < MIB ? o.home : s);

  const unit = () => (unitSelect.value === "GB" ? 1e9 : 1e6);
  const shown = (n: number) => {
    const v = n / unit();
    return unit() === 1e9 ? String(Math.round(v * 100) / 100) : String(Math.round(v));
  };
  function fillFields(): void {
    beforeInput.value = shown(start - lo);
    sizeInput.value = shown(size);
    afterInput.value = shown(Math.max(0, hi - start - size));
  }
  function showFields(): void {
    unitSelect.value = span >= 1e10 ? "GB" : "MB";
    fillFields();
    edited = false;
  }
  function drawBar(): void {
    const pct = (n: number) => Math.min(100, Math.max(0, (n / span) * 100));
    const b = pct(start - lo);
    const f = Math.min(100 - b, pct(size));
    const a = Math.max(0, 100 - b - f);
    fill.className = o.fillClass();
    before.style.left = "0";
    before.style.width = `${b}%`;
    fill.style.left = `${b}%`;
    fill.style.width = `${f}%`;
    rest.style.left = `${b + f}%`;
    rest.style.width = `${a}%`;
    before.hidden = b <= 0;
    rest.hidden = a <= 0;
    left.style.left = `${b}%`;
    right.style.left = `${b + f}%`;
    for (const [el, now, lo2, hi2] of [
      [left, start, lo, start + size - o.min()],
      [right, size, o.min(), o.maxAt(start)],
    ] as const) {
      el.setAttribute("aria-valuemin", String(lo2));
      el.setAttribute("aria-valuemax", String(hi2));
      el.setAttribute("aria-valuenow", String(now));
    }
    left.setAttribute("aria-valuetext", `${formatBytes(start - lo)} free before it`);
    right.setAttribute("aria-valuetext", formatBytes(size));
    const freeAfter = Math.max(0, hi - start - size);
    placeLabels(labels, [
      { el: beforeLabel, end: b, text: start > lo ? `${formatBytes(start - lo)} free before it` : "" },
      { el: sizeLbl, end: b + f, text: formatBytes(size) },
      { el: afterLabel, end: 100, text: freeAfter > 0 ? `${formatBytes(freeAfter)} free after it` : "" },
    ]);
  }
  /** Sets start and size within the limits; starts snap to whole MiB. */
  function place(s: number, n: number, keep: "end" | "size" | "start"): void {
    const end = start + size;
    let ns = Math.round(s / MIB) * MIB;
    if (ns < lo) ns = lo;
    if (ns !== o.home && ns % MIB) ns = Math.ceil(ns / MIB) * MIB;
    if (keep === "end") {
      const [first, last] = o.edgeRange(end);
      ns = Math.min(Math.max(ns, first), last);
      if (!o.canMove()) ns = start;
      start = atHome(ns);
      size = end - start;
    } else if (keep === "size") {
      if (!o.canMove()) return;
      // As far right as it fits, still on a whole MiB.
      ns = Math.min(ns, Math.floor((hi - n) / MIB) * MIB);
      start = Math.max(lo, atHome(ns));
    } else {
      const max = o.maxAt(start);
      size = n >= max ? max : n <= o.min() ? o.min() : Math.round(n / MB) * MB;
    }
    showFields();
    drawBar();
    o.onChange();
  }
  const snapped = (n: number) => Math.round(n / step) * step;
  let drag: { what: "left" | "right" | "move"; grab: number } | null = null;
  const at = (e: PointerEvent) => {
    const r = bar.getBoundingClientRect();
    return lo + Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)) * span;
  };
  bar.addEventListener("pointerdown", (e) => {
    const x = at(e);
    const near = (b: number) => Math.abs(x - b) < span / 50;
    const canMove = o.canMove();
    let what: "left" | "right" | "move" = near(start + size)
      ? "right"
      : canMove && (near(start) || x < start)
        ? "left"
        : canMove && x > start && x < start + size
          ? "move"
          : "right";
    if (o.fixedSize()) {
      if (!canMove) return;
      what = "move";
    }
    drag = { what, grab: x - start };
    bar.classList.add("dragging");
    bar.setPointerCapture(e.pointerId);
    if (what !== "move") (what === "left" ? left : right).focus();
    if (what === "right") place(start, snapped(x) - start, "start");
    else if (what === "left" && !near(start)) place(snapped(x), size, "end");
  });
  bar.addEventListener("pointermove", (e) => {
    if (!drag || !bar.hasPointerCapture(e.pointerId)) return;
    const x = at(e);
    if (drag.what === "right") place(start, snapped(x) - start, "start");
    else if (drag.what === "left") place(snapped(x), size, "end");
    else place(snapped(x - drag.grab), size, "size");
  });
  const endDrag = () => {
    drag = null;
    bar.classList.remove("dragging");
  };
  bar.addEventListener("pointerup", endDrag);
  bar.addEventListener("pointercancel", endDrag);
  const keys = (el: HTMLElement, f: (delta: number, key: string) => void) =>
    el.addEventListener("keydown", (e) => {
      const k = step * (e.shiftKey ? 10 : 1);
      const moves: Record<string, number> = { ArrowRight: k, ArrowUp: k, ArrowLeft: -k, ArrowDown: -k };
      if (e.key in moves) f(moves[e.key], e.key);
      else if (e.key === "Home" || e.key === "End") f(0, e.key);
      else return;
      e.preventDefault();
    });
  keys(right, (delta, key) => place(start, key === "Home" ? o.min() : key === "End" ? o.maxAt(start) : snapped(size + delta), "start"));
  keys(left, (delta, key) => place(key === "Home" ? lo : key === "End" ? start + size - o.min() : snapped(start + delta), size, "end"));

  const num = (el: HTMLInputElement) => {
    const v = parseFloat(el.value.replace(",", "."));
    return Number.isFinite(v) ? Math.round(v * unit()) : null;
  };
  /** Typed values are checked as typed, so out of range is said. Free
   *  space before moves the partition (its size stays); the size and free
   *  space after move its end. */
  const typed = (which: "before" | "size" | "after") => {
    const v = which === "before" ? num(beforeInput) : which === "size" ? num(sizeInput) : num(afterInput);
    if (v == null) return;
    if (which === "before") {
      start = atHome(Math.round((lo + v) / MIB) * MIB);
      // The size stays where it fits; otherwise the end stays at the
      // last place it can be, and the partition shrinks from the left.
      if (!o.fixedSize() && start + size > hi) size = hi - start;
    } else if (which === "size") {
      if (o.fixedSize()) return;
      size = v;
    }
    else if (o.fixedSize()) start = Math.round((hi - v - size) / MIB) * MIB;
    else size = hi - start - v;
    drawBar();
    o.onChange();
  };
  let lastTyped: "before" | "size" | "after" = "size";
  const commit = () => {
    if (!edited) return;
    typed(lastTyped);
    if (start >= lo && size >= o.min() && size <= o.maxAt(start) && start + size <= hi) showFields();
  };
  for (const [el, which] of [
    [beforeInput, "before"],
    [sizeInput, "size"],
    [afterInput, "after"],
  ] as const) {
    el.addEventListener("input", () => {
      edited = true;
      lastTyped = which;
      typed(which);
    });
    el.addEventListener("blur", commit);
  }
  unitSelect.addEventListener("change", fillFields);

  return {
    fields: h(
      "div",
      { class: "size-fields" },
      field("Free space before", beforeInput),
      field(o.sizeLabel, sizeInput),
      field("Free space after", afterInput),
      field("Unit", unitSelect),
    ),
    labels,
    bar,
    inputs: [beforeInput, sizeInput, afterInput],
    beforeInput,
    sizeInput,
    get start() {
      return start;
    },
    get size() {
      return size;
    },
    set(s: number, n: number) {
      start = s;
      size = n;
      showFields();
      drawBar();
    },
    commit,
    sync() {
      const canMove = o.canMove();
      const fixed = o.fixedSize();
      // Moved at its size: no edge handles, the whole partition is
      // dragged (hand cursor); its size is shown, read-only.
      left.hidden = !canMove || fixed;
      left.tabIndex = canMove && !fixed ? 0 : -1;
      right.hidden = fixed;
      bar.classList.toggle("move-only", fixed && canMove);
      sizeInput.readOnly = fixed;
      sizeInput.title = fixed ? "This partition keeps its size: it can only move." : "";
      beforeInput.disabled = !canMove;
      beforeInput.title = canMove ? "" : o.fixedReason();
      fill.title = canMove ? "Drag to move the partition" : "";
    },
    redraw() {
      showFields();
      drawBar();
    },
  };
}

// ---------------------------------------------------------------- resize

/** Move/Resize, like GParted: free space before, new size and free space
 *  after. The partition can grow or move into free space on either side
 *  (left only for file systems that can be moved; `info.moveReason` says
 *  why not). Only queues the change. */
/** The start can change at all: its edge can be dragged (core's range,
 *  end kept), or the partition can move into free space before or after
 *  it. One rule for the map and the Move/Resize dialog. */
export function canMoveAtAll(info: ResizeInfo): boolean {
  if (info.moveReason) return false;
  return info.edgeMinStart < info.edgeMaxStart || info.minStart < info.start || info.maxEnd > info.start + info.current;
}

export function resizeDialog(opts: {
  disk: Disk;
  part: Partition;
  info: ResizeInfo;
  tryResize: (start: number, size: number) => Promise<Plan>;
  submit: Submit<{ start: number; size: number }>;
  /** A partition without files: "Recreate empty" deletes it and creates
   *  it again (same file system and name) at the new place and size. */
  recreate: {
    fs: NewFs;
    name: string;
    tryRecreate: (start: number, size: number) => Promise<Plan>;
    submit: Submit<{ start: number; size: number }>;
  } | null;
}): void {
  const { disk: d, part, info } = opts;
  let recreate = false;
  let min = info.min;
  /** Can move at all (into free space before or after it). */
  const movable = canMoveAtAll(info);
  let canMove = movable;
  /** Moved at its size, never resized (exFAT, FAT with tiny clusters:
   *  core's `sizeReason`); recreated, it gets a size again. */
  const fixedSize = () => !recreate && (info.sizeReason != null || (info.min === info.max && info.max === info.current));
  // The span the partition may cover: free space before and after it.
  const lo = info.moveReason ? info.start : info.minStart;
  const hi = Math.max(info.maxEnd, info.start + info.current);
  /** The largest size at a start (at the current start: core's maximum,
   *  which also knows FAT's limits; recreated: a new partition's). */
  const maxAt = (s: number) =>
    recreate && opts.recreate
      ? Math.max(0, Math.min(Math.floor((hi - s - MIB) / MIB) * MIB, maxSizeFor(opts.recreate.fs)))
      : fixedSize()
        ? info.current
        : s === info.start
          ? info.max
          : hi - s;
  const summary = h("p", { class: "summary-line", "aria-live": "polite" });
  let dialog: Dialog | undefined;
  const check = liveCheck(summary, "Add to Queue", () => dialog, () =>
    recreate && opts.recreate ? opts.recreate.tryRecreate(ed.start, ed.size) : opts.tryResize(ed.start, ed.size),
  );
  const ed = placementEditor({
    lo,
    hi,
    start: info.start,
    size: info.current,
    sizeLabel: "New size",
    fillClass: () => `size-fill fs-${part.fs.key}`,
    min: () => min,
    maxAt,
    fixedSize,
    canMove: () => canMove,
    // The end where it is now: exactly core's range for the start edge.
    edgeRange: (end) =>
      !recreate && end === info.start + info.current
        ? [info.edgeMinStart, info.edgeMaxStart]
        : [lo, Math.max(lo, Math.floor((end - min) / MIB) * MIB)],
    home: info.start,
    fixedReason: () => info.moveReason ?? "The start of this partition can't change.",
    onChange: () => check.run(),
  });

  /** The smallest size and why: the file system's own smallest (the same
   *  as New Partition's), or the space in use plus a margin. */
  const smallestText = () => {
    const fsName = part.fs.label;
    if (info.floor > 0 && info.current <= info.floor && info.min === info.current)
      return `${fsName}: at least ${formatBytes(info.floor)}. This partition is ${formatBytes(info.current)} already, so it can grow and move, not shrink`;
    if (info.floor > 0 && info.min === info.floor) return `${fsName}: at least ${formatBytes(info.floor)}`;
    return `Smallest: ${formatBytes(info.min)} (the space in use plus a safety margin${info.floor > 0 ? `; ${fsName}: at least ${formatBytes(info.floor)}` : ""})`;
  };
  const moveNote = h("p", { class: "muted small" });
  const limitsNote = h("p", { class: "muted small" });
  /** Notes, handles and fields that follow the mode. */
  function sync(): void {
    canMove = recreate || movable;
    ed.sync();
    moveNote.textContent = recreate
      ? "Nothing is copied: the partition is deleted and created again, empty, so this is instant."
      : canMove
        ? "Moving copies only the data the file system uses, block by block, and verifies it."
        : info.moveReason ?? "Its start stays where it is: there is no free space around it and it can't get smaller.";
    limitsNote.textContent = fixedSize()
      ? `${info.sizeReason ?? `${part.fs.label} partitions can be moved but not resized.`} Drag the partition to move it.`
      : recreate && opts.recreate
        ? `${fsSizeRange(opts.recreate.fs)} · Largest here: ${formatBytes(maxAt(ed.start))}. Drag either edge, or drag the partition to move it.`
        : `${smallestText()} · Largest here: ${formatBytes(maxAt(ed.start))}. Drag either edge, or drag the partition to move it.`;
    if (info.estimated && !recreate)
      limitsNote.textContent += " These limits are estimated without administrator rights; the exact ones are read when you press Apply, and the change is refused before anything is written if they don't allow it.";
  }
  let recreateBox: HTMLElement | null = null;
  if (opts.recreate) {
    const r = opts.recreate;
    const box = h("input", { type: "checkbox", id: "recreate-empty" }) as HTMLInputElement;
    const named = r.name ? `named “${r.name}”` : "without a name";
    recreateBox = h(
      "div",
      { class: "recreate" },
      h("label", { for: "recreate-empty", class: "check-row" }, box, h("strong", {}, " Recreate empty"), " (instant)"),
      h(
        "p",
        { class: "muted small" },
        `This partition has no files. Instead of copying it, delete it and create it again, empty, at the new place and size: ${part.fs.label}, ${named}.`,
      ),
      h(
        "div",
        { class: "notice warn-box", role: "note", hidden: "" },
        h("p", {}, `The partition gets a new identifier (now ${part.id}), and anything on it is erased. Apps and settings that refer to it by identifier have to be updated.`),
      ),
    );
    const warn = recreateBox.querySelector(".warn-box") as HTMLElement;
    box.addEventListener("change", () => {
      recreate = box.checked;
      warn.hidden = !recreate;
      min = recreate ? minSizeFor(r.fs) : info.min;
      let { start, size } = ed;
      if (!recreate) {
        // Back to a move/resize: within its own limits; a partition that
        // can only move gets its own size back (and no edge handles).
        if (!movable) start = info.start;
        if (fixedSize()) {
          size = info.current;
          start = Math.max(lo, Math.min(start, Math.floor((hi - size) / MIB) * MIB));
          if (start + size > hi) start = info.start;
        }
      }
      size = Math.min(Math.max(size, min), maxAt(start));
      sync();
      ed.set(start, size);
      check.run();
    });
  }
  dialog = openDialog({
    title: info.sizeTitle ?? "Resize/Move Partition",
    wide: true,
    body: [
      h("p", { class: "muted small" }, `${part.displayName} · ${part.fs.label} · now ${formatBytes(info.current)} on ${diskTitle(d)}.`),
      ed.fields,
      ed.labels,
      ed.bar,
      limitsNote,
      moveNote,
      recreateBox,
      summary,
      h("p", { class: "muted small" }, "The change is only queued. Nothing is written until you press Apply and confirm. Back up important data first."),
    ],
    buttons: [
      { label: "Cancel" },
      {
        label: "Add to Queue",
        kind: "primary",
        disabled: true,
        action: async () => {
          ed.commit();
          if (!(await check.now())) return false;
          const err = await (recreate && opts.recreate ? opts.recreate.submit : opts.submit)({ start: ed.start, size: ed.size });
          if (err) {
            summary.className = "summary-line form-error";
            summary.textContent = err;
            return false;
          }
          return undefined;
        },
      },
    ],
  });
  for (const el of ed.inputs) submitOnEnter(el, () => dialog, "Add to Queue", ed.commit, check);
  sync();
  ed.redraw();
  summary.textContent = fixedSize()
    ? "Drag the partition, or type the free space before or after it."
    : canMove
      ? "Drag an edge or the partition, or type the sizes."
      : "Drag the edge or type the new size.";
  const first = fixedSize() ? ed.beforeInput : ed.sizeInput;
  first.focus();
  first.select();
}

// ---------------------------------------------------------------- check

export function checkForErrors(opts: {
  title: string;
  disk: Disk;
  partition: string | null;
  canRepair: boolean;
  /** Queue a repair of a partition, or of the disk when null. */
  repair: (partition: string | null) => Promise<string | null>;
}): void {
  const dialog = openDialog({
    title: opts.title,
    dismissable: false,
    body: [h("p", { class: "busy" }, h("span", { class: "spinner", "aria-hidden": "true" }), "Checking… This only reads the disk; it can take a minute.")],
    // Read-only, so it can stop at once.
    buttons: [
      {
        label: "Stop",
        action: () => {
          void api.stopCheck();
          return false;
        },
      },
    ],
  }) as Dialog & { dismissable: boolean };

  const LABEL: Record<CheckStatus, string> = { ok: "No problems", problems: "Problems found", notChecked: "Not checked" };
  const icon: Record<CheckStatus, IconState> = { ok: "done", problems: "failed", notChecked: "notChecked" };

  const report = (items: CheckItem[]) => {
    const runs = items.filter((i) => i.command);
    if (runs.length === 0) return null;
    return h(
      "details",
      { class: "output" },
      h("summary", {}, "Show the full report"),
      ...runs.flatMap((i) => [
        h("p", { class: "muted small" }, h("code", {}, i.command!)),
        h("pre", { class: "pre" }, i.output.trim() || "(no output)"),
      ]),
    );
  };

  api
    .check(opts.disk.id, opts.partition)
    .then((r) => {
      dialog.dismissable = true;
      const list = h(
        "ul",
        { class: "steps check-items" },
        ...r.items.map((i) =>
          h(
            "li",
            { class: `step check-${i.status}` },
            h("span", { class: "step-icon" }, statusIcon(icon[i.status])),
            h(
              "span",
              { class: "step-text" },
              h("span", { class: "sr-only" }, `${LABEL[i.status]}: `),
              h("strong", {}, i.name),
              i.partition ? h("span", { class: "ident" }, ` ${i.partition}`) : null,
            ),
            h("span", { class: "check-message" }, i.message),
          ),
        ),
      );
      const broken = r.items.filter((i) => i.status === "problems");
      const repairable = broken.filter((i) => i.partition !== null || r.diskRepairable);
      if (broken.length === 0) {
        const checked = r.items.some((i) => i.status === "ok");
        dialog.setBody(
          h("p", { class: checked ? "result ok" : "result" }, checked ? "No problems found." : "macOS can't check this."),
          list,
          report(r.items),
        );
        dialog.setButtons([{ label: "Close", kind: "primary", autofocus: true }]);
        return;
      }
      const error = h("p", { class: "form-error", role: "alert" });
      const canQueue = opts.canRepair && repairable.length > 0;
      dialog.setBody(
        h("p", { class: "result bad" }, broken.length === 1 ? "Problems were found." : `Problems were found in ${broken.length} places.`),
        list,
        h(
          "p",
          {},
          canQueue
            ? "You can queue a repair. It runs when you press Apply."
            : "A repair can't be queued for this right now.",
        ),
        report(r.items),
        error,
      );
      dialog.setButtons([
        { label: "Close", autofocus: true },
        ...(canQueue
          ? [
              {
                label: "Queue Repair",
                kind: "primary" as const,
                action: async () => {
                  for (const i of repairable) {
                    const err = await opts.repair(i.partition);
                    if (err) {
                      error.textContent = err;
                      return false;
                    }
                  }
                  return undefined;
                },
              },
            ]
          : []),
      ]);
    })
    .catch((e) => {
      dialog.dismissable = true;
      const text = String(e);
      if (text.startsWith("Cancelled")) {
        // The administrator prompt (physical disks) was cancelled.
        dialog.setBody(h("p", { class: "result" }, "Cancelled. Nothing was checked."));
      } else if (text.startsWith("Stopped")) {
        dialog.setBody(h("p", { class: "result" }, text));
      } else {
        dialog.setBody(h("p", { class: "result bad" }, "The check could not run."), h("p", {}, text));
      }
      dialog.setButtons([{ label: "Close", kind: "primary", autofocus: true }]);
    });
}

// ---------------------------------------------------------------- discard

export function confirmDiscard(count: number, discard: () => void): void {
  openDialog({
    title: "Discard all pending changes?",
    body: [
      h(
        "p",
        {},
        `${count === 1 ? "The pending change is" : `All ${count} pending changes are`} removed and the view returns to the disks as they are now. Nothing has been written to any disk.`,
      ),
    ],
    buttons: [{ label: "Cancel", autofocus: true }, { label: "Discard", kind: "danger", action: discard }],
  });
}

// ---------------------------------------------------------------- apply

type StepState = "pending" | "running" | "done" | "failed" | "skipped";

const SVG = "http://www.w3.org/2000/svg";

/** Done: green disc with a white check. Failed: red disc with a white X.
 *  Running: spinner. Waiting (and skipped): grey ring. */
type IconState = StepState | "notChecked";

function statusIcon(state: IconState): SVGSVGElement {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 20 20");
  svg.setAttribute("aria-hidden", "true");
  const add = (tag: string, attrs: Record<string, string>) => {
    const el = document.createElementNS(SVG, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    svg.append(el);
    return el;
  };
  const mark = { fill: "none", stroke: "var(--status-mark)", "stroke-width": "2.4", "stroke-linecap": "round", "stroke-linejoin": "round" };
  switch (state) {
    case "done":
      add("circle", { cx: "10", cy: "10", r: "10", fill: "var(--status-ok)" });
      add("path", { d: "M5.6 10.4l3 3 5.8-6.4", ...mark });
      break;
    case "failed":
      add("circle", { cx: "10", cy: "10", r: "10", fill: "var(--status-fail)" });
      add("path", { d: "M6.6 6.6l6.8 6.8M13.4 6.6l-6.8 6.8", ...mark });
      break;
    case "running":
      add("circle", { cx: "10", cy: "10", r: "8", fill: "none", stroke: "var(--status-wait)", "stroke-width": "2.4", opacity: "0.35" });
      add("path", { d: "M10 2a8 8 0 0 1 8 8", fill: "none", stroke: "var(--accent)", "stroke-width": "2.4", "stroke-linecap": "round", class: "spin" });
      break;
    case "notChecked":
      // Neutral, never a failure: grey ring with a dash.
      add("circle", { cx: "10", cy: "10", r: "8.6", fill: "none", stroke: "var(--status-wait)", "stroke-width": "1.8" });
      add("path", { d: "M6.5 10h7", fill: "none", stroke: "var(--status-wait)", "stroke-width": "2", "stroke-linecap": "round" });
      break;
    default:
      add("circle", { cx: "10", cy: "10", r: "8.6", fill: "none", stroke: "var(--status-wait)", "stroke-width": "1.8" });
  }
  return svg;
}

const STATE_LABEL: Record<StepState, string> = {
  pending: "Waiting",
  running: "Running",
  done: "Done",
  failed: "Failed",
  skipped: "Not run",
};

function stepItem(summary: string): { li: HTMLElement; set: (s: StepState, error?: string) => void } {
  const icon = h("span", { class: "step-icon" });
  const label = h("span", { class: "sr-only" });
  const li = h("li", { class: "step pending" }, icon, h("span", { class: "step-text" }, label, summary));
  const set = (state: StepState, error?: string) => {
    li.className = `step ${state}`;
    icon.replaceChildren(statusIcon(state));
    label.textContent = `${STATE_LABEL[state]}: `;
    li.querySelector(".step-error")?.remove();
    if (error) {
      const block = errorBlock(error, "step-error-text");
      block.classList.add("step-error");
      block.setAttribute("role", "alert");
      li.append(block);
    }
  };
  set("pending");
  return { li, set };
}

const ADMIN_HELP =
  "macOS refused this change for lack of administrator rights. Fusabit Disks never uses sudo; changes to physical disks run in its helper after you enter your administrator password. Nothing after this step was run.";

export function applyChanges(opts: {
  inventory: Inventory;
  queue: Operation[];
  plan: Plan;
  setApplying: (on: boolean) => void;
  /** Called once the dialog closes, with the queue from now on: all of it
   *  when nothing was written, the steps that did not run after "Stop
   *  after this step", else none. */
  finished: (queue: Operation[]) => void;
}): void {
  const { inventory, plan } = opts;
  const queue = [...opts.queue];
  let nextQueue: Operation[] = queue;
  let ran = false;

  const byDisk = new Map<string, string[]>();
  for (const s of plan.steps) byDisk.set(s.disk, [...(byDisk.get(s.disk) ?? []), s.summary]);
  const groups = [...byDisk.entries()].map(([id, summaries]) => {
    const d = inventory.disks.find((x) => x.id === id);
    const kind = d?.isVirtual ? "disk image" : "physical disk";
    return h(
      "section",
      { class: "apply-group" },
      h("h3", {}, d ? diskTitle(d) : id, h("span", { class: "muted small" }, ` · ${id} · ${kind}`)),
      h("ul", {}, ...summaries.map((s) => h("li", {}, s))),
    );
  });
  const commands = h(
    "details",
    { class: "output" },
    h("summary", {}, "Show the exact commands"),
    h("pre", { class: "pre" }, plan.steps.flatMap((s, i) => [`# ${i + 1}. ${s.summary}`, ...s.commands]).join("\n")),
  );
  const moves = queue.some((o) => o.kind === "resizePartition" && o.newStart != null);
  const resizes = queue.some((o) => o.kind === "resizePartition");
  const moveWarning = resizes
    ? h(
        "div",
        { class: "warn-box apply-warning" },
        moves
          ? h(
              "p",
              {},
              "Moving a partition copies the data its file system uses, block by block, and verifies it. With much data on a slow USB stick this can take an hour or more. Don't remove the disk, let the Mac sleep or turn it off until it is done. If the disk is disconnected anyway, the move can be resumed when it is connected again.",
            )
          : h("p", {}, "Don't remove the disk or let the Mac sleep while the partition is resized: an interrupted resize can damage its file system."),
        h("p", {}, "Connect the disk directly to the Mac, not through a hub or dock: they are the most common cause of a disk disconnecting in the middle of a change."),
      )
    : null;
  const dialog = openDialog({
    title: plan.steps.length === 1 ? "Apply 1 change" : `Apply ${plan.steps.length} changes`,
    wide: true,
    body: [
      ...groups,
      moveWarning,
      h("p", { class: "estimate" }, h("strong", {}, "Estimated time: "), `${plan.estimateText}. `, h("span", { class: "muted small" }, "A rough guess: the real speed depends on the disk and how full it is.")),
      commands,
      h("p", { class: "question" }, "Are you sure you want to apply these changes? This operation cannot be undone."),
    ],
    buttons: [
      { label: "Cancel", autofocus: true },
      { label: "Apply", kind: "danger", action: () => run() },
    ],
    onClose: () => {
      if (ran) opts.finished(nextQueue);
    },
  }) as Dialog & { dismissable: boolean };

  function run(): false {
    ran = true;
    let retry = false;
    dialog.dismissable = false;
    opts.setApplying(true);
    const steps = plan.steps.map((s) => stepItem(s.summary));
    const items = steps.map((s) => s.li);
    const status = h("p", { class: "busy" }, h("span", { class: "spinner", "aria-hidden": "true" }), "Applying… Don't disconnect the disk.");
    const barFill = h("div", {});
    const copied = h("p", { class: "muted small", "aria-live": "polite" });
    const copy = h("div", { hidden: true }, h("div", { class: "apply-progress-bar", role: "progressbar", "aria-label": "Moving data" }, barFill), copied);
    dialog.setBody(h("ol", { class: "steps" }, ...items), status, copy);
    const STOP = "Stop after this step";
    dialog.setButtons([
      {
        label: STOP,
        action: () => {
          void api.stopAfterStep();
          status.replaceChildren(h("span", { class: "spinner", "aria-hidden": "true" }), "Stopping after the current step finishes… The step that is running always finishes normally.");
          dialog.setDisabled(STOP, true);
          return false;
        },
      },
    ]);
    const stop = onProgress((p: Progress) => {
      steps[p.step]?.set(p.state as StepState);
      if (p.done != null && p.bytes) {
        const pct = Math.floor((p.done / p.bytes) * 100);
        copy.hidden = p.done >= p.bytes;
        barFill.style.width = `${pct}%`;
        copied.textContent = `Moving data: ${pct}% (copying, then verifying ${formatBytes(p.bytes / 2)}). Don't remove the disk.`;
      }
    });
    api
      .apply(queue)
      .then((r) => {
        if (r.dryRun) {
          dialog.setBody(
            h("p", { class: "result ok" }, "Dry run: nothing was written."),
            h("p", {}, "These are the exact commands Apply would run:"),
            h("pre", { class: "pre" }, r.commands.join("\n")),
          );
          return;
        }
        if (r.cancelled) {
          // The administrator prompt was cancelled: the helper never ran.
          steps.forEach((s) => s.set("skipped"));
          dialog.setBody(
            h("p", { class: "result bad" }, "Cancelled. Nothing was changed."),
            h("p", {}, "You cancelled the administrator password prompt, so no change was applied. Your pending changes are still in the queue; press Apply to try again."),
          );
          return;
        }
        if (r.inUse.length && r.changes.length === 0) {
          // Apps have files open on a partition the queue needs: nothing
          // was unmounted or written. Never forced.
          retry = true;
          steps.forEach((s) => s.set("skipped"));
          dialog.setBody(
            h("p", { class: "result bad" }, "Nothing was changed: a partition is in use."),
            h("ul", {}, ...r.inUse.map((u) => h("li", {}, inUseLine(u)))),
            h("p", {}, "Save your work and quit the app (or close its files on that partition), then press Try again. Your pending changes are still in the queue."),
          );
          return;
        }
        // Something may have been written: the queue no longer matches the
        // disks. After "Stop after this step", the steps that did not run
        // stay queued.
        nextQueue = r.stopped && !r.error ? remainingAfter(queue, r.completed) : [];
        steps.forEach((s, i) => {
          if (i < r.completed) s.set("done");
          else if (i === r.completed && r.error) s.set("failed", r.disconnected ? "Interrupted: the disk was disconnected." : r.error);
          else s.set("skipped");
        });
        // Exactly what was changed, step by step, also when a step failed.
        const changed = r.changes.length
          ? h(
              "section",
              { class: "apply-group" },
              h("h3", {}, "What was changed"),
              h("ul", {}, ...r.changes.map((c) => h("li", {}, `Step ${c.step + 1}: ${c.change}`))),
            )
          : null;
        const notes = r.notes.map((n) => errorBlock(n, "muted"));
        const listOf = (title: string, from: number, to: number) =>
          to > from
            ? h(
                "section",
                { class: "apply-group" },
                h("h3", {}, title),
                h("ul", {}, ...plan.steps.slice(from, to).map((s, i) => h("li", {}, `${from + i + 1}. ${s.summary}`))),
              )
            : null;
        if (r.disconnected) {
          const x = r.disconnected;
          dialog.setBody(
            h("ol", { class: "steps" }, ...items),
            h("p", { class: "result bad" }, `${x.disk} was disconnected during step ${x.step + 1}. Everything stopped there.`),
            listOf("Finished", 0, x.step),
            listOf("Interrupted", x.step, x.step + 1),
            listOf("Not run", x.step + 1, queue.length),
            changed,
            h(
              "p",
              {},
              x.resumable
                ? "The move's progress is saved on this Mac. Connect the same disk again, directly to the Mac (not through a hub or dock), then choose Resume interrupted move for it. Until then no other change to that disk is possible. Don't open the partition in the meantime."
                : "The partition that step was changing may be left half changed. Connect the disk again, directly to the Mac (not through a hub or dock), and check it for errors before using it.",
            ),
            ...notes,
            queue.length - x.step - 1 > 0 ? h("p", { class: "muted" }, "The changes that did not run were removed from the queue.") : null,
          );
          return;
        }
        if (r.stopped && !r.error) {
          dialog.setBody(
            h("ol", { class: "steps" }, ...items),
            h("p", { class: "result" }, `Stopped after ${r.completed} of ${queue.length} changes, as you asked.`),
            listOf("Done", 0, r.completed),
            changed,
            listOf("Still in the queue (not run)", r.completed, queue.length),
            ...notes,
            h("p", { class: "muted" }, "Press Apply when you want to run the rest."),
          );
          return;
        }
        if (r.error) {
          const notRun = queue.length - r.completed - 1;
          const failedChanged = r.changes.some((c) => c.step === r.completed);
          const headline =
            r.changes.length === 0
              ? "The change failed. Nothing on the disk was changed."
              : r.completed === 0
                ? "The change failed part-way. Some of it was already done (see below)."
                : `Stopped after ${r.completed} of ${queue.length} changes.${failedChanged ? " The step that failed had already changed the disk (see below)." : ""}`;
          dialog.setBody(
            h("ol", { class: "steps" }, ...items),
            h("p", { class: "result bad" }, headline),
            changed,
            ...notes,
            r.needsAdmin ? h("p", {}, ADMIN_HELP) : null,
            ...r.inUse.map((u) => h("p", {}, `${inUseLine(u)}. That step stopped before writing.`)),
            notRun > 0 ? h("p", { class: "muted" }, `The ${notRun === 1 ? "next change was" : `${notRun} later changes were`} not run and ${notRun === 1 ? "has" : "have"} been removed from the queue.`) : null,
            h("p", { class: "muted" }, "The disks are scanned again so you see their real state."),
          );
        } else {
          dialog.setBody(
            h("ol", { class: "steps" }, ...items),
            h("p", { class: "result ok" }, queue.length === 1 ? "The change was applied." : `All ${queue.length} changes were applied.`),
            changed,
            ...notes,
          );
        }
      })
      .catch((e) => {
        // Refused before anything ran (e.g. the disk changed since planning).
        dialog.setBody(h("p", { class: "result bad" }, "Nothing was applied. Nothing on the disk was changed."), errorBlock(String(e)));
      })
      .finally(() => {
        void stop.then((f) => f());
        opts.setApplying(false);
        dialog.dismissable = true;
        dialog.setButtons(
          retry
            ? [
                { label: "Cancel" },
                { label: "Try again", kind: "primary", autofocus: true, action: () => run() },
              ]
            : [{ label: "Close", kind: "primary", autofocus: true }],
        );
      });
    return false;
  }
}

// ---------------------------------------------------------------- mount

/** Mount or unmount a partition now. Unmount is never forced: when apps
 *  have files open there, a dialog names them, with Try again and Cancel. */
export async function mountNow(opts: { disk: Disk; partition: string; name: string; mount: boolean; done: () => void }): Promise<void> {
  return releaseNow({
    attempt: () => api.setMounted(opts.disk.id, opts.partition, opts.mount),
    failTitle: opts.mount ? `Can't mount ${opts.name}` : `Can't unmount ${opts.name}`,
    name: opts.name,
    notDone: "was not unmounted",
    done: opts.done,
  });
}

/** Eject a whole disk now (every volume unmounted, the disk or disk image
 *  detached), like Eject in Finder. Never forced: when apps have files
 *  open, a dialog names them, with Try again and Cancel. */
export async function ejectNow(opts: { disk: Disk; name: string; done: () => void }): Promise<void> {
  return releaseNow({
    attempt: () => api.ejectDisk(opts.disk.id),
    failTitle: `Can't eject ${opts.name}`,
    name: opts.name,
    notDone: "was not ejected",
    done: opts.done,
  });
}

async function releaseNow(opts: {
  attempt: () => Promise<{ inUse: { partition: string; name: string; apps: string[] }[] }>;
  failTitle: string;
  name: string;
  notDone: string;
  done: () => void;
}): Promise<void> {
  const attempt = opts.attempt;
  let ended = false;
  const done = () => {
    if (!ended) {
      ended = true;
      opts.done();
    }
  };
  const failed = (e: unknown) =>
    openDialog({
      title: opts.failTitle,
      body: [errorBlock(String(e))],
      buttons: [{ label: "Close", kind: "primary", autofocus: true }],
    });
  let r;
  try {
    r = await attempt();
  } catch (e) {
    failed(e);
    done();
    return;
  }
  if (r.inUse.length === 0) {
    done();
    return;
  }
  const list = h("ul", {}, ...r.inUse.map((u) => h("li", {}, `${inUseLine(u)}.`)));
  const note = h("p", {}, "Save your work and quit the app (or close its files there), then press Try again. Nothing was forced and nothing was changed.");
  openDialog({
    title: `${opts.name} is in use`,
    body: [h("p", { class: "result bad" }, `${opts.name} ${opts.notDone}: files on it are open.`), list, note],
    buttons: [
      { label: "Cancel", autofocus: true },
      {
        label: "Try again",
        kind: "primary",
        action: async () => {
          let again;
          try {
            again = await attempt();
          } catch (e) {
            note.textContent = String(e);
            return false;
          }
          if (again.inUse.length) {
            list.replaceChildren(...again.inUse.map((u) => h("li", {}, `${inUseLine(u)}.`)));
            return false;
          }
          done();
          return undefined;
        },
      },
    ],
    onClose: () => done(),
  });
}

// ---------------------------------------------------------------- interrupted move

const HUB_ADVICE = "Connect the disk directly to the Mac, not through a hub or dock.";

/** Finish a move a disconnection interrupted. */
export function resumeMoveDialog(opts: {
  disk: Disk;
  move: PendingMove;
  setApplying: (on: boolean) => void;
  finished: () => void;
}): void {
  const { disk, move } = opts;
  let ran = false;
  const dialog = openDialog({
    title: "Resume interrupted move",
    wide: true,
    body: [
      h(
        "p",
        {},
        `${move.name} (${move.fs}, ${formatBytes(move.len)}) on ${diskTitle(disk)} (${disk.id}) was being moved when the disk was disconnected. Its partition table entry still points to the old place, and part of its data is already at the new place.`,
      ),
      h(
        "p",
        {},
        "Resume first checks that nothing changed what was already copied, then copies the rest from where it stopped (each piece read back and compared), verifies the whole copy, moves the partition's table entry and checks its file system.",
      ),
      h("div", { class: "warn-box apply-warning" }, h("p", {}, `${HUB_ADVICE} Don't remove it or let the Mac sleep until the move is finished.`)),
    ],
    buttons: [
      { label: "Cancel", autofocus: true },
      { label: "Resume", kind: "primary", action: () => run() },
    ],
    onClose: () => {
      if (ran) opts.finished();
    },
  }) as Dialog & { dismissable: boolean };

  function run(): false {
    ran = true;
    dialog.dismissable = false;
    opts.setApplying(true);
    const step = stepItem(`${disk.id}: finish moving ${move.name}`);
    const barFill = h("div", {});
    const copied = h("p", { class: "muted small", "aria-live": "polite" });
    const copy = h("div", { hidden: true }, h("div", { class: "apply-progress-bar", role: "progressbar", "aria-label": "Moving data" }, barFill), copied);
    dialog.setBody(h("ol", { class: "steps" }, step.li), h("p", { class: "busy" }, h("span", { class: "spinner", "aria-hidden": "true" }), "Finishing the move… Don't disconnect the disk."), copy);
    dialog.setButtons([]);
    const stop = onProgress((p: Progress) => {
      step.set(p.state as StepState);
      if (p.done != null && p.bytes) {
        const pct = Math.floor((p.done / p.bytes) * 100);
        copy.hidden = p.done >= p.bytes;
        barFill.style.width = `${pct}%`;
        copied.textContent = `Moving data: ${pct}% (copying, then verifying). Don't remove the disk.`;
      }
    });
    api
      .resumeMove(disk.id)
      .then((r) => {
        const changed = r.changes.length
          ? h("section", { class: "apply-group" }, h("h3", {}, "What was changed"), h("ul", {}, ...r.changes.map((c) => h("li", {}, c.change))))
          : null;
        const notes = r.notes.map((n) => errorBlock(n, "muted"));
        if (r.cancelled) {
          step.set("skipped");
          dialog.setBody(h("p", { class: "result bad" }, "Cancelled. Nothing was changed; the move can still be resumed."));
        } else if (r.disconnected) {
          step.set("failed", "Interrupted: the disk was disconnected.");
          dialog.setBody(
            h("ol", { class: "steps" }, step.li),
            h("p", { class: "result bad" }, `${r.disconnected.disk} was disconnected again.`),
            changed,
            h("p", {}, r.disconnected.resumable ? `The progress is saved. Connect the disk again and resume once more. ${HUB_ADVICE}` : r.error ?? ""),
          );
        } else if (r.error) {
          step.set("failed", r.error);
          dialog.setBody(h("ol", { class: "steps" }, step.li), h("p", { class: "result bad" }, "The move could not be finished."), changed, ...notes);
        } else {
          step.set("done");
          dialog.setBody(h("ol", { class: "steps" }, step.li), h("p", { class: "result ok" }, `The move of ${move.name} was finished.`), changed, ...notes);
        }
      })
      .catch((e) => {
        step.set("skipped");
        dialog.setBody(h("p", { class: "result bad" }, "Nothing was changed."), errorBlock(String(e)));
      })
      .finally(() => {
        void stop.then((f) => f());
        opts.setApplying(false);
        dialog.dismissable = true;
        dialog.setButtons([{ label: "Close", kind: "primary", autofocus: true }]);
      });
    return false;
  }
}

/** Forget an interrupted move, after a clear warning. */
export function discardMoveDialog(opts: { disk: Disk; move: PendingMove; finished: () => void }): void {
  const { disk, move } = opts;
  const error = h("p", { class: "form-error", role: "alert" });
  openDialog({
    title: "Discard the interrupted move?",
    body: [
      h(
        "p",
        { class: "warn-box" },
        `${move.name} on ${disk.id} is only partly moved. Its table entry still points to the old place, where part of its data may already be overwritten by the copy. After you discard the move it can't be finished any more, and ${move.name} is probably damaged: everything on it may be lost.`,
      ),
      h("p", {}, "Discard it only if you don't need the data on this partition or have a backup. To keep the data, choose Cancel and resume the move instead."),
      error,
    ],
    buttons: [
      { label: "Cancel", autofocus: true },
      {
        label: "Discard Move",
        kind: "danger",
        action: async () => {
          try {
            await api.discardMove(disk.id);
          } catch (e) {
            error.textContent = String(e);
            return false;
          }
          opts.finished();
          return undefined;
        },
      },
    ],
  });
}

/** The steps after the first `done`, with later steps' starts following
 *  the partitions the done steps moved. */
function remainingAfter(queue: Operation[], done: number): Operation[] {
  const moved = queue
    .slice(0, done)
    .flatMap((o) => (o.kind === "resizePartition" && o.newStart != null && o.offset != null ? [{ disk: o.disk, from: o.offset, to: o.newStart }] : []));
  return queue.slice(done).map((o) => {
    if (!("offset" in o) || o.offset == null || o.kind === "createPartition") return o;
    let offset = o.offset;
    for (const m of moved) if (m.disk === o.disk && m.from === offset) offset = m.to;
    return offset === o.offset ? o : { ...o, offset };
  });
}

/** "Microsoft Word is using files on UNTITLED" */
function inUseLine(u: { name: string; apps: string[] }): string {
  const who = u.apps.length === 0 ? "An app" : u.apps.length === 1 ? u.apps[0] : `${u.apps.slice(0, -1).join(", ")} and ${u.apps[u.apps.length - 1]}`;
  return `${who} ${u.apps.length > 1 ? "are" : "is"} using files on ${u.name}`;
}
