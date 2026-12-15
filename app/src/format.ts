import type { Disk, FsKey, FsKind, PartitionScheme, ProtectionReason } from "./types";

/** Decimal units, like Finder and Disk Utility. */
export function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  let value = bytes;
  let i = 0;
  while (value >= 1000 && i < units.length - 1) {
    value /= 1000;
    i++;
  }
  const digits = i === 0 || value >= 100 ? 0 : 1;
  return `${value.toFixed(digits)} ${units[i]}`;
}

export function schemeLabel(s: PartitionScheme): string {
  switch (s.kind) {
    case "gpt":
      return "GUID (GPT)";
    case "mbr":
      return "Master Boot Record (MBR)";
    case "applePartitionMap":
      return "Apple Partition Map";
    case "none":
      return "No partition table";
    case "other":
      return s.raw;
  }
}

export function diskTitle(d: Disk): string {
  // Disk images are named after their file, e.g. "fusabit-test-disk.dmg".
  if (d.imagePath) return d.imagePath.split("/").pop() || d.imagePath;
  if (d.mediaName) return d.mediaName;
  if (d.isVirtual) return "Disk image";
  return d.id;
}

export function locationLabel(d: Disk): string {
  if (d.isVirtual) return "Disk image";
  switch (d.location) {
    case "internal":
      return "Internal";
    case "external":
      return "External";
    case "unknown":
      return "Location unknown";
  }
}

/** The system the app runs on: some words differ (the Mac, Windows).
 *  Known from the web view at once; `setPlatform` confirms it. */
let platform: "macos" | "windows" | "linux" = /Windows/.test(navigator.userAgent) ? "windows" : "macos";

export function setPlatform(p: string): void {
  if (p === "macos" || p === "windows" || p === "linux") platform = p;
}

export const onWindows = (): boolean => platform === "windows";

/**
 * Short, human reasons. All mounted system volumes collapse into one line;
 * their mount points are returned separately for an optional detail view.
 */
export function protectionSummary(reasons: ProtectionReason[]): { lines: string[]; systemMounts: string[] } {
  const lines: string[] = [];
  const systemMounts: string[] = [];
  for (const r of reasons) {
    switch (r.kind) {
      case "bootDisk":
        lines.push(onWindows() ? "Windows is running from this disk." : "Your Mac is running from this disk.");
        break;
      case "internal":
        lines.push("It is an internal disk.");
        break;
      case "locationUnknown":
        lines.push(`${onWindows() ? "Windows" : "macOS"} did not say whether it is internal or external.`);
        break;
      case "systemVolumeMounted":
        systemMounts.push(r.mountPoint);
        break;
    }
  }
  if (systemMounts.length > 0 && onWindows()) {
    // Windows: each says what it is ("D:\ (page file)").
    lines.push(
      systemMounts.length === 1
        ? `Windows needs it: ${systemMounts[0]}.`
        : `Windows needs it: ${systemMounts.join(", ")}.`,
    );
  } else if (systemMounts.length > 0) {
    lines.push(
      systemMounts.length === 1
        ? "A macOS system volume is mounted from it."
        : `${systemMounts.length} macOS system volumes are mounted from it.`,
    );
  }
  return { lines, systemMounts };
}

/** Shown for gaps between partitions; matches core's FsKind::Unallocated. */
export const UNALLOCATED: FsKind = { key: "free", label: "Unallocated", mountable: false };

export function bestUsedFor(kind: FsKey): string {
  if (onWindows()) {
    switch (kind) {
      case "apfs":
      case "hfsplus":
        return "Macs. Windows cannot read it without extra tools.";
      case "ntfs":
        return "Windows disks: Windows' own file system. Macs can read it but not write to it.";
      case "ext2":
      case "ext3":
      case "ext4":
      case "btrfs":
      case "xfs":
        return "Linux systems. Windows cannot read it without extra tools.";
      case "unknown":
        return "Unknown format: Windows doesn't mount it. Check for errors reads it (as administrator) and shows what it holds; it may be empty or used by another system.";
    }
  }
  switch (kind) {
    case "apfs":
      return "Macs only: macOS, Time Machine and everyday files on a Mac.";
    case "hfsplus":
      return "Older Macs and Time Machine on macOS before Big Sur.";
    case "exfat":
      return "Sharing between Mac, Windows and Linux, including files over 4 GB.";
    case "fat32":
      return "Widest compatibility (cameras, TVs, older devices); files must be under 4 GB.";
    case "fat16":
    case "fat12":
      return "Very small or very old devices. Prefer FAT32 or exFAT for new data.";
    case "ntfs":
      return "Windows disks. macOS can read NTFS but cannot write to it.";
    case "ext2":
    case "ext3":
    case "ext4":
    case "btrfs":
    case "xfs":
      return "Linux systems. macOS cannot read it without extra tools.";
    case "swap":
      return "Virtual memory for a Linux system. It holds no files.";
    case "efi":
      return "Boot loaders only. Leave it alone and don't store files here.";
    case "recovery":
      return "Repairing or reinstalling the operating system. Leave it alone.";
    case "free":
      return "A new partition: right-click it, or choose Partition → New Partition.";
    case "unknown":
      return "Unknown format. macOS can't read it; it may be empty or used by another system.";
  }
}
