import { invoke, isTauri } from "@tauri-apps/api/core";
import { h } from "./dom";
import { demoInventory } from "./demo";
import {
  diskTitle,
  formatBytes,
  fsClass,
  fsLabel,
  locationLabel,
  reasonText,
  schemeLabel,
} from "./format";
import type { ApfsContainer, Disk, Inventory, Partition } from "./types";

const listEl = document.getElementById("disk-list")!;
const detailEl = document.getElementById("detail")!;
const refreshBtn = document.getElementById("refresh") as HTMLButtonElement;

let inventory: Inventory | null = null;
let selectedId: string | null = null;
const demo = !isTauri();

async function load(): Promise<void> {
  refreshBtn.disabled = true;
  if (!inventory) detailEl.replaceChildren(h("p", { class: "muted center" }, "Reading disks…"));
  try {
    inventory = demo ? demoInventory : await invoke<Inventory>("list_disks");
    if (!inventory.disks.some((d) => d.id === selectedId)) {
      selectedId = inventory.disks[0]?.id ?? null;
    }
    render();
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
  } finally {
    refreshBtn.disabled = false;
  }
}

function render(): void {
  if (!inventory) return;
  renderList(inventory);
  const disk = inventory.disks.find((d) => d.id === selectedId);
  detailEl.replaceChildren(
    ...(demo ? [demoBanner()] : []),
    disk ? renderDisk(disk) : h("p", { class: "muted center" }, "No disks found."),
    ...inventory.unattachedContainers.map(renderUnattached),
  );
}

function demoBanner(): HTMLElement {
  return h(
    "div",
    { class: "notice demo" },
    "Demo data — running in a plain browser, not in the app. These are not your disks.",
  );
}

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
              class: `disk-item${d.id === selectedId ? " selected" : ""}`,
              "aria-current": d.id === selectedId ? "true" : "false",
              onclick: () => {
                selectedId = d.id;
                render();
              },
            },
            h("span", { class: "disk-item-title" }, diskTitle(d)),
            h(
              "span",
              { class: "disk-item-sub" },
              `${d.id} · ${formatBytes(d.size)}`,
              d.protection.isProtected ? h("span", { class: "lock", title: "Protected" }, "Protected") : null,
            ),
          ),
        ),
      ]),
  );
}

function renderDisk(d: Disk): HTMLElement {
  const facts: [string, string][] = [
    ["Device", d.deviceNode],
    ["Size", `${formatBytes(d.size)} (${d.size.toLocaleString("en-US")} bytes)`],
    ["Partition table", schemeLabel(d.scheme)],
    ["Connection", [locationLabel(d), d.bus].filter(Boolean).join(" · ")],
  ];
  if (d.blockSize) facts.push(["Block size", `${d.blockSize} bytes`]);
  if (d.removable) facts.push(["Media", "Removable"]);

  return h(
    "section",
    { class: "disk" },
    h("h1", {}, diskTitle(d)),
    h(
      "dl",
      { class: "facts" },
      ...facts.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, v)]),
    ),
    d.protection.isProtected ? renderProtection(d) : null,
    h("h2", {}, "Layout"),
    renderMap(d),
    h("h2", {}, "Partitions"),
    renderTable(d),
  );
}

function renderProtection(d: Disk): HTMLElement {
  return h(
    "div",
    { class: "notice protected" },
    h("strong", {}, "Protected disk. Fusabit Disks will never change it."),
    h("ul", {}, ...d.protection.reasons.map((r) => h("li", {}, reasonText(r)))),
  );
}

function renderMap(d: Disk): HTMLElement {
  const free = unpartitioned(d);
  const narrow = (bytes: number) => (bytes / Math.max(d.size, 1) < 0.06 ? " narrow" : "");
  const segs: HTMLElement[] = d.partitions.map((p) =>
    h(
      "div",
      {
        class: `seg ${fsClass(p)}${narrow(p.size)}`,
        style: `flex-grow:${p.size}`,
        title: `${p.id} — ${partitionName(p)} — ${formatBytes(p.size)}`,
      },
      h("span", { class: "seg-name" }, partitionName(p)),
      h("span", { class: "seg-size" }, formatBytes(p.size)),
    ),
  );
  // Show leftover space only if it is visible at all (>0.5 % of the disk).
  if (free > d.size * 0.005) {
    segs.push(
      h(
        "div",
        {
          class: `seg free${narrow(free)}`,
          style: `flex-grow:${free}`,
          title: `Not in any partition — ${formatBytes(free)}`,
        },
        h("span", { class: "seg-name" }, "Unallocated"),
        h("span", { class: "seg-size" }, formatBytes(free)),
      ),
    );
  }
  if (segs.length === 0) {
    segs.push(h("div", { class: "seg free", style: "flex-grow:1" }, h("span", { class: "seg-name" }, "Empty — no partitions")));
  }
  return h("div", { class: "map", role: "img", "aria-label": `Layout of ${d.id}` }, ...segs);
}

function unpartitioned(d: Disk): number {
  return Math.max(0, d.size - d.partitions.reduce((n, p) => n + p.size, 0));
}

function partitionName(p: Partition): string {
  if (p.volumeName) return p.volumeName;
  if (p.apfsContainer) {
    const names = p.apfsContainer.volumes.filter((v) => !v.osInternal && v.name).map((v) => v.name);
    return names.length > 0 ? names.join(", ") : "APFS container";
  }
  return p.typeName ?? p.id;
}

function renderTable(d: Disk): HTMLElement {
  const rows: HTMLElement[] = [];
  for (const p of d.partitions) {
    rows.push(
      h(
        "tr",
        {},
        h("td", {}, h("span", { class: `swatch ${fsClass(p)}` }), h("code", {}, p.id)),
        h("td", {}, p.volumeName ?? "—"),
        h("td", {}, fsLabel(p)),
        h("td", {}, p.typeName ?? "—"),
        h("td", {}, p.mountPoint ?? (p.apfsContainer ? "" : "Not mounted")),
        h("td", { class: "num" }, formatBytes(p.size)),
      ),
    );
    if (p.apfsContainer) rows.push(...volumeRows(p.apfsContainer));
  }
  if (rows.length === 0) {
    rows.push(h("tr", {}, h("td", { colspan: "6", class: "muted" }, "This disk has no partitions.")));
  }
  const head = h(
    "thead",
    {},
    h(
      "tr",
      {},
      ...["Partition", "Name", "File system", "Type", "Mount point", "Size"].map((t, i) =>
        h("th", i === 5 ? { class: "num" } : {}, t),
      ),
    ),
  );
  return h("div", { class: "table-wrap" }, h("table", { class: "parts" }, head, h("tbody", {}, ...rows)));
}

function volumeRows(c: ApfsContainer): HTMLElement[] {
  return [
    h(
      "tr",
      { class: "sub head" },
      h("td", { colspan: "6" }, `APFS container ${c.id} · ${c.volumes.length} volume${c.volumes.length === 1 ? "" : "s"} share ${formatBytes(c.size)}`),
    ),
    ...c.volumes.map((v) =>
      h(
        "tr",
        { class: "sub" },
        h("td", {}, h("code", {}, v.id)),
        h("td", {}, v.name ?? "—", v.osInternal ? h("span", { class: "tag" }, "system") : null),
        h("td", {}, "APFS volume"),
        h("td", {}, ""),
        h("td", {}, v.mountPoint ?? "Not mounted"),
        h("td", { class: "num" }, v.capacityInUse != null ? `${formatBytes(v.capacityInUse)} used` : "—"),
      ),
    ),
  ];
}

function renderUnattached(c: ApfsContainer): HTMLElement {
  return h(
    "section",
    { class: "disk" },
    h("h2", {}, `APFS container ${c.id}`),
    h("p", { class: "muted" }, `Stored on ${c.physicalStores.join(", ") || "an unlisted device"}.`),
    h("div", { class: "table-wrap" }, h("table", { class: "parts" }, h("tbody", {}, ...volumeRows(c)))),
  );
}

refreshBtn.addEventListener("click", () => void load());
void load();
