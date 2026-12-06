// Fusabit mark (from assets/fusabit-mark.svg, metadata stripped) and the
// startup animation: intro in the centre, then a glide to the bottom-right
// corner where the ring keeps rotating slowly next to the word "fusabit". Colours come from CSS tokens.

const MARK_SVG =
  '<svg viewBox="0 0 64 64" class="mark" aria-hidden="true">' +
  '<g class="ring"><g transform="rotate(-90 32 32)" fill="none" stroke-width="10">' +
  '<circle class="ring-seg1" cx="32" cy="32" r="22" stroke-dasharray="62 76.23" stroke-dashoffset="0"/>' +
  '<circle class="ring-seg2" cx="32" cy="32" r="22" stroke-dasharray="40 98.23" stroke-dashoffset="-64.7"/>' +
  '<circle class="ring-seg3" cx="32" cy="32" r="22" stroke-dasharray="28 110.23" stroke-dashoffset="-107.4"/>' +
  "</g></g>" +
  '<g class="f-mark" transform="translate(33.4 32) scale(0.46) translate(-32 -32)">' +
  '<rect class="f-body" x="14" y="10" width="12" height="44" rx="3"/>' +
  '<rect class="f-body" x="14" y="10" width="36" height="12" rx="3"/>' +
  '<rect class="f-bit" x="30" y="30" width="12" height="12" rx="3"/>' +
  "</g></svg>";

export function createMark(): SVGSVGElement {
  const t = document.createElement("template");
  t.innerHTML = MARK_SVG;
  return t.content.firstElementChild as SVGSVGElement;
}

/**
 * The mark with a slowly turning ring (status-bar lockup, About window).
 *
 * The ring and the "F" are two SVGs stacked in an HTML element, and the
 * rotation is a CSS animation on the ring's HTML wrapper, not on an SVG
 * group. WebKit runs `transform` animations on the compositor, which it
 * can do for an HTML element (its own layer) but not for an element inside
 * an SVG: there the ring only moved when something else repainted the
 * page, so it seemed to stop and start at random. Pure CSS; nothing in
 * the app re-creates or restyles these elements after they are made.
 */
export function createSpinningMark(): HTMLSpanElement {
  const full = createMark();
  const ring = full.cloneNode(true) as SVGSVGElement;
  ring.querySelector(".f-mark")?.remove();
  full.querySelector(".ring")?.remove();
  const spin = document.createElement("span");
  spin.className = "ring-spin";
  spin.append(ring);
  const stack = document.createElement("span");
  stack.className = "mark-stack";
  stack.append(spin, full);
  return stack;
}

const INTRO_HOLD_MS = 2000;
const GLIDE_MS = 600;

/**
 * Runs the intro. Never delays the app: disk discovery is started by the
 * caller before this, and any click or key press skips straight to the end.
 */
export function runIntro(app: HTMLElement, corner: HTMLElement): void {
  // Lockup: the mark (rotating ring) and the still word "fusabit".
  const markSlot = document.createElement("span");
  markSlot.className = "corner-mark";
  markSlot.append(createSpinningMark());
  const word = document.createElement("span");
  word.className = "corner-word";
  word.textContent = "fusabit";
  corner.replaceChildren(markSlot, word);
  let overlay: HTMLDivElement | null = null;
  let done = false;
  let holdTimer = 0;

  const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (reduce) {
    finish();
    return;
  }

  overlay = document.createElement("div");
  overlay.className = "intro";
  const big = createMark();
  big.classList.add("intro-mark");
  overlay.append(big);
  document.body.append(overlay);
  app.classList.add("app-hidden");
  corner.classList.add("corner-hidden");

  holdTimer = window.setTimeout(glide, INTRO_HOLD_MS);
  window.addEventListener("pointerdown", skip, true);
  window.addEventListener("keydown", skip, true);

  function glide(): void {
    if (done) return;
    const from = big.getBoundingClientRect();
    // The mark glides into its slot; the word fades in once it lands
    // (see finish(), which removes .corner-hidden).
    const to = markSlot.getBoundingClientRect();
    const scale = to.width / from.width;
    const dx = to.left + to.width / 2 - (from.left + from.width / 2);
    const dy = to.top + to.height / 2 - (from.top + from.height / 2);
    big.style.transition = `transform ${GLIDE_MS}ms cubic-bezier(0.22, 0.8, 0.24, 1)`;
    big.style.transform = `translate(${dx}px, ${dy}px) scale(${scale})`;
    overlay?.classList.add("leaving");
    app.classList.remove("app-hidden");
    window.setTimeout(finish, GLIDE_MS);
  }

  function skip(): void {
    finish();
  }

  function finish(): void {
    if (done) return;
    done = true;
    window.clearTimeout(holdTimer);
    window.removeEventListener("pointerdown", skip, true);
    window.removeEventListener("keydown", skip, true);
    overlay?.remove();
    app.classList.remove("app-hidden");
    corner.classList.remove("corner-hidden");
    // Landed: the ring starts turning 1 s from now (CSS animation-delay).
    markSlot.classList.add("landed");
  }
}
