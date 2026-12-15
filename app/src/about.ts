// The About window: rotating mark, name, version and build, copyright,
// licence and links. Same tokens as the main window, so it follows the
// theme; Esc and Cmd+W close it.

import "@fontsource/inter/400.css";
import "@fontsource/inter/500.css";
import "@fontsource/space-grotesk/700.css";
import "./styles.css";

import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, inApp } from "./api";
import { createSpinningMark } from "./logo";
import { initTheme } from "./theme";

initTheme();
// Follow theme changes made in the main window while this one is open.
window.addEventListener("storage", (e) => {
  if (e.key === "fusabit.theme") initTheme();
});

document.getElementById("about-mark")!.append(createSpinningMark());

const versionEl = document.getElementById("about-version")!;
if (inApp) {
  void api.info().then((info) => {
    versionEl.textContent = `Version ${info.version} (build ${info.build})`;
  });
} else {
  versionEl.textContent = "Version (demo)";
}

for (const b of document.querySelectorAll<HTMLButtonElement>("[data-link]")) {
  b.addEventListener("click", () => {
    if (inApp) void api.openLink(b.dataset.link as "website" | "repository");
  });
}

document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" || (e.key === "w" && (e.metaKey || e.ctrlKey))) {
    e.preventDefault();
    if (inApp) void getCurrentWindow().close();
  }
});
document.addEventListener("contextmenu", (e) => e.preventDefault());

// Windows: tell the app the page is up (its window test waits for it;
// macOS has no such command).
if (inApp) void api.aboutReady().catch(() => undefined);
