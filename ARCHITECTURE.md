# Architecture

This document describes the macOS version of Fusabit Disks. Windows is in development (read-only disk listing so far; plan and rules in CLAUDE.md, "Windows"); Linux will follow. The core is shared.

## Overview

Fusabit Disks is a Tauri app: a TypeScript UI on top of a Rust backend. Every change is queued, previewed and only written to disk on **Apply**, by a separate privileged helper that re-validates everything on its own.

```
UI (app/src)  →  Tauri backend (app/src-tauri)  →  core (plan, verify)
                                                      ↓
                                     helper (admin rights, re-validates)
                                                      ↓
                                         disk-io (the only code that writes)
```

Design rules:

- **core never touches a disk.** All decisions live there, so they are fully unit-tested.
- **One path to the disk.** Every read and write of a device goes through `disk-io`.
- **The app has no admin rights.** It sends a structured plan (JSON); the helper builds every command itself and trusts nothing it receives.
- **Protected disks are refused** in core and again in the helper: internal, boot and system disks.

## Layout

```
crates/
  core/        rules, planning, queue, commands, partition tables, verification
  disk-io/     the only code that reads or writes devices
  platform/    what macOS reports: disks, mounts, open files, disk events
helper/        privileged helper that applies the queue
app/
  src/         UI (TypeScript)
  src-tauri/   Tauri backend, helper client, authorization
assets/        icon and logo
scripts/       build, bundling and disk-image test scripts
third-party/   patches and licences of the bundled tools
```

### crates/core

| File | Purpose |
|---|---|
| `safety.rs` | Protected-disk rules |
| `ops.rs` | Operations and their limits (minimum sizes, placement ranges) |
| `supported.rs` | Which operations each file system supports |
| `queue.rs` | Queue simplification (drops changes that no longer have any effect) |
| `commands.rs` | Turns an operation into exact tool commands |
| `table.rs` | GPT and MBR reader and writer |
| `verify.rs` | Compares each step's real result with the preview |
| `probe.rs`, `alloc.rs` | File-system detection and used-block maps (moves copy only used blocks) |
| `fs_kind.rs` | File-system names and colours |
| `estimate.rs`, `check.rs` | Time estimates and check-for-errors results |

### crates/disk-io

| File | Purpose |
|---|---|
| `lib.rs` | Final command check, `FUSABIT_IMAGES_ONLY` mode |
| `tool.rs` | Runs only the tools bundled in the app |
| `raw.rs` | Verified block copy for moves |
| `journal.rs` | Move progress record, so an interrupted move can resume |
| `probe.rs` | Direct reads of ext, NTFS and FAT metadata |

### crates/platform (macOS)

`assemble.rs` (diskutil data), `mounts.rs`, `in_use.rs` (apps holding open files), `mount_guard.rs` (blocks remounting during Apply), `disk_events.rs` (plug, unplug, mount events).

### helper

`protocol.rs` (request format), `files.rs` (strict request-file checks), `validate.rs` (independent re-validation), `execute.rs` (runs steps, stops at the first failure), `moves.rs` (resume or discard interrupted moves), `release.rs` (eject), `log.rs` (`/Library/Logs/Fusabit Disks/helper.log`).

## How an operation runs

1. The UI queues an operation. core checks it and computes the preview.
2. **Apply**: core plans the queue; the app asks for authorization (only when a physical disk is involved) and starts the helper.
3. The helper rescans the disk, re-validates the plan, blocks automatic mounting, then runs each step through `disk-io`.
4. After every step, the real result is compared with the preview. Any mismatch stops the run before the next write.
5. Volumes are remounted as before, and the app rescans.

## Bundled tools

e2fsprogs, ntfs-3g tools and fatresize (with libparted) are built from source for arm64 by `scripts/build-fs-tools.sh` and shipped inside the app bundle. Only `diskutil` and `hdiutil` are taken from macOS. No Homebrew or macFUSE is needed at runtime.

## Testing

- Unit tests sit next to each core module.
- `scripts/test-*.sh` run real operations on disk images only.
- `platform/tests/fixtures/` holds recorded `diskutil` output.
