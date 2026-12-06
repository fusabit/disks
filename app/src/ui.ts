// Our own dialog and context-menu components (same look on every
// platform; no native widgets).

import { h } from "./dom";

type Child = Node | string | null | undefined | false;

export interface DialogButton {
  label: string;
  kind?: "default" | "primary" | "danger";
  /** Return false to keep the dialog open. */
  action?: () => boolean | void | Promise<boolean | void>;
  disabled?: boolean;
  /** Focused when the dialog opens. */
  autofocus?: boolean;
}

export interface Dialog {
  el: HTMLElement;
  close(): void;
  setDisabled(label: string, disabled: boolean): void;
  setBody(...children: Child[]): void;
  setButtons(buttons: DialogButton[]): void;
}

let openDialogs = 0;
export function dialogOpen(): boolean {
  return openDialogs > 0;
}

/**
 * Modal dialog. Esc (and the overlay) cancel unless `dismissable` is false.
 * Focus stays inside while it is open and returns afterwards.
 */
export function openDialog(opts: {
  title: string;
  body: Child[];
  buttons: DialogButton[];
  dismissable?: boolean;
  wide?: boolean;
  onClose?: () => void;
}): Dialog {
  const previous = document.activeElement as HTMLElement | null;
  const bodyEl = h("div", { class: "dialog-body" });
  const footer = h("div", { class: "dialog-buttons" });
  const titleId = `dlg-${Math.random().toString(36).slice(2)}`;
  const box = h(
    "div",
    { class: `dialog${opts.wide ? " wide" : ""}`, role: "dialog", "aria-modal": "true", "aria-labelledby": titleId },
    h("h2", { class: "dialog-title", id: titleId }, opts.title),
    bodyEl,
    footer,
  );
  const overlay = h("div", { class: "dialog-overlay" }, box);
  let dismissable = opts.dismissable ?? true;
  let closed = false;

  function close(): void {
    if (closed) return;
    closed = true;
    openDialogs--;
    overlay.remove();
    document.removeEventListener("keydown", onKey, true);
    opts.onClose?.();
    previous?.focus?.();
  }

  function onKey(e: KeyboardEvent): void {
    if (e.key === "Escape" && dismissable) {
      e.preventDefault();
      e.stopPropagation();
      close();
    } else if (e.key === "Tab") {
      const focusable = [...box.querySelectorAll<HTMLElement>("button, input, select, textarea, [tabindex='0'], summary")].filter(
        (x) => !(x as HTMLButtonElement).disabled && x.offsetParent !== null,
      );
      if (focusable.length === 0) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
      }
    }
  }

  function setBody(...children: Child[]): void {
    bodyEl.replaceChildren(...children.filter((c): c is Node | string => !!c));
  }

  function setButtons(buttons: DialogButton[]): void {
    footer.replaceChildren(
      ...buttons.map((b) =>
        h(
          "button",
          {
            type: "button",
            class: `btn${b.kind === "primary" ? " btn-primary" : b.kind === "danger" ? " btn-danger" : ""}`,
            disabled: !!b.disabled,
            "data-label": b.label,
            onclick: async () => {
              const keep = b.action ? (await b.action()) === false : false;
              if (!keep) close();
            },
          },
          b.label,
        ),
      ),
    );
    const auto = buttons.findIndex((b) => b.autofocus);
    if (auto >= 0) footer.querySelectorAll("button")[auto]?.focus();
  }

  overlay.addEventListener("pointerdown", (e) => {
    if (e.target === overlay && dismissable) close();
  });
  document.addEventListener("keydown", onKey, true);
  openDialogs++;
  document.body.append(overlay);
  setBody(...opts.body);
  setButtons(opts.buttons);
  if (!box.contains(document.activeElement)) {
    (box.querySelector<HTMLElement>("[autofocus], input, select") ?? footer.querySelector("button"))?.focus();
  }

  return {
    el: box,
    close,
    setBody,
    setButtons(buttons) {
      setButtons(buttons);
    },
    setDisabled(label, disabled) {
      const b = footer.querySelector<HTMLButtonElement>(`button[data-label="${CSS.escape(label)}"]`);
      if (b) b.disabled = disabled;
    },
    // Allows a running dialog (e.g. Apply progress) to block Esc.
    set dismissable(v: boolean) {
      dismissable = v;
    },
  } as Dialog & { dismissable: boolean };
}

/** Small message dialog with one OK button. */
export function alertDialog(title: string, message: string): void {
  openDialog({ title, body: [h("p", {}, message)], buttons: [{ label: "OK", kind: "primary", autofocus: true }] });
}

export type MenuEntry =
  | { label: string; onSelect?: () => void; disabled?: boolean; danger?: boolean }
  | { note: string }
  | { header: string }
  | "separator";

let closeMenu: (() => void) | null = null;

/** Context menu at the pointer. Arrow keys move, Enter selects, Esc closes. */
export function openContextMenu(x: number, y: number, entries: MenuEntry[]): void {
  closeMenu?.();
  const menu = h("div", { class: "context-menu", role: "menu" });
  for (const e of entries) {
    if (e === "separator") {
      menu.append(h("div", { class: "menu-sep", role: "separator" }));
    } else if ("header" in e) {
      menu.append(h("div", { class: "menu-header" }, e.header));
    } else if ("note" in e) {
      menu.append(h("div", { class: "menu-note" }, e.note));
    } else {
      menu.append(
        h(
          "button",
          {
            type: "button",
            role: "menuitem",
            class: `menu-item${e.danger ? " danger" : ""}`,
            disabled: !!e.disabled || !e.onSelect,
            onclick: () => {
              close();
              e.onSelect?.();
            },
          },
          e.label,
        ),
      );
    }
  }
  document.body.append(menu);
  const r = menu.getBoundingClientRect();
  menu.style.left = `${Math.min(x, window.innerWidth - r.width - 6)}px`;
  menu.style.top = `${Math.min(y, window.innerHeight - r.height - 6)}px`;
  const items = () => [...menu.querySelectorAll<HTMLButtonElement>(".menu-item:not(:disabled)")];
  items()[0]?.focus();

  function onDown(e: Event): void {
    if (!menu.contains(e.target as Node)) close();
  }
  function onKey(e: KeyboardEvent): void {
    const list = items();
    const i = list.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const next = e.key === "ArrowDown" ? (i + 1) % list.length : (i - 1 + list.length) % list.length;
      list[next]?.focus();
    }
  }
  function close(): void {
    menu.remove();
    document.removeEventListener("pointerdown", onDown, true);
    document.removeEventListener("keydown", onKey, true);
    window.removeEventListener("blur", close);
    closeMenu = null;
  }
  closeMenu = close;
  document.addEventListener("pointerdown", onDown, true);
  document.addEventListener("keydown", onKey, true);
  window.addEventListener("blur", close);
}
