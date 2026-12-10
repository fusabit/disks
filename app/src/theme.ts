// System / Light / Dark theme preference.
// "system" leaves <html> without data-theme so the CSS media query decides;
// that keeps the first paint correct before any script runs.

import { h } from "./dom";

export type ThemePref = "system" | "light" | "dark";
const KEY = "fusabit.theme";

function load(): ThemePref {
  try {
    const v = localStorage.getItem(KEY);
    if (v === "light" || v === "dark" || v === "system") return v;
  } catch {
    /* storage unavailable: fall back to system */
  }
  return "system";
}

function save(pref: ThemePref): void {
  try {
    localStorage.setItem(KEY, pref);
  } catch {
    /* not fatal: the choice just won't be remembered */
  }
}

function apply(pref: ThemePref): void {
  if (pref === "system") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = pref;
}

/** The preference now. */
export function currentTheme(): ThemePref {
  return load();
}

/** Change the preference from elsewhere (the Windows menu bar): applied,
 *  remembered, and the segmented control follows. */
export function setThemePref(pref: ThemePref): void {
  apply(pref);
  save(pref);
  window.dispatchEvent(new CustomEvent("fusabit:theme", { detail: pref }));
}

/** Apply the saved preference immediately (call before first render). */
export function initTheme(): ThemePref {
  const pref = load();
  apply(pref);
  return pref;
}

/** Segmented control: System | Light | Dark. */
export function themeSwitch(initial: ThemePref): HTMLElement {
  const options: [ThemePref, string][] = [
    ["system", "System"],
    ["light", "Light"],
    ["dark", "Dark"],
  ];
  let current = initial;
  const group = h("div", { class: "segmented", role: "radiogroup", "aria-label": "Theme" });
  const buttons = options.map(([value, label]) =>
    h(
      "button",
      {
        type: "button",
        role: "radio",
        "data-value": value,
        onclick: () => select(value),
        onkeydown: (e: Event) => {
          const k = (e as KeyboardEvent).key;
          if (k !== "ArrowLeft" && k !== "ArrowRight") return;
          e.preventDefault();
          const i = options.findIndex(([v]) => v === current);
          const next = options[(i + (k === "ArrowRight" ? 1 : options.length - 1)) % options.length][0];
          select(next);
          buttons.find((b) => b.dataset.value === next)?.focus();
        },
      },
      label,
    ),
  );
  function sync(): void {
    for (const b of buttons) {
      const on = b.dataset.value === current;
      b.setAttribute("aria-checked", String(on));
      b.tabIndex = on ? 0 : -1;
    }
  }
  function select(value: ThemePref): void {
    current = value;
    apply(value);
    save(value);
    sync();
  }
  group.append(...buttons);
  sync();
  window.addEventListener("fusabit:theme", (e) => {
    current = (e as CustomEvent<ThemePref>).detail;
    sync();
  });
  return group;
}
