// Long error texts from the helper: a plain sentence for everyone, the
// technical part (command lines, PowerShell error records, tool output)
// under a collapsed "Show details". Pure text logic in `splitDetails`; the
// element in `errorBlock`.

import { h } from "./dom";

/** A line that starts with a command we run (its arguments follow). */
const COMMAND =
  /^(windows-storage|fusabit-write-table|diskutil|mke2fs|e2fsck|resize2fs|tune2fs|e2label|mkntfs|ntfsresize|ntfsfix|ntfslabel|fatresize|newfs_hfs|fsck_hfs|chkdsk|powershell)(\.exe)?\b/i;
/** Where a command line ends and plain words begin ("… failed:"). */
const AFTER_COMMAND = [" failed:", " failed", " could not ", " refused "];
/** PowerShell error-record lines and other noise nobody needs to read. */
const NOISE = [/^\s*\+\s/, /^\s*At line:\d+/i, /CategoryInfo\s*:/, /FullyQualifiedErrorId\s*:/, /^\s*[~+]+\s*$/, /^\s*$/];
/** Longest plain text shown before the rest goes under details. */
const MAX_PLAIN = 320;

export interface Split {
  /** What to show: plain sentences, never a command line. */
  plain: string;
  /** Everything as it came, when it holds more than the plain text. */
  details: string | null;
}

/** The first line of tool output worth showing (e.g. "Add-PartitionAccessPath : Not Supported"). */
function firstMessage(lines: string[]): string | null {
  for (const l of lines) {
    if (NOISE.some((r) => r.test(l)) || COMMAND.test(l.trim())) continue;
    return l.trim();
  }
  return null;
}

function clip(s: string): string {
  if (s.length <= MAX_PLAIN) return s;
  const cut = s.lastIndexOf(" ", MAX_PLAIN);
  return `${s.slice(0, cut > MAX_PLAIN / 2 ? cut : MAX_PLAIN)}…`;
}

export function splitDetails(text: string): Split {
  const all = text.replace(/\r\n/g, "\n").trim();
  const lines = all.split("\n");
  const first = lines[0]?.trim() ?? "";
  let plain = first;
  let technical = lines.length > 1;
  if (COMMAND.test(first)) {
    technical = true;
    // "<command> failed:" / "<command> could not lock …": the words after
    // the command line, without it.
    const at = AFTER_COMMAND.map((m) => first.indexOf(m)).filter((i) => i >= 0).sort((a, b) => a - b)[0];
    const rest = at == null ? "" : first.slice(at).trim().replace(/:$/, "");
    const words = rest.startsWith("failed") || rest === "" ? "A command failed." : `The command ${rest}`;
    const msg = firstMessage(lines.slice(1));
    plain = msg ? `${words.replace(/\.$/, "")}: ${msg}` : words;
  } else if (lines.length > 1) {
    // Plain sentences first, tool output after them: only the sentences.
    const plainLines: string[] = [];
    for (const l of lines) {
      if (COMMAND.test(l.trim()) || NOISE.slice(0, 5).some((r) => r.test(l))) break;
      if (!l.trim()) {
        if (plainLines.length) break;
        continue;
      }
      plainLines.push(l.trim());
      if (plainLines.join(" ").length > MAX_PLAIN) break;
    }
    plain = plainLines.join(" ");
    technical = plainLines.length < lines.filter((l) => l.trim()).length;
  }
  if (plain.length > MAX_PLAIN) technical = true;
  return { plain: clip(plain), details: technical ? all : null };
}

/** A paragraph for an error or note, with the technical part collapsed. */
export function errorBlock(text: string, cls = "error-text"): HTMLElement {
  const { plain, details } = splitDetails(text);
  if (!details) return h("p", { class: cls }, plain);
  return h(
    "div",
    { class: "error-block" },
    h("p", { class: cls }, plain),
    h("details", { class: "output" }, h("summary", {}, "Show details"), h("pre", { class: "pre" }, details)),
  );
}
