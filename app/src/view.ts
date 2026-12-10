// "View" menu in the top bar: display preferences that change only how
// things are shown, never what is on disk. Choices are remembered.

import { h } from "./dom";

const SHOW_IDS_KEY = "fusabit.showIdentifiers";

export interface ViewPrefs {
  /** Full technical view: device identifiers first and prominent. */
  showIdentifiers: boolean;
}

export function loadViewPrefs(): ViewPrefs {
  let showIdentifiers = false;
  try {
    showIdentifiers = localStorage.getItem(SHOW_IDS_KEY) === "1";
  } catch {
    // Storage unavailable: use defaults.
  }
  return { showIdentifiers };
}

function save(prefs: ViewPrefs): void {
  try {
    localStorage.setItem(SHOW_IDS_KEY, prefs.showIdentifiers ? "1" : "0");
  } catch {
    // Not remembered, but still applied.
  }
}

/** Change "Show identifiers" from elsewhere (the Windows menu bar). */
export function setShowIdentifiers(prefs: ViewPrefs, on: boolean): void {
  prefs.showIdentifiers = on;
  save(prefs);
  window.dispatchEvent(new CustomEvent("fusabit:view"));
}

/** Builds the View button and its popover. */
export function viewMenu(prefs: ViewPrefs, onChange: () => void): HTMLElement {
  const panelId = "view-panel";
  const toggle = h(
    "button",
    {
      type: "button",
      class: "switch",
      role: "switch",
      "aria-checked": String(prefs.showIdentifiers),
      "aria-labelledby": "show-ids-label",
      onclick: () => {
        prefs.showIdentifiers = !prefs.showIdentifiers;
        toggle.setAttribute("aria-checked", String(prefs.showIdentifiers));
        save(prefs);
        onChange();
      },
    },
    h("span", { class: "switch-knob" }),
  );

  const panel = h(
    "div",
    { class: "popover", id: panelId, role: "dialog", "aria-label": "View settings", hidden: "" },
    h("div", { class: "popover-title" }, "View settings"),
    h(
      "div",
      { class: "setting" },
      h(
        "div",
        { class: "setting-text" },
        h("span", { id: "show-ids-label", class: "setting-label" }, "Show identifiers"),
        h(
          "span",
          { class: "setting-help" },
          "Technical view: device identifiers such as disk0s2 first, raw partition types, APFS container rows.",
        ),
      ),
      toggle,
    ),
  );

  const button = h(
    "button",
    {
      type: "button",
      class: "btn",
      "aria-haspopup": "dialog",
      "aria-expanded": "false",
      "aria-controls": panelId,
      onclick: () => setOpen(panel.hidden),
    },
    "View",
  );

  function setOpen(open: boolean): void {
    panel.hidden = !open;
    button.setAttribute("aria-expanded", String(open));
    if (open) toggle.focus();
  }

  const wrap = h("div", { class: "view-menu" }, button, panel);
  window.addEventListener("fusabit:view", () => toggle.setAttribute("aria-checked", String(prefs.showIdentifiers)));
  document.addEventListener("pointerdown", (e) => {
    if (!panel.hidden && !wrap.contains(e.target as Node)) setOpen(false);
  });
  wrap.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !panel.hidden) {
      setOpen(false);
      button.focus();
    }
  });
  return wrap;
}
