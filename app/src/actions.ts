// Dialogs for the operations. Every change only goes into the queue; the
// one exception is the Apply dialog, which runs the queue after the user
// confirmed it. Checks are read-only and run at once.

import { api, onProgress, type Progress } from "./api";
import { h } from "./dom";
import { diskTitle, formatBytes } from "./format";
import type { CheckItem, CheckStatus, Disk, FsKey, Inventory, NewFs, Operation, Partition, Plan, ResizeInfo, TableScheme } from "./types";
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
      input.placeholder = fs === "ext4" || fs === "ntfs" ? "Optional" : "Optional (default name)";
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

const FS_OPTIONS: { value: NewFs; label: string; help: string }[] = [
  { value: "apfs", label: "APFS", help: "Macs only. Needs a GPT partition table." },
  { value: "exfat", label: "exFAT", help: "Mac, Windows and Linux; files of any size." },
  { value: "fat32", label: "FAT32", help: "Works almost everywhere; files under 4 GB. Name: up to 11 capital letters." },
  { value: "hfsPlus", label: "HFS+", help: "Older Macs (Mac OS Extended, journaled). Name: up to 255 characters." },
  { value: "ext4", label: "ext4", help: "Linux. macOS can't open it without extra software. Name: up to 16 characters." },
  { value: "ntfs", label: "NTFS", help: "Windows. macOS can read it but not write to it. Name: up to 32 characters." },
];

/** Colour class key of a new file system. */
function fsKey(fs: NewFs): FsKey {
  return fs === "hfsPlus" ? "hfsplus" : fs;
}

const MB = 1e6;

/** 1, 2 or 5 × 10ⁿ MB (decimal, like the sizes shown), about 1/200 of the range. */
export function snapStep(max: number): number {
  const target = Math.max(1, max / MB / 200);
  const p = 10 ** Math.floor(Math.log10(target));
  const n = [1, 2, 5, 10].find((m) => m * p >= target) ?? 10;
  return n * p * MB;
}

export function newPartitionDialog(opts: {
  disk: Disk;
  free: { offset: number; size: number };
  tryOp: (op: Operation) => Promise<Plan>;
  submit: Submit<Operation>;
}): void {
  const { disk: d, free } = opts;
  let fs: NewFs = "exfat";
  const maxFor = (f: NewFs) => Math.max(0, Math.min(Math.floor((free.size - MIB) / MIB) * MIB, f === "fat32" ? 2 * 1024 ** 4 : Infinity));
  const minFor = (f: NewFs) => ({ apfs: 64, fat32: 40, exfat: 8, hfsPlus: 16, ext4: 16, ntfs: 16 })[f] * MIB;
  let size = maxFor(fs);
  let name = "";

  const fsHelp = h("span", {});
  const nameFld = nameField(name, () => fs);
  const nameInput = nameFld.input;
  const sizeInput = h("input", { type: "text", class: "input size-input", inputmode: "decimal", "aria-label": "Size" }) as HTMLInputElement;
  const unitSelect = h("select", { class: "input unit", "aria-label": "Unit" }, h("option", { value: "MB" }, "MB"), h("option", { value: "GB" }, "GB")) as HTMLSelectElement;
  const fill = h("div", { class: "size-fill" });
  const handle = h("div", { class: "size-handle", role: "slider", tabindex: "0", "aria-label": "Partition size" });
  const rest = h("div", { class: "size-rest" });
  const bar = h("div", { class: "size-bar" }, fill, rest, handle);
  const summary = h("p", { class: "summary-line", "aria-live": "polite" });
  /** The size field holds typed text that `size` may not match exactly yet. */
  let edited = false;

  function showSize(): void {
    const unit = size >= 1e9 ? "GB" : "MB";
    unitSelect.value = unit;
    const v = size / (unit === "GB" ? 1e9 : 1e6);
    sizeInput.value = unit === "GB" ? String(Math.round(v * 100) / 100) : String(Math.round(v));
    edited = false;
  }

  function drawBar(): void {
    const max = maxFor(fs);
    const pct = max > 0 ? Math.min(100, (size / max) * 100) : 0;
    fill.className = `size-fill fs-${fsKey(fs)} new`;
    fill.style.width = `${pct}%`;
    rest.style.width = `${100 - pct}%`;
    handle.style.left = `${pct}%`;
    handle.setAttribute("aria-valuemin", String(minFor(fs)));
    handle.setAttribute("aria-valuemax", String(max));
    handle.setAttribute("aria-valuenow", String(size));
    handle.setAttribute("aria-valuetext", formatBytes(size));
    fill.textContent = pct > 18 ? formatBytes(size) : "";
    rest.textContent = 100 - pct > 18 ? `${formatBytes(Math.max(0, free.size - size))} stays free` : "";
  }

  function setSize(bytes: number, fromTyping = false): void {
    const max = maxFor(fs);
    // Whole MB, so typed and dragged sizes read as round numbers.
    size = bytes >= max ? max : Math.max(0, Math.floor(bytes / MB) * MB);
    if (!fromTyping) showSize();
    drawBar();
    validate();
  }

  function snapped(bytes: number): number {
    const max = maxFor(fs);
    const step = snapStep(max);
    if (max - bytes < step / 2) return max;
    return Math.max(minFor(fs), Math.round(bytes / step) * step);
  }

  function sizeFromPointer(e: PointerEvent): void {
    const r = bar.getBoundingClientRect();
    const t = Math.min(1, Math.max(0, (e.clientX - r.left) / r.width));
    setSize(snapped(t * maxFor(fs)));
  }

  bar.addEventListener("pointerdown", (e) => {
    bar.setPointerCapture(e.pointerId);
    handle.focus();
    sizeFromPointer(e);
  });
  bar.addEventListener("pointermove", (e) => {
    if (bar.hasPointerCapture(e.pointerId)) sizeFromPointer(e);
  });
  handle.addEventListener("keydown", (e) => {
    const step = snapStep(maxFor(fs)) * (e.shiftKey ? 10 : 1);
    const moves: Record<string, number> = { ArrowRight: step, ArrowUp: step, ArrowLeft: -step, ArrowDown: -step };
    if (e.key in moves) setSize(snapped(size + moves[e.key]));
    else if (e.key === "Home") setSize(minFor(fs));
    else if (e.key === "End") setSize(maxFor(fs));
    else return;
    e.preventDefault();
  });
  const typed = () => {
    const v = parseFloat(sizeInput.value.replace(",", "."));
    if (Number.isFinite(v)) setSize(v * (unitSelect.value === "GB" ? 1e9 : 1e6), true);
  };
  sizeInput.addEventListener("input", () => {
    edited = true;
    typed();
  });
  sizeInput.addEventListener("blur", showSize);
  unitSelect.addEventListener("change", typed);
  nameInput.addEventListener("input", () => {
    name = nameInput.value;
    validate();
  });

  function op(): Operation {
    return { kind: "createPartition", disk: d.id, offset: free.offset, size, fs, name };
  }
  let dialog: Dialog | undefined;
  const check = liveCheck(summary, "Add to Queue", () => dialog, () => opts.tryOp(op()));
  const validate = () => check.run();
  /** Takes the typed size as it stands (also when the field still has focus). */
  const commit = () => {
    const v = parseFloat(sizeInput.value.replace(",", "."));
    if (edited && Number.isFinite(v)) setSize(v * (unitSelect.value === "GB" ? 1e9 : 1e6));
    name = nameInput.value;
  };

  const setFs = (v: NewFs) => {
    const wasMax = size >= maxFor(fs);
    fs = v;
    fsHelp.textContent = FS_OPTIONS.find((o) => o.value === v)!.help;
    nameFld.refresh();
    setSize(wasMax ? maxFor(fs) : size);
  };

  dialog = openDialog({
    title: "New Partition",
    wide: true,
    body: [
      h("p", { class: "muted small" }, `In ${formatBytes(free.size)} of free space on ${diskTitle(d)}.`),
      field("File system", segmented("File system", FS_OPTIONS, fs, setFs), fsHelp),
      nameFld.el,
      field("Size", h("div", { class: "size-row" }, sizeInput, unitSelect), "Type a size, or drag the edge in the bar below."),
      bar,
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
  submitOnEnter(sizeInput, () => dialog, "Add to Queue", commit, check);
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
  const current: Partial<Record<FsKey, NewFs>> = { apfs: "apfs", exfat: "exfat", fat32: "fat32", hfsplus: "hfsPlus", ext4: "ext4", ntfs: "ntfs" };
  let fs: NewFs = current[part.fs.key] ?? "exfat";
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
    fsHelp.textContent = FS_OPTIONS.find((o) => o.value === v)!.help;
    nameFld.refresh();
    check.run();
  };
  nameInput.addEventListener("input", () => {
    name = nameInput.value;
    check.run();
  });

  dialog = openDialog({
    title: "Format Partition",
    wide: true,
    body: [
      h("p", { class: "muted small" }, `${part.displayName} · ${part.fs.label} · ${formatBytes(opts.size)} on ${diskTitle(d)}.`),
      field("New file system", segmented("File system", FS_OPTIONS, fs, setFs), fsHelp),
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

// ---------------------------------------------------------------- resize

export function resizeDialog(opts: {
  disk: Disk;
  part: Partition;
  info: ResizeInfo;
  tryResize: (size: number) => Promise<Plan>;
  submit: Submit<number>;
}): void {
  const { disk: d, part, info } = opts;
  const { min, max } = info;
  let size = info.current;
  const step = snapStep(max);

  const sizeInput = h("input", { type: "text", class: "input size-input", inputmode: "decimal", "aria-label": "New size" }) as HTMLInputElement;
  const unitSelect = h("select", { class: "input unit", "aria-label": "Unit" }, h("option", { value: "MB" }, "MB"), h("option", { value: "GB" }, "GB")) as HTMLSelectElement;
  const fill = h("div", { class: `size-fill fs-${part.fs.key}` });
  const rest = h("div", { class: "size-rest" });
  const minMark = h("div", { class: "size-min", title: "Smallest safe size" });
  const handle = h("div", { class: "size-handle", role: "slider", tabindex: "0", "aria-label": "New partition size" });
  const bar = h("div", { class: "size-bar" }, fill, rest, minMark, handle);
  const summary = h("p", { class: "summary-line", "aria-live": "polite" });
  let dialog: Dialog | undefined;
  const check = liveCheck(summary, "Add to Queue", () => dialog, () => opts.tryResize(size));
  /** The size field holds typed text that `size` may not match exactly yet. */
  let edited = false;

  function showSize(): void {
    const unit = size >= 1e9 ? "GB" : "MB";
    unitSelect.value = unit;
    const v = size / (unit === "GB" ? 1e9 : 1e6);
    sizeInput.value = unit === "GB" ? String(Math.round(v * 100) / 100) : String(Math.round(v));
    edited = false;
  }
  function drawBar(): void {
    const pct = Math.min(100, (size / max) * 100);
    fill.style.width = `${pct}%`;
    rest.style.width = `${100 - pct}%`;
    handle.style.left = `${pct}%`;
    minMark.style.left = `${(min / max) * 100}%`;
    handle.setAttribute("aria-valuemin", String(min));
    handle.setAttribute("aria-valuemax", String(max));
    handle.setAttribute("aria-valuenow", String(size));
    handle.setAttribute("aria-valuetext", formatBytes(size));
    fill.textContent = pct > 18 ? formatBytes(size) : "";
    rest.textContent = 100 - pct > 18 ? `${formatBytes(max - size)} free after it` : "";
  }
  function setSize(bytes: number, fromTyping = false): void {
    size = bytes >= max ? max : bytes <= min ? min : Math.round(bytes / MB) * MB;
    if (!fromTyping) showSize();
    drawBar();
    check.run();
  }
  const snapped = (bytes: number) => (max - bytes < step / 2 ? max : bytes - min < step / 2 ? min : Math.round(bytes / step) * step);
  const fromPointer = (e: PointerEvent) => {
    const r = bar.getBoundingClientRect();
    setSize(snapped(Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)) * max));
  };
  bar.addEventListener("pointerdown", (e) => {
    bar.setPointerCapture(e.pointerId);
    handle.focus();
    fromPointer(e);
  });
  bar.addEventListener("pointermove", (e) => {
    if (bar.hasPointerCapture(e.pointerId)) fromPointer(e);
  });
  handle.addEventListener("keydown", (e) => {
    const k = step * (e.shiftKey ? 10 : 1);
    const moves: Record<string, number> = { ArrowRight: k, ArrowUp: k, ArrowLeft: -k, ArrowDown: -k };
    if (e.key in moves) setSize(snapped(size + moves[e.key]));
    else if (e.key === "Home") setSize(min);
    else if (e.key === "End") setSize(max);
    else return;
    e.preventDefault();
  });
  const typed = () => {
    const v = parseFloat(sizeInput.value.replace(",", "."));
    if (!Number.isFinite(v)) return;
    // Typed sizes are checked as typed, so too small or too large is said.
    size = Math.round(v * (unitSelect.value === "GB" ? 1e9 : 1e6));
    drawBar();
    check.run();
  };
  /** Takes the typed size as it stands. A size out of range is kept as
   *  typed, so the check says why instead of the size changing silently. */
  const commit = () => {
    if (!edited) return;
    typed();
    if (size >= min && size <= max) setSize(size);
  };
  sizeInput.addEventListener("input", () => {
    edited = true;
    typed();
  });
  sizeInput.addEventListener("blur", commit);
  unitSelect.addEventListener("change", typed);

  dialog = openDialog({
    title: "Resize Partition",
    wide: true,
    body: [
      h("p", { class: "muted small" }, `${part.displayName} · ${part.fs.label} · now ${formatBytes(info.current)} on ${diskTitle(d)}. The start stays where it is; the end moves.`),
      field("New size", h("div", { class: "size-row" }, sizeInput, unitSelect), "Type a size, or drag the edge in the bar below."),
      bar,
      h("p", { class: "muted small" }, `Smallest: ${formatBytes(min)} (the space in use plus a safety margin) · Largest: ${formatBytes(max)}`),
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
          commit();
          if (!(await check.now())) return false;
          const err = await opts.submit(size);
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
  submitOnEnter(sizeInput, () => dialog, "Add to Queue", commit, check);
  showSize();
  drawBar();
  summary.textContent = "Drag the edge or type the new size.";
  sizeInput.focus();
  sizeInput.select();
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
    buttons: [],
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
    if (error) li.append(h("div", { class: "step-error", role: "alert" }, error));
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
  /** Called once the dialog closes; `keepQueue` when nothing was written. */
  finished: (keepQueue: boolean) => void;
}): void {
  const { inventory, plan } = opts;
  const queue = [...opts.queue];
  let keepQueue = true;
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
  const dialog = openDialog({
    title: plan.steps.length === 1 ? "Apply 1 change" : `Apply ${plan.steps.length} changes`,
    wide: true,
    body: [
      ...groups,
      commands,
      h("p", { class: "question" }, "Are you sure you want to apply these changes? This operation cannot be undone."),
    ],
    buttons: [
      { label: "Cancel", autofocus: true },
      { label: "Apply", kind: "danger", action: () => run() },
    ],
    onClose: () => {
      if (ran) opts.finished(keepQueue);
    },
  }) as Dialog & { dismissable: boolean };

  function run(): false {
    ran = true;
    dialog.dismissable = false;
    opts.setApplying(true);
    const steps = plan.steps.map((s) => stepItem(s.summary));
    const items = steps.map((s) => s.li);
    const status = h("p", { class: "busy" }, h("span", { class: "spinner", "aria-hidden": "true" }), "Applying… Don't disconnect the disk.");
    dialog.setBody(h("ol", { class: "steps" }, ...items), status);
    dialog.setButtons([]);
    const stop = onProgress((p: Progress) => {
      steps[p.step]?.set(p.state as StepState);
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
        // Something may have been written: the queue no longer matches the disks.
        keepQueue = false;
        steps.forEach((s, i) => {
          if (i < r.completed) s.set("done");
          else if (i === r.completed && r.error) s.set("failed", r.error);
          else if (i > r.completed) s.set("skipped");
        });
        if (r.error) {
          const notRun = queue.length - r.completed - 1;
          dialog.setBody(
            h("ol", { class: "steps" }, ...items),
            h("p", { class: "result bad" }, r.completed === 0 ? "The change failed. Nothing was changed." : `Stopped after ${r.completed} of ${queue.length} changes.`),
            r.needsAdmin ? h("p", {}, ADMIN_HELP) : null,
            notRun > 0 ? h("p", { class: "muted" }, `The ${notRun === 1 ? "next change was" : `${notRun} later changes were`} not run and ${notRun === 1 ? "has" : "have"} been removed from the queue.`) : null,
            h("p", { class: "muted" }, "The disks are scanned again so you see their real state."),
          );
        } else {
          dialog.setBody(
            h("ol", { class: "steps" }, ...items),
            h("p", { class: "result ok" }, queue.length === 1 ? "The change was applied." : `All ${queue.length} changes were applied.`),
          );
        }
      })
      .catch((e) => {
        // Refused before anything ran (e.g. the disk changed since planning).
        dialog.setBody(h("p", { class: "result bad" }, "Nothing was applied."), h("p", { class: "error-text" }, String(e)));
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
