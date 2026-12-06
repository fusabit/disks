import "@fontsource/inter/400.css";
import "@fontsource/inter/500.css";
import "@fontsource/inter/600.css";
import "@fontsource/space-grotesk/500.css";
import "@fontsource/space-grotesk/700.css";
import "./styles.css";

import { invoke, isTauri } from "@tauri-apps/api/core";
import { demoInventory } from "./demo";
import { h } from "./dom";
import {
  bestUsedFor,
  diskTitle,
  formatBytes,
  locationLabel,
  protectionSummary,
  schemeLabel,
  UNALLOCATED,
} from "./format";
import { icon } from "./icons";
import { runIntro } from "./logo";
import { initTheme, themeSwitch } from "./theme";
import { attachTooltip } from "./tooltip";
import type { ApfsContainer, ApfsVolume, Disk, FsKind, Inventory } from "./types";
import { loadViewPrefs, viewMenu } from "./view";

const APFS_TIP =
  "macOS shows each APFS container as its own virtual disk, so its number doesn't follow the partition order.";
const FREE_ID = "__free__";

const appEl = document.getElementById("app")!;
const listEl = document.getElementById("disk-list")!;
const detailEl = document.getElementById("detail")!;
const statusEl = document.getElementById("status")!;
const refreshBtn = document.getElementById("refresh") as HTMLButtonElement;

let inventory: Inventory | null = null;
let selectedDiskId: string | null = null;
/** Selected partition per disk (partition id, or FREE_ID). */
const selectedPart = new Map<string, string>();
const demo = !isTauri();
const view = loadViewPrefs();

// Theme first, so the first paint is right. Then start discovery and the
// intro in parallel: the intro never waits for the disks.
document.getElementById("theme-slot")!.replaceWith(themeSwitch(initTheme()));
document.getElementById("view-slot")!.replaceWith(viewMenu(view, () => render()));
refreshBtn.prepend(icon("refresh"));
refreshBtn.addEventListener("click", () => void load());
void load();
runIntro(appEl, document.getElementById("corner-logo")!);

async function load(): Promise<void> {
  refreshBtn.disabled = true;
  if (!inventory) {
    detailEl.replaceChildren(h("p", { class: "muted center" }, "Reading disks…"));
    statusEl.textContent = "Reading disks…";
  }
  try {
    inventory = demo ? demoInventory : await invoke<Inventory>("list_disks");
    if (!inventory.disks.some((d) => d.id === selectedDiskId)) {
      selectedDiskId = inventory.disks[0]?.id ?? null;
    }
    render();
    const n = inventory.disks.length;
    const time = new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    statusEl.textContent = `${n} disk${n === 1 ? "" : "s"} · scanned at ${time} · Read-only: nothing is written to any disk`;
  } catch (err) {
    listEl.replaceChildren();
    detailEl.replaceChildren(
      h(
        "div",
        { class: "notice error" },
        h("strong", {}, "Could not read the disk list."),
        h("p", {}, String(err)),
      ),
    );
    statusEl.textContent = "Disk scan failed";
  } finally {
    refreshBtn.disabled = false;
  }
}

function render(): void {
  if (!inventory) return;
  renderList(inventory);
  appEl.classList.toggle("show-ids", view.showIdentifiers);
  const disk = inventory.disks.find((d) => d.id === selectedDiskId);
  detailEl.replaceChildren(
    ...(demo
      ? [h("div", { class: "notice demo" }, "Demo data: running in a plain browser, not in the app. These are not your disks.")]
      : []),
    disk ? renderDisk(disk) : h("p", { class: "muted center" }, "No disks found."),
    ...inventory.unattachedContainers.map(renderUnattached),
  );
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
        ...ds.map((d) =>
          h(
            "button",
            {
              type: "button",
              class: `disk-item${d.id === selectedDiskId ? " selected" : ""}`,
              "aria-current": d.id === selectedDiskId ? "true" : "false",
              onclick: () => {
                selectedDiskId = d.id;
                render();
              },
            },
            h(
              "span",
              { class: "disk-item-title" },
              d.protection.isProtected ? icon("lock", "icon lock") : null,
              h("span", { class: "ellipsis" }, diskTitle(d)),
            ),
            h("span", { class: "disk-item-sub" }, `${d.id} · ${formatBytes(d.size)}`),
          ),
        ),
      ]),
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
  if (d.blockSize) facts.push(["Block size", `${d.blockSize} bytes`]);

  const selId = currentSelection(d);
  return h(
    "section",
    { class: "disk" },
    h("h1", {}, diskTitle(d)),
    h("dl", { class: "facts" }, ...facts.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, v)])),
    d.protection.isProtected ? renderProtection(d) : null,
    h(
      "div",
      { class: "section-head" },
      h("h2", {}, "Layout"),
      d.protection.isProtected
        ? h("span", { class: "locked-chip" }, icon("lock", "icon lock"), "Locked")
        : null,
    ),
    renderMap(d, selId),
    renderLegend(d),
    renderDetails(d, selId),
    h("h2", {}, "Partitions"),
    renderTable(d, selId),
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

function unpartitioned(d: Disk): number {
  return Math.max(0, d.size - d.partitions.reduce((n, p) => n + p.size, 0));
}

/** Leftover space is shown only when it is visible at all (>0.5 % of the disk). */
function visibleFree(d: Disk): number {
  const free = unpartitioned(d);
  return free > d.size * 0.005 ? free : 0;
}

function currentSelection(d: Disk): string | null {
  const ids = [...d.partitions.map((p) => p.id), ...(visibleFree(d) ? [FREE_ID] : [])];
  const saved = selectedPart.get(d.id);
  if (saved && ids.includes(saved)) return saved;
  // Default: the largest partition, which is usually the interesting one.
  const largest = [...d.partitions].sort((a, b) => b.size - a.size)[0];
  return largest?.id ?? (ids.includes(FREE_ID) ? FREE_ID : null);
}

function select(d: Disk, id: string, focusMap = false): void {
  selectedPart.set(d.id, id);
  render();
  if (focusMap) {
    detailEl.querySelector<HTMLElement>(`.seg[data-id="${CSS.escape(id)}"]`)?.focus();
  }
}

function renderMap(d: Disk, selId: string | null): HTMLElement {
  const free = visibleFree(d);
  const items: { id: string; el: HTMLElement }[] = d.partitions.map((p) => ({
    id: p.id,
    el: segment(d, p.id, p.size, p.fs, p.displayName, selId),
  }));
  if (free > 0) {
    items.push({ id: FREE_ID, el: segment(d, FREE_ID, free, UNALLOCATED, "", selId) });
  }
  if (items.length === 0) {
    return h("div", { class: "map" }, h("div", { class: "seg fs-free empty" }, h("span", { class: "seg-fs" }, "Empty: no partitions")));
  }
  const ids = items.map((i) => i.id);
  const map = h("div", {
    class: "map",
    role: "listbox",
    "aria-label": `Partitions of ${diskTitle(d)}`,
    "aria-orientation": "horizontal",
    onkeydown: (e: Event) => {
      const ke = e as KeyboardEvent;
      if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(ke.key)) return;
      ke.preventDefault();
      const cur = Math.max(0, ids.indexOf(selId ?? ""));
      const next =
        ke.key === "Home" ? 0 : ke.key === "End" ? ids.length - 1 : cur + (ke.key === "ArrowRight" ? 1 : -1);
      if (next >= 0 && next < ids.length) select(d, ids[next], true);
    },
  });
  map.append(...items.map((i) => i.el));
  return map;
}

function segment(d: Disk, id: string, size: number, fs: FsKind, name: string, selId: string | null): HTMLElement {
  const share = size / Math.max(d.size, 1);
  const selected = id === selId;
  const label = [fs.label, name, formatBytes(size)].filter(Boolean).join(", ");
  return h(
    "div",
    {
      class: `seg fs-${fs.key}${share < 0.06 ? " narrow" : ""}${selected ? " selected" : ""}`,
      style: `flex-grow:${size}`,
      role: "option",
      "aria-selected": String(selected),
      "aria-label": label,
      title: label,
      tabindex: selected ? "0" : "-1",
      "data-id": id,
      onclick: () => select(d, id, true),
    },
    h("span", { class: "seg-fs" }, fs.label),
    h("span", { class: "seg-size" }, [formatBytes(size), name].filter(Boolean).join(" · ")),
  );
}

/** One entry per file system on this disk, in map order. */
function renderLegend(d: Disk): HTMLElement | null {
  const kinds = new Map<string, FsKind>();
  for (const p of d.partitions) kinds.set(p.fs.key, p.fs);
  if (visibleFree(d) > 0) kinds.set(UNALLOCATED.key, UNALLOCATED);
  if (kinds.size === 0) return null;
  return h(
    "ul",
    { class: "legend", "aria-label": "File systems on this disk" },
    ...[...kinds.values()].map((k) => h("li", {}, swatch(k), k.label)),
  );
}

function swatch(fs: FsKind): HTMLElement {
  return h("span", { class: `swatch fs-${fs.key}`, "aria-hidden": "true" });
}

function idText(id: string): HTMLElement {
  return h("code", { class: "id-sub" }, id);
}

// ---------------------------------------------------------------- details panel

function renderDetails(d: Disk, selId: string | null): HTMLElement {
  if (!selId) return h("div", { class: "details muted" }, "Select a partition in the map to see its details.");

  if (selId === FREE_ID) {
    const free = visibleFree(d);
    return detailsCard("Unallocated space", fsChip(UNALLOCATED), [
      ["Size", `${formatBytes(free)} (${free.toLocaleString("en-US")} bytes)`],
      ["Contents", "Not part of any partition."],
      ["Best used for", d.protection.isProtected ? "Nothing: this disk is protected." : bestUsedFor("free")],
    ]);
  }

  const p = d.partitions.find((x) => x.id === selId);
  if (!p) return h("div", { class: "details muted" }, "Select a partition in the map to see its details.");
  const c = p.apfsContainer;

  let used: number | null = p.freeSpace != null ? Math.max(0, p.size - p.freeSpace) : null;
  let usageNote = "";
  if (c) {
    used = c.volumes.reduce((n, v) => n + (v.capacityInUse ?? 0), 0);
    usageNote = `Shared by ${plural(c.volumes.length, "volume")}`;
  }

  const rows: [string, string | HTMLElement][] = [
    ["File system", p.fs.label],
    ["Size", `${formatBytes(p.size)} (${p.size.toLocaleString("en-US")} bytes)`],
    ["Used / free", used != null ? usageBar(used, p.size, usageNote) : p.mountPoint ? "Unknown" : "Unknown (not mounted)"],
    ["Mount point", p.mountPoint ?? (c ? mountSummary(c) : "Not mounted")],
  ];
  if (c) rows.push(["Container", containerInfo(c)]);
  rows.push(
    ["Identifier", idText(p.id)],
    ["Partition type (raw)", p.typeName ? h("code", { class: "raw" }, p.typeName) : "—"],
    ["Best used for", bestUsedFor(p.fs.key)],
  );
  return detailsCard(p.displayName, fsChip(p.fs), rows);
}

function fsChip(fs: FsKind): HTMLElement {
  return h("span", { class: `chip fs-${fs.key}` }, fs.label);
}

function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

function apfsTip(): HTMLElement {
  return attachTooltip(
    h("button", { type: "button", class: "info-btn", "aria-label": APFS_TIP }, icon("info")),
    APFS_TIP,
  );
}

/** "APFS container disk3 · 6 volumes ⓘ" */
function containerInfo(c: ApfsContainer): HTMLElement {
  return h(
    "span",
    { class: "container-info" },
    "APFS container ",
    h("code", {}, c.id),
    ` · ${plural(c.volumes.length, "volume")}`,
    apfsTip(),
  );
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
    h(
      "span",
      { class: "usage-text" },
      `${formatBytes(used)} used · ${formatBytes(free)} free`,
      note ? h("span", { class: "muted" }, ` · ${note}`) : null,
    ),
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

/**
 * Two presentations of the same rows. Neither renumbers anything:
 * - default: human names first, identifiers small and muted, APFS volumes
 *   indented under their partition;
 * - "Show identifiers": identifiers first, raw partition types, and a row
 *   per APFS container.
 */
function renderTable(d: Disk, selId: string | null): HTMLElement {
  const tech = view.showIdentifiers;
  const columns = tech
    ? ["Identifier", "Name", "File system", "Partition type (raw)", "Mount point", "Size"]
    : ["Name", "File system", "Mount point", "Size"];
  const rows: HTMLElement[] = [];
  for (const p of d.partitions) {
    const c = p.apfsContainer;
    const pick = { class: p.id === selId ? "selected" : "", onclick: () => select(d, p.id) };
    const mount = p.mountPoint ?? (c ? "" : "Not mounted");
    rows.push(
      tech
        ? h(
            "tr",
            pick,
            h(
              "td",
              { class: "id-cell" },
              swatch(p.fs),
              h("code", {}, p.id),
              c ? h("span", { class: "container-link" }, " → container ", h("code", {}, c.id)) : null,
            ),
            h("td", {}, p.volumeName ?? "—"),
            h("td", {}, p.fs.label),
            h("td", {}, p.typeName ? h("code", { class: "raw" }, p.typeName) : "—"),
            h("td", {}, mount),
            h("td", { class: "num" }, formatBytes(p.size)),
          )
        : h(
            "tr",
            pick,
            h("td", { class: "name-cell" }, swatch(p.fs), h("span", { class: "name" }, p.displayName), idText(p.id)),
            h("td", {}, p.fs.label),
            h("td", {}, mount),
            h("td", { class: "num" }, formatBytes(p.size)),
          ),
    );
    if (c) rows.push(...volumeRows(c, tech, () => select(d, p.id)));
  }
  if (rows.length === 0) {
    rows.push(h("tr", {}, h("td", { colspan: String(columns.length), class: "muted" }, "This disk has no partitions.")));
  }
  const head = h(
    "thead",
    {},
    h("tr", {}, ...columns.map((t) => h("th", t === "Size" ? { class: "num" } : {}, t))),
  );
  return h(
    "div",
    { class: "table-wrap" },
    h("table", { class: `parts${tech ? " tech" : ""}` }, head, h("tbody", {}, ...rows)),
  );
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
