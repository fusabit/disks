import type { Inventory } from "./types";

/**
 * Sample data shown only when the UI is opened in a plain browser
 * (e.g. `npm run dev`) instead of inside the Tauri app. Clearly labelled
 * in the UI; never mixed with real data.
 */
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
      removable: false,
      ejectable: true,
      blockSize: 512,
      protection: { isProtected: false, reasons: [] },
      partitions: [
        { id: "disk4s1", size: 209_715_200, typeName: "EFI", filesystem: "MS-DOS FAT32", volumeName: "EFI", mountPoint: null, freeSpace: null, apfsContainer: null },
        { id: "disk4s2", size: 500_000_000_000, typeName: "Microsoft Basic Data", filesystem: "ExFAT", volumeName: "BACKUP", mountPoint: "/Volumes/BACKUP", freeSpace: 312_000_000_000, apfsContainer: null },
        { id: "disk4s3", size: 300_000_000_000, typeName: "Linux Filesystem", filesystem: null, volumeName: null, mountPoint: null, freeSpace: null, apfsContainer: null },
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
      removable: false,
      ejectable: false,
      blockSize: 4096,
      protection: {
        isProtected: true,
        reasons: [{ kind: "bootDisk" }, { kind: "internal" }, { kind: "systemVolumeMounted", mountPoint: "/System/Volumes/Data" }],
      },
      partitions: [
        { id: "disk0s1", size: 524_288_000, typeName: "Apple_APFS_ISC", filesystem: "APFS", volumeName: null, mountPoint: null, freeSpace: null, apfsContainer: { id: "disk1", size: 524_288_000, physicalStores: ["disk0s1"], volumes: [{ id: "disk1s1", name: "iSCPreboot", mountPoint: "/System/Volumes/iSCPreboot", capacityInUse: 6_201_344, osInternal: true }] } },
        { id: "disk0s2", size: 494_384_795_648, typeName: "Apple_APFS", filesystem: "APFS", volumeName: null, mountPoint: null, freeSpace: null, apfsContainer: { id: "disk3", size: 494_384_795_648, physicalStores: ["disk0s2"], volumes: [
          { id: "disk3s1", name: "Macintosh HD", mountPoint: "/", capacityInUse: 12_000_000_000, osInternal: false },
          { id: "disk3s5", name: "Data", mountPoint: "/System/Volumes/Data", capacityInUse: 150_000_000_000, osInternal: false },
        ] } },
      ],
    },
  ],
  unattachedContainers: [],
};
