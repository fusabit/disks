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

export function reasonText(r: ProtectionReason): string {
  switch (r.kind) {
    case "bootDisk":
      return "Your Mac is running from this disk.";
    case "internal":
      return "This is an internal disk.";
    case "locationUnknown":
      return "macOS did not report whether this disk is internal or external.";
    case "systemVolumeMounted":
      return `A macOS system volume is mounted from it (${r.mountPoint}).`;
  }
}

/** A short colour class for the disk map, based on file system or type. */
export function fsClass(p: Partition): string {
  const fs = (p.filesystem ?? "").toLowerCase();
  const type = (p.typeName ?? "").toLowerCase();
  if (p.apfsContainer || fs.includes("apfs")) return "fs-apfs";
  if (type === "efi") return "fs-efi";
  if (fs.includes("exfat")) return "fs-exfat";
  if (fs.includes("fat")) return "fs-fat";
  if (fs.includes("ntfs") || type.includes("microsoft basic data")) return "fs-ntfs";
  if (fs.includes("hfs") || type.includes("apple_hfs")) return "fs-hfs";
  if (fs.includes("ext") || type.includes("linux")) return "fs-linux";
  return "fs-other";
}

export function fsLabel(p: Partition): string {
  if (p.filesystem) return p.filesystem;
  if ((p.typeName ?? "").toLowerCase().includes("linux")) return "Linux (unreadable by macOS)";
  return "Unknown";
}
