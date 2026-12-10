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
  /** Whether macOS can mount it (from core). */
  mountable: boolean;
}

export interface Partition {
  id: string;
  /** Byte offset on the disk, when known. */
  offset: number | null;
  size: number;
  /** Raw OS partition type; only shown as "Partition type (raw)". */
  typeName: string | null;
  filesystem: string | null;
  fs: FsKind;
  /** The partition's own name (volume label; APFS: its volume's), or
   *  "No name" for every file system (from core). */
  displayName: string;
  volumeName: string | null;
  mountPoint: string | null;
  /** Free bytes when mounted and known; null = unknown. */
  freeSpace: number | null;
  apfsContainer: ApfsContainer | null;
  /** OS resize limits (APFS, HFS+ on changeable disks). */
  resizeLimits: { min: number; max: number; smallest?: number; moveOnly?: boolean; clusterSize?: number; estimated?: boolean } | null;
  /** The mounted volume's allocation block size (FAT: cluster size). */
  fsBlockSize?: number;
  /** Only root can read it (a physical disk): file system, name and
   *  limits are estimated; the helper reads the real ones at Apply. */
  detailsNeedAdmin: boolean;
  /** Whether its file system holds files of its own (system folders such
   *  as .fseventsd don't count); null = unknown. */
  hasFiles: boolean | null;
  /** Why it must never be changed (Windows: what Windows needs); absent otherwise. */
  locked?: string;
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
  /** For an attached disk image: the image file. */
  imagePath: string | null;
  removable: boolean;
  ejectable: boolean;
  blockSize: number | null;
  partitions: Partition[];
  protection: Protection;
  /** Why its partition table must never be replaced (Windows); absent otherwise. */
  tableLocked?: string;
}

export interface Inventory {
  disks: Disk[];
  unattachedContainers: ApfsContainer[];
  /** Quick first scan: layout only, every disk locked until details arrive. */
  detailsPending: boolean;
}

// ---- operation queue (mirrors fusabit-core::ops) ----

export type TableScheme = "gpt" | "mbr";
export type NewFs = "apfs" | "exfat" | "fat32" | "fat16" | "hfsPlus" | "ntfs" | "ext4" | "ext3" | "ext2";

/** Partition sizes a file system takes (core's limits); max null: none. */
export interface FsLimits {
  fs: NewFs;
  min: number;
  max: number | null;
}

/** `offset` = where the target partition starts (Apply finds it by that). */
export type Operation =
  | { kind: "newPartitionTable"; disk: string; scheme: TableScheme }
  | {
      kind: "createPartition";
      disk: string;
      offset: number;
      size: number;
      fs: NewFs;
      name: string;
      /** A whole MiB inside the free space; absent: at its start. */
      start?: number;
    }
  | { kind: "deletePartition"; disk: string; partition: string; offset?: number | null }
  | { kind: "repair"; disk: string; partition: string | null; offset?: number | null }
  | { kind: "formatPartition"; disk: string; partition: string; offset?: number | null; fs: NewFs; name: string }
  | { kind: "renamePartition"; disk: string; partition: string; offset?: number | null; name: string }
  | {
      kind: "resizePartition";
      disk: string;
      partition: string;
      offset?: number | null;
      size: number;
      /** Move/Resize: the new start in bytes; absent keeps the start. */
      newStart?: number | null;
    };

export type RegionContent =
  | { kind: "existing"; partition: string }
  | { kind: "new"; step: number; fs: FsKind; name: string }
  | { kind: "free" };

export interface Region {
  offset: number;
  size: number;
  content: RegionContent;
}

export type SimScheme = "gpt" | "mbr" | "none" | "unsupported";

export interface DiskPreview {
  disk: string;
  scheme: SimScheme;
  newTable: TableScheme | null;
  regions: Region[];
  deleted: string[];
  repairs: string[];
  formats: { partition: string; fs: FsKind; name: string }[];
  /** Queued renames: the new name ("" = no name). */
  renames: { partition: string; name: string }[];
  resized: string[];
  resize: ResizeInfo[];
  /** Why no partition can be added, e.g. a full MBR. */
  newPartitionBlocked: string | null;
  offsetsKnown: boolean;
}

export interface ResizeInfo {
  partition: string;
  current: number;
  min: number;
  max: number;
  /** Set when the partition can't be resized. */
  reason: string | null;
  /** Where it starts now, the earliest start and latest end it may get
   *  (free space before and after it). */
  start: number;
  minStart: number;
  maxEnd: number;
  /** The start edge's range with the end kept (core's
   *  `start_edge_range`): earlier grows into free space before it, later
   *  shrinks it from the left. The map's left handle and the Move/Resize
   *  dialog use only these, so neither allows what the other refuses. */
  edgeMinStart: number;
  edgeMaxStart: number;
  /** Set when it can't be moved (minStart = start then). */
  moveReason: string | null;
  /** Set when its size can't change, only where it is (exFAT, FAT with
   *  clusters too small for the resizer): the Move dialog says why. */
  sizeReason: string | null;
  /** Its file system's smallest size (core's `smallest_size`; FAT its
   *  own): "FAT32: at least 269 MB". 0 when unknown. */
  floor: number;
  /** Limits estimated from what macOS reports without administrator
   *  rights (a physical disk): the helper reads the real ones at Apply and
   *  refuses the step, before writing, if they don't allow it. */
  estimated: boolean;
  /** Why the size item can do nothing now (the real cause, from core);
   *  null when something is possible. */
  unavailable: string | null;
  /** What its file system supports (core's `supported`): menus, map and
   *  details panel show only these. */
  supports: Supported;
  /** The size item to offer, if any (core's `size_action`): "Resize…",
   *  or "Move…" for exFAT (moves at its size) with free space next to it. */
  sizeAction: "resizeMove" | "resize" | "move" | null;
  /** Its menu item and dialog title from core ("Resize/Move…",
   *  "Resize/Move Partition"; "Resize…" for APFS, "Move…" for exFAT). */
  sizeLabel: string | null;
  sizeTitle: string | null;
}

/** What a partition's file system supports (core's `supported`). Unmount
 *  is offered whenever a partition is mounted. */
export interface Supported {
  format: boolean;
  rename: boolean;
  resize: boolean;
  move: boolean;
  mount: boolean;
  check: boolean;
}

/** Seconds, at the fastest and slowest likely speed. */
export interface Estimate {
  min: number;
  max: number;
}

export interface Step {
  disk: string;
  summary: string;
  commands: string[];
  estimate: Estimate;
}

export interface Plan {
  steps: Step[];
  previews: DiskPreview[];
  error: { step: number; message: string } | null;
  estimate: Estimate;
  /** The estimate in words, e.g. "about 2 to 9 minutes". */
  estimateText: string;
}

export type CheckStatus = "ok" | "problems" | "notChecked";

export interface CheckItem {
  /** "Partition table" or the partition's name. */
  name: string;
  partition: string | null;
  status: CheckStatus;
  message: string;
  command: string | null;
  output: string;
}

export interface CheckResult {
  items: CheckItem[];
  diskRepairable: boolean;
}

export interface NameCheck {
  error: string | null;
  /** The name as written: the default for an empty name; "" = no label. */
  effective: string;
}

export interface ApplyReport {
  dryRun: boolean;
  completed: number;
  commands: string[];
  error: string | null;
  needsAdmin: boolean;
  /** The administrator prompt was cancelled; nothing ran. */
  cancelled: boolean;
  /** Every change made, in order, also when a later step failed. Empty:
   *  nothing on the disk was changed. */
  changes: { step: number; summary: string; change: string }[];
  notes: string[];
  /** Partitions apps have files open on: the run stopped before writing. */
  inUse: { partition: string; name: string; apps: string[] }[];
  /** "Stop after this step": `completed` steps ran, the rest did not. */
  stopped: boolean;
  /** The disk disappeared during step `step`; `resumable`: it was a move
   *  whose progress is recorded. */
  disconnected: { step: number; disk: string; resumable: boolean } | null;
}

/** A move a disconnection interrupted, on a disk connected now. */
export interface PendingMove {
  disk: string;
  name: string;
  /** File-system label. */
  fs: string;
  from: number;
  to: number;
  len: number;
  size: number;
}

export interface AppInfo {
  version: string;
  build: string;
  dryRun: boolean;
  /** "macos", "windows" or "linux". */
  platform: string;
  /** No change of any kind is offered (the first Windows version only lists disks). */
  readOnly: boolean;
}

/** The queue after a change (core::queue). */
export interface Simplified {
  ops: Operation[];
  /** Earlier changes removed because they no longer have any effect. */
  removed: number;
  note: string | null;
}

/** Where a new partition can go in a free region (core's `NewPlacement`):
 *  a whole-MiB start from `minStart`, ending by `maxEnd`. */
export interface NewPlacement {
  minStart: number;
  maxEnd: number;
}
