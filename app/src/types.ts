// Mirrors fusabit-core's model as serialized by the `list_disks` command.

export type Location = "internal" | "external" | "unknown";

export type PartitionScheme =
  | { kind: "gpt" }
  | { kind: "mbr" }
  | { kind: "applePartitionMap" }
  | { kind: "none" }
  | { kind: "other"; raw: string };

export type ProtectionReason =
  | { kind: "internal" }
  | { kind: "locationUnknown" }
  | { kind: "bootDisk" }
  | { kind: "systemVolumeMounted"; mountPoint: string };

export interface Protection {
  isProtected: boolean;
  reasons: ProtectionReason[];
}

export interface ApfsVolume {
  id: string;
  name: string | null;
  mountPoint: string | null;
  capacityInUse: number | null;
  osInternal: boolean;
}

export interface ApfsContainer {
  id: string;
  size: number;
  physicalStores: string[];
  volumes: ApfsVolume[];
}

/** Keys of fusabit-core's FsKind (see crates/core/src/fs_kind.rs). */
export type FsKey =
  | "apfs" | "hfsplus" | "ntfs" | "exfat" | "fat32" | "fat16" | "fat12"
  | "ext2" | "ext3" | "ext4" | "btrfs" | "xfs" | "swap"
  | "efi" | "recovery" | "free" | "unknown";

export interface FsKind {
  key: FsKey;
  /** Neutral label from core, e.g. "FAT32", "EFI System". */
  label: string;
}

export interface Partition {
  id: string;
  size: number;
  /** Raw OS partition type; only shown as "Partition type (raw)". */
  typeName: string | null;
  filesystem: string | null;
  fs: FsKind;
  /** Volume name, or a neutral description such as "APFS container". */
  displayName: string;
  volumeName: string | null;
  mountPoint: string | null;
  /** Free bytes when mounted and known; null = unknown. */
  freeSpace: number | null;
  apfsContainer: ApfsContainer | null;
}

export interface Disk {
  id: string;
  deviceNode: string;
  size: number;
  mediaName: string | null;
  scheme: PartitionScheme;
  bus: string | null;
  location: Location;
  isVirtual: boolean;
  removable: boolean;
  ejectable: boolean;
  blockSize: number | null;
  partitions: Partition[];
  protection: Protection;
}

export interface Inventory {
  disks: Disk[];
  unattachedContainers: ApfsContainer[];
}
