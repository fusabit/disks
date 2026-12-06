// One shared tooltip, positioned in the viewport so scroll containers
// (like the partition table) never clip it. Shows on hover and on focus.

let tip: HTMLDivElement | null = null;

function el(): HTMLDivElement {
  if (!tip) {
    tip = document.createElement("div");
    tip.className = "tooltip";
    tip.setAttribute("role", "tooltip");
    tip.id = "tooltip";
    document.body.append(tip);
  }
  return tip;
}

function show(anchor: HTMLElement, text: string): void {
  const t = el();
  t.textContent = text;
  t.classList.add("visible");
  const a = anchor.getBoundingClientRect();
  const r = t.getBoundingClientRect();
  const margin = 8;
  let left = a.left + a.width / 2 - r.width / 2;
  left = Math.max(margin, Math.min(left, window.innerWidth - r.width - margin));
  let top = a.bottom + 8;
  if (top + r.height > window.innerHeight - margin) top = a.top - r.height - 8;
  t.style.left = `${left}px`;
  t.style.top = `${top}px`;
  anchor.setAttribute("aria-describedby", t.id);
}

function hide(anchor: HTMLElement): void {
  tip?.classList.remove("visible");
  anchor.removeAttribute("aria-describedby");
}

export function attachTooltip(anchor: HTMLElement, text: string): HTMLElement {
  anchor.addEventListener("mouseenter", () => show(anchor, text));
  anchor.addEventListener("mouseleave", () => hide(anchor));
  anchor.addEventListener("focus", () => show(anchor, text));
  anchor.addEventListener("blur", () => hide(anchor));
  anchor.addEventListener("keydown", (e) => {
    if (e.key === "Escape") hide(anchor);
  });
  return anchor;
}
