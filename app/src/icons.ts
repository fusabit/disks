// Inline icons (our own, so they look the same on every platform).
// Constant markup only — never pass user data through here.

const ICONS = {
  lock: '<svg viewBox="0 0 16 16" aria-hidden="true"><rect x="3" y="7" width="10" height="7.5" rx="1.8" fill="currentColor"/><path d="M5.2 7V5.2a2.8 2.8 0 0 1 5.6 0V7" fill="none" stroke="currentColor" stroke-width="1.6"/></svg>',
  // A mounted volume: a drive with its light on.
  mounted: '<svg viewBox="0 0 16 16" aria-hidden="true"><rect x="1.8" y="4.2" width="12.4" height="7.6" rx="1.8" fill="none" stroke="currentColor" stroke-width="1.5"/><circle cx="11.2" cy="8" r="1.3" fill="currentColor"/></svg>',
  info: '<svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.6" fill="none" stroke="currentColor" stroke-width="1.4"/><rect x="7.25" y="7" width="1.5" height="4.6" rx=".75" fill="currentColor"/><circle cx="8" cy="4.9" r=".95" fill="currentColor"/></svg>',
  refresh: '<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M13 8a5 5 0 1 1-1.5-3.6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><path d="M12.6 1.8v3.1H9.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>',
} as const;

export type IconName = keyof typeof ICONS;

export function icon(name: IconName, className = "icon"): SVGElement {
  const t = document.createElement("template");
  t.innerHTML = ICONS[name];
  const svg = t.content.firstElementChild as SVGElement;
  svg.setAttribute("class", className);
  return svg;
}
