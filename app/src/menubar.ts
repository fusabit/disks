// The menu bar inside the window (Windows): Disk, Partition, Edit, View,
// Help, in Fusabit style, with the same items as the macOS menu bar
// (app/src-tauri/src/menu.rs). Our own widgets, so it looks the same
// everywhere; the native title bar stays above it.
//
// The UI drives it exactly like the native menu: `setState` takes what it
// sends to `set_menu_state` (enabled, labels, visible), and a chosen item
// calls `onAction` with the same id as a native "menu" event. Keys: Ctrl
// shortcuts, F5, Alt (or F10) for the bar, Alt+letter for a menu, arrows,
// Enter, Esc.

import { h } from "./dom";

export interface MenuBarOptions {
  /** A Disk/Partition/Edit/Help item, by its menu id ("disk.eject", "about"). */
  onAction: (id: string) => void;
  /** View menu: current state and changes. */
  showIdentifiers: () => boolean;
  setShowIdentifiers: (on: boolean) => void;
  theme: () => "system" | "light" | "dark";
  setTheme: (t: "system" | "light" | "dark") => void;
}

interface Item {
  id: string;
  label: string;
  /** Shown on the right ("Ctrl+E"). */
  keys?: string;
  /** Always enabled (not driven by `setState`). */
  always?: boolean;
  /** View items: a check mark. */
  checked?: () => boolean;
  run?: () => void;
}

type Entry = Item | null; // null: a separator

interface Menu {
  title: string;
  /** Access key (Alt+letter), the first letter underlined. */
  key: string;
  entries: Entry[];
}

/** Edit commands on the focused text field (like the macOS Edit menu). */
function editCommand(cmd: "cut" | "copy" | "paste" | "selectAll"): void {
  if (cmd === "paste") {
    const t = document.activeElement;
    if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement) {
      void navigator.clipboard
        ?.readText()
        .then((text) => t.setRangeText(text, t.selectionStart ?? 0, t.selectionEnd ?? 0, "end"))
        .catch(() => {});
    }
    return;
  }
  document.execCommand(cmd);
}

export function createMenuBar(opts: MenuBarOptions): {
  element: HTMLElement;
  setState: (enabled: Record<string, boolean>, labels?: Record<string, string>, visible?: Record<string, boolean>) => void;
} {
  const enabled = new Map<string, boolean>([["refresh", true]]);
  const labels = new Map<string, string>();
  const visible = new Map<string, boolean>();

  const menus: Menu[] = [
    {
      title: "Disk",
      key: "d",
      entries: [
        { id: "disk.new-table", label: "New Partition Table…" },
        { id: "disk.check", label: "Check Disk for Errors" },
        { id: "disk.identify", label: "Identify Partition Types" },
        null,
        { id: "disk.eject", label: "Eject", keys: "Ctrl+E" },
        null,
        { id: "refresh", label: "Refresh", keys: "F5" },
        null,
        { id: "exit", label: "Exit", keys: "Alt+F4", always: true },
      ],
    },
    {
      title: "Partition",
      key: "p",
      entries: [
        { id: "partition.new", label: "New Partition…", keys: "Ctrl+N" },
        { id: "partition.delete", label: "Delete Partition" },
        { id: "partition.format", label: "Format…" },
        { id: "partition.rename", label: "Rename…" },
        { id: "partition.resize", label: "Resize/Move…" },
        null,
        { id: "partition.mount", label: "Mount" },
        { id: "partition.check", label: "Check Partition for Errors" },
      ],
    },
    {
      title: "Edit",
      key: "e",
      entries: [
        { id: "undo", label: "Undo", keys: "Ctrl+Z" },
        null,
        { id: "edit.cut", label: "Cut", keys: "Ctrl+X", always: true, run: () => editCommand("cut") },
        { id: "edit.copy", label: "Copy", keys: "Ctrl+C", always: true, run: () => editCommand("copy") },
        { id: "edit.paste", label: "Paste", keys: "Ctrl+V", always: true, run: () => editCommand("paste") },
        { id: "edit.select-all", label: "Select All", keys: "Ctrl+A", always: true, run: () => editCommand("selectAll") },
      ],
    },
    {
      title: "View",
      key: "v",
      entries: [
        {
          id: "view.identifiers",
          label: "Show Identifiers",
          always: true,
          checked: opts.showIdentifiers,
          run: () => opts.setShowIdentifiers(!opts.showIdentifiers()),
        },
        null,
        ...(["system", "light", "dark"] as const).map((t) => ({
          id: `view.theme.${t}`,
          label: { system: "System Theme", light: "Light Theme", dark: "Dark Theme" }[t],
          always: true,
          checked: () => opts.theme() === t,
          run: () => opts.setTheme(t),
        })),
      ],
    },
    {
      title: "Help",
      key: "h",
      entries: [
        { id: "about", label: "About Fusabit Disks", always: true },
        null,
        { id: "help.website", label: "Fusabit Website", always: true },
        { id: "help.repository", label: "Source Code on GitHub", always: true },
      ],
    },
  ];

  const isEnabled = (it: Item) => it.always || enabled.get(it.id) === true;
  const isVisible = (it: Item) => visible.get(it.id) !== false;

  const bar = h("nav", { class: "menubar", role: "menubar", "aria-label": "Menu" });
  const titles = menus.map((m, i) =>
    h(
      "button",
      {
        type: "button",
        class: "menubar-title",
        role: "menuitem",
        "aria-haspopup": "menu",
        "aria-expanded": "false",
        tabindex: "-1",
        onpointerdown: (e: Event) => {
          e.preventDefault();
          if (openIndex === i) close();
          else open(i, false);
        },
        onpointerenter: () => {
          if (openIndex !== null && openIndex !== i) open(i, false);
        },
      },
      h("span", { class: "access-key" }, m.title[0]),
      m.title.slice(1),
    ),
  );
  bar.append(...titles);

  let openIndex: number | null = null;
  let popup: HTMLElement | null = null;
  /** The bar has the keyboard (Alt or F10) without a menu open. */
  let barFocus: number | null = null;

  function choose(it: Item): void {
    close();
    if (!isEnabled(it)) return;
    if (it.run) it.run();
    else opts.onAction(it.id);
  }

  function open(i: number, focusFirst: boolean): void {
    closePopup();
    openIndex = i;
    barFocus = null;
    titles.forEach((t, j) => {
      t.classList.toggle("open", j === i);
      t.setAttribute("aria-expanded", String(j === i));
    });
    const menu = h("div", { class: "context-menu menubar-menu", role: "menu" });
    // Separators only between groups that show something.
    let pendingSep = false;
    let any = false;
    for (const e of menus[i].entries) {
      if (e === null) {
        pendingSep = any;
        continue;
      }
      if (!isVisible(e)) continue;
      if (pendingSep) menu.append(h("div", { class: "menu-sep", role: "separator" }));
      pendingSep = false;
      any = true;
      const checked = e.checked?.();
      menu.append(
        h(
          "button",
          {
            type: "button",
            role: e.checked ? "menuitemcheckbox" : "menuitem",
            ...(e.checked ? { "aria-checked": String(!!checked) } : {}),
            class: "menu-item",
            disabled: !isEnabled(e),
            onclick: () => choose(e),
          },
          h("span", { class: "menu-check", "aria-hidden": "true" }, checked ? "✓" : ""),
          h("span", { class: "menu-label" }, labels.get(e.id) ?? e.label),
          e.keys ? h("span", { class: "menu-keys" }, e.keys) : null,
        ),
      );
    }
    document.body.append(menu);
    const r = titles[i].getBoundingClientRect();
    menu.style.left = `${Math.min(r.left, window.innerWidth - menu.getBoundingClientRect().width - 6)}px`;
    menu.style.top = `${r.bottom + 2}px`;
    popup = menu;
    if (focusFirst) items()[0]?.focus();
    else menu.focus();
  }

  function items(): HTMLButtonElement[] {
    return popup ? [...popup.querySelectorAll<HTMLButtonElement>(".menu-item:not(:disabled)")] : [];
  }

  function closePopup(): void {
    popup?.remove();
    popup = null;
    titles.forEach((t) => {
      t.classList.remove("open");
      t.setAttribute("aria-expanded", "false");
    });
  }

  function close(): void {
    closePopup();
    openIndex = null;
    setBarFocus(null);
  }

  function setBarFocus(i: number | null): void {
    barFocus = i;
    bar.classList.toggle("keys", i !== null || openIndex !== null);
    titles.forEach((t, j) => t.classList.toggle("focus", j === i));
  }

  // Keyboard: menus first (capture), then the shortcuts.
  let altAlone = false;
  document.addEventListener(
    "keydown",
    (e) => {
      if (e.key === "Alt") {
        altAlone = !e.repeat;
        return;
      }
      altAlone = false;
      if (openIndex !== null) {
        const list = items();
        const at = list.indexOf(document.activeElement as HTMLButtonElement);
        const n = menus.length;
        if (e.key === "Escape") close();
        else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          if (list.length) list[e.key === "ArrowDown" ? (at + 1) % list.length : (at - 1 + list.length) % list.length].focus();
        } else if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
          open((openIndex + (e.key === "ArrowRight" ? 1 : n - 1)) % n, true);
        } else if (e.key === "Tab") {
          close();
        } else return;
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      if (barFocus !== null) {
        const n = menus.length;
        if (e.key === "ArrowLeft" || e.key === "ArrowRight") setBarFocus((barFocus + (e.key === "ArrowRight" ? 1 : n - 1)) % n);
        else if (e.key === "Enter" || e.key === "ArrowDown" || e.key === " ") open(barFocus, true);
        else if (e.key === "Escape" || e.key === "F10") setBarFocus(null);
        else {
          const m = menus.findIndex((x) => x.key === e.key.toLowerCase());
          if (m >= 0) open(m, true);
          else setBarFocus(null);
        }
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      if (e.altKey && !e.ctrlKey) {
        const m = menus.findIndex((x) => x.key === e.key.toLowerCase());
        if (m >= 0 && !document.querySelector(".dialog-overlay")) {
          e.preventDefault();
          open(m, true);
        }
        return;
      }
      if (e.key === "F10" && !e.shiftKey) {
        e.preventDefault();
        setBarFocus(0);
        return;
      }
      if (e.key === "F5") {
        e.preventDefault();
        if (isEnabled({ id: "refresh", label: "" })) opts.onAction("refresh");
        return;
      }
      if (!e.ctrlKey || e.altKey || e.metaKey) return;
      const k = e.key.toLowerCase();
      const shortcut: Record<string, string> = { z: "undo", e: "disk.eject", r: "refresh", n: "partition.new" };
      const id = shortcut[k];
      if (!id || e.shiftKey) return;
      const typing = document.activeElement instanceof HTMLInputElement || document.activeElement instanceof HTMLTextAreaElement;
      // In a text field Ctrl+Z undoes typing (the UI does that for "undo").
      if (typing && id !== "undo") return;
      e.preventDefault();
      if (enabled.get(id) === true || (id === "undo" && typing)) opts.onAction(id);
    },
    true,
  );
  document.addEventListener(
    "keyup",
    (e) => {
      if (e.key === "Alt" && altAlone) {
        altAlone = false;
        e.preventDefault();
        if (openIndex !== null) close();
        else setBarFocus(barFocus === null ? 0 : null);
      }
    },
    true,
  );
  document.addEventListener(
    "pointerdown",
    (e) => {
      const t = e.target as Node;
      if (openIndex !== null && !bar.contains(t) && !popup?.contains(t)) close();
      else if (barFocus !== null && !bar.contains(t)) setBarFocus(null);
    },
    true,
  );
  window.addEventListener("blur", close);

  return {
    element: bar,
    setState(en, lb, vis) {
      for (const [k, v] of Object.entries(en)) enabled.set(k, v);
      for (const [k, v] of Object.entries(lb ?? {})) labels.set(k, v);
      for (const [k, v] of Object.entries(vis ?? {})) visible.set(k, v);
    },
  };
}
