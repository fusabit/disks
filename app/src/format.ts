import type { Disk, Partition, PartitionScheme, ProtectionReason } from "./types";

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
        lines.push("Your Mac is running from this disk.");
        break;
      case "internal":
        lines.push("It is an internal disk.");
        break;
      case "locationUnknown":
        lines.push("macOS did not say whether it is internal or external.");
        break;
      case "systemVolumeMounted":
        systemMounts.push(r.mountPoint);
        break;
    }
  }
  if (systemMounts.length > 0) {
    lines.push(
      systemMounts.length === 1
        ? "A macOS system volume is mounted from it."
        : `${systemMounts.length} macOS system volumes are mounted from it.`,
    );
  }
  return { lines, systemMounts };
}

/** File-system family; drives the colour token and the advice text. */
export type FsKind = "apfs" | "ext4" | "ntfs" | "exfat" | "fat32" | "hfs" | "efi" | "unknown";

export function fsKind(p: Partition): FsKind {
  const fs = (p.filesystem ?? "").toLowerCase();
  const type = (p.typeName ?? "").toLowerCase();
  if (type === "efi") return "efi";
  if (p.apfsContainer || fs.includes("apfs") || type.startsWith("apple_apfs")) return "apfs";
  if (fs.includes("exfat")) return "exfat";
  if (fs.includes("fat")) return "fat32";
  if (fs.includes("ntfs")) return "ntfs";
  if (fs.includes("hfs") || type === "apple_hfs") return "hfs";
  if (fs.startsWith("ext") || type.includes("linux")) return "ext4";
  return "unknown";
}

export function fsLabel(p: Partition): string {
  switch (fsKind(p)) {
    case "apfs":
      return "APFS";
    case "exfat":
      return "exFAT";
    case "fat32":
      return "FAT32";
    case "efi":
      return "EFI (FAT32)";
    case "ntfs":
      return "NTFS";
    case "hfs":
      return "HFS+";
    case "ext4":
      return p.filesystem ?? "Linux";
    case "unknown":
      return p.filesystem ?? "Unknown";
  }
}

export function bestUsedFor(p: Partition): string {
  switch (fsKind(p)) {
    case "apfs":
      return "Macs only: macOS, Time Machine and everyday files on a Mac.";
    case "exfat":
      return "Sharing between Mac, Windows and Linux, including files over 4 GB.";
    case "fat32":
      return "Widest compatibility (cameras, TVs, older devices); files must be under 4 GB.";
    case "efi":
      return "Boot loaders only. Leave it alone and don't store files here.";
    case "ntfs":
      return "Windows disks. macOS can read NTFS but cannot write to it.";
    case "hfs":
      return "Older Macs and Time Machine on macOS before Big Sur.";
    case "ext4":
      return "Linux systems. macOS cannot read it without extra tools.";
    case "unknown":
      return "Unknown format. macOS can't read it; it may be empty or used by another system.";
  }
}
