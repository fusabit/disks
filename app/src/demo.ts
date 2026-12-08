import type { ApfsVolume, Inventory, Partition } from "./types";

/**
 * Sample data shown only when the UI is opened in a plain browser
 * (e.g. `npm run dev`) instead of inside the Tauri app. Clearly labelled
 * in the UI; never mixed with real data. The `fs` and `displayName` values
 * are what fusabit-core would produce for these inputs.
 */

type P = Omit<Partition, "offset" | "freeSpace" | "apfsContainer" | "mountPoint" | "volumeName" | "resizeLimits" | "hasFiles" | "detailsNeedAdmin"> &
  Partial<Pick<Partition, "offset" | "freeSpace" | "apfsContainer" | "mountPoint" | "volumeName" | "resizeLimits" | "hasFiles" | "detailsNeedAdmin">>;

function part(p: P): Partition {
  return { offset: null, freeSpace: null, apfsContainer: null, mountPoint: null, volumeName: null, resizeLimits: null, hasFiles: null, detailsNeedAdmin: false, ...p };
}

function vol(id: string, name: string, mountPoint: string | null, used: number, osInternal = false): ApfsVolume {
  return { id, name, mountPoint, capacityInUse: used, osInternal };
}

const APFS = { key: "apfs", label: "APFS", mountable: true } as const;

export const demoInventory: Inventory = {
  disks: [
    {
      id: "disk4",
      deviceNode: "/dev/disk4",
      size: 1_000_204_886_016,
      mediaName: "Example External SSD",
      scheme: { kind: "gpt" },
      bus: "USB",
      location: "external",
      isVirtual: false,
      imagePath: null,
      removable: false,
      ejectable: true,
      blockSize: 512,
      protection: { isProtected: false, reasons: [] },
      partitions: [
        part({ id: "disk4s1", size: 209_715_200, typeName: "EFI", filesystem: "MS-DOS FAT32", fs: { key: "efi", label: "EFI System", mountable: true }, displayName: "EFI", volumeName: "EFI" }),
        part({ id: "disk4s2", size: 500_000_000_000, typeName: "Microsoft Basic Data", filesystem: "ExFAT", fs: { key: "exfat", label: "exFAT", mountable: true }, displayName: "BACKUP", volumeName: "BACKUP", mountPoint: "/Volumes/BACKUP", freeSpace: 312_000_000_000 }),
        part({ id: "disk4s3", size: 300_000_000_000, typeName: "Linux Filesystem", filesystem: null, fs: { key: "unknown", label: "Unknown", mountable: false }, displayName: "No name" }),
      ],
    },
    {
      id: "disk0",
      deviceNode: "/dev/disk0",
      size: 500_277_792_768,
      mediaName: "APPLE SSD AP0512Z",
      scheme: { kind: "gpt" },
      bus: "Apple Fabric",
      location: "internal",
      isVirtual: false,
      imagePath: null,
      removable: false,
      ejectable: false,
      blockSize: 4096,
      protection: {
        isProtected: true,
        reasons: [{ kind: "bootDisk" }, { kind: "internal" }, { kind: "systemVolumeMounted", mountPoint: "/System/Volumes/Data" }],
      },
      partitions: [
        part({
          id: "disk0s1", size: 524_288_000, typeName: "Apple_APFS_ISC", filesystem: "APFS", fs: APFS, displayName: "iSCPreboot",
          apfsContainer: { id: "disk1", size: 524_288_000, physicalStores: ["disk0s1"], volumes: [
            vol("disk1s1", "iSCPreboot", "/System/Volumes/iSCPreboot", 6_201_344, true),
            vol("disk1s2", "xART", "/System/Volumes/xarts", 6_000_000, true),
          ] },
        }),
        part({
          id: "disk0s2", size: 494_384_795_648, typeName: "Apple_APFS", filesystem: "APFS", fs: APFS, displayName: "Macintosh HD",
          apfsContainer: { id: "disk3", size: 494_384_795_648, physicalStores: ["disk0s2"], volumes: [
            vol("disk3s1", "Macintosh HD", "/", 12_000_000_000),
            vol("disk3s5", "Data", "/System/Volumes/Data", 150_000_000_000),
            vol("disk3s2", "Preboot", "/System/Volumes/Preboot", 7_000_000_000, true),
            vol("disk3s6", "VM", "/System/Volumes/VM", 1_000_000_000, true),
          ] },
        }),
        part({
          id: "disk0s3", size: 5_368_709_120, typeName: "Apple_APFS_Recovery", filesystem: "APFS", fs: { key: "recovery", label: "Recovery", mountable: true }, displayName: "Recovery",
          apfsContainer: { id: "disk2", size: 5_368_709_120, physicalStores: ["disk0s3"], volumes: [
            vol("disk2s1", "Recovery", null, 1_200_000_000, true),
          ] },
        }),
      ],
    },
  ],
  unattachedContainers: [],
  detailsPending: false,
};
