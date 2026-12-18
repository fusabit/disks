# Security review: the reader service (`fusabit-reader.exe`)

Windows service `FusabitDisksReader` ("Fusabit Disks Partition Reader"),
installed by the per-machine setup. It tells the app (which runs without
administrator rights) which file system an unmounted partition holds.
Reviewed like the helper: what it trusts, what it can reach, what it can
change. Code: `reader/src/main.rs`, `reader/src/service.rs`,
`crates/core/src/reader.rs` (protocol, pure), `crates/disk-io/src/winprobe.rs`
(`read_partition_head`, its only device access), registration in
`app/src-tauri/windows/installer-hooks.nsh`, client in
`app/src-tauri/src/reader_client.rs`.

## What was checked

**It only reads**
- [x] Its only device access is `disk_io::winprobe::read_partition_head`:
  `\\.\PhysicalDriveN` opened with `GENERIC_READ` only (no write access
  on the handle, so a write through it fails), ioctls that need read
  access only (`IOCTL_DISK_GET_DRIVE_GEOMETRY_EX`,
  `IOCTL_DISK_GET_DRIVE_LAYOUT_EX`), one read of 4 KiB (whole sectors)
  at the partition's start. No other `CreateFile`, no volume handles,
  no locks, no dismounts.
- [x] It writes nothing anywhere: no log file, no registry, no event log,
  no temporary files. The only `WriteFile` is the answer on its own pipe.
- [x] Nothing outside the named partition is read: the start must equal
  an entry of the disk's own table read for that request (exact match,
  length > 0, so no unused MBR slot), and the read (`head_len`) must fit
  inside that entry and the disk.

**It accepts only the narrow request**
- [x] Request = one text line, at most 64 bytes:
  `fusabit-reader 1 <disk> <start>\n` (`core::reader::parse_request`).
  Exact words, ASCII only, decimal numbers without sign or leading
  zeros, disk ≤ 4095, start on a 512-byte sector and ≤ i64::MAX, nothing
  after the newline. Unit-tested with 20+ malformed inputs
  (`anything_but_the_exact_request_is_refused`), and a bad request never
  reaches the disk (`a_bad_request_never_reaches_the_disk`).
- [x] No paths, device names, commands or JSON from the client: the
  device path is built from the parsed number only.
- [x] Disk number and start are checked against its own fresh read of
  that disk's partition table, not against anything the app says.
- [x] Answer = only file system key, label (control characters removed,
  ≤ 255 characters), partition size, space in use, or a refusal reason.
  `deny_unknown_fields`; always under 2 KiB (tested with the longest
  label).

**Who can talk to it**
- [x] Pipe `\\.\pipe\FusabitDisks.Reader`, DACL
  `D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;0x120083;;;IU)`: network logons
  denied, interactive users get only read/write data, read attributes,
  read control and synchronize. Not `GENERIC_WRITE`, which includes
  `FILE_CREATE_PIPE_INSTANCE`: no user can add an instance of the pipe
  (unit test checks the mask). The app asks for exactly
  `core::reader::CLIENT_ACCESS` (0x100083), a subset of that (unit test).
- [x] `PIPE_REJECT_REMOTE_CLIENTS`: no remote clients even if the DACL
  allowed them.
- [x] `FILE_FLAG_FIRST_PIPE_INSTANCE` and one instance kept open for the
  service's whole life: if another process already holds the name, the
  service does not start; while it runs nobody else can serve that name.
- [x] The service never impersonates clients; the app connects with
  `SECURITY_IDENTIFICATION` so a fake server couldn't act as the user.
- [x] The app checks the pipe's server process id
  (`GetNamedPipeServerProcessId`) equals the process the service
  manager reports for `FusabitDisksReader` before sending anything.

**Denial of service**
- [x] One client at a time; a client must send its line within 2 s and
  take the answer within 2 s, else it is dropped. At most 65 bytes are
  ever read from a client. A local user can at worst keep it busy, which
  only leaves partitions shown as Unknown (the button still works).
- [x] The answer fits the pipe buffer, so writing never waits for a
  client that doesn't read.

**Rights**
- [x] LocalSystem, because no lesser built-in account (LocalService,
  NetworkService, a virtual service account) can open a raw disk, and
  granting one would need changing the disk device's ACL.
- [x] `sc sidtype … restricted`: write-restricted token; writes succeed
  only where its service SID or Everyone is granted write, on top of the
  read-only handles.
- [x] `sc privs … SeChangeNotifyPrivilege`: every other privilege
  (backup, restore, debug, take ownership, load driver, impersonate,
  TCB, …) removed from its process token.
- [x] Service DACL: interactive users may query and start it (the app
  starts it on demand); only administrators and SYSTEM can stop,
  reconfigure or delete it.
- [x] Installed in `%ProgramFiles%\Fusabit Disks` (per-machine setup),
  which only administrators can write: the binary a SYSTEM service runs
  can't be replaced by a user. (The helper, started through UAC, now
  lives there too, no longer in a user-writable folder.)
- [x] Binary path quoted in the registration (no unquoted-path issue).
- [x] Started at boot, restarted after a crash (5 s, then 60 s), removed
  by the uninstaller (stopped first; kept across an update).

**Trust in what it returns**
- [x] The app only uses an answer for the partition it asked about, with
  the same size, a file system core knows (never Unknown/Unallocated),
  never for a locked partition (`core::reader::apply_answer`, tested).
- [x] Nothing the service says can cause a write: every change still
  goes through the helper with UAC, which scans and reads everything
  again itself.

**Build**
- [x] Statically linked C runtime; imports only Windows' own DLLs
  (`build-windows.ps1` checks it); `--version` names the commit; run
  outside the service manager it does nothing and exits 1.

## Not covered / accepted
- Labels and file-system type of any partition (also those Windows locks)
  become visible to any interactive user; mounted volumes already show
  them, and BitLocker volumes show as Unknown (nothing is decrypted).
- APFS: the service reports only "APFS" (from the container's first
  block); the volume name and space in use need the container walked,
  which the service does not do. "Identify partition types" (the helper)
  reads them.
- Not code-signed yet (as the app and helper).
