/*
 * Fusabit Disks: the device layer shared by every file-system tool we
 * bundle on Windows (HFS+: newfs_hfs, fsck_hfs; ext2/3/4: e2fsprogs).
 * Force-included into every source file by
 * scripts/windows/build-fs-tools.ps1, through each tool family's own
 * header (hfs/fusabit-win.h, e2fs/fusabit-e2fs.h).
 *
 * A tool is given one partition as
 *
 *     <path>@<offset>+<length>
 *
 * where <path> is \\.\PhysicalDriveN (or, for tests, a regular file) and
 * <offset>/<length> are the partition's start and size in bytes. Every
 * read and write is checked to lie inside [0, length) of that range, so a
 * tool can never touch anything outside its partition. Any other path is
 * opened as an ordinary file.
 *
 * Speed. Disks are opened unbuffered (Windows' cache would hide writes
 * from the next tool), so each small write used to be one synchronous
 * device request: a USB stick did about 90 KB/s. Now every range has a
 * cache of 1 MiB blocks: every write is held there (reads see it) until
 * the tool closes the device or exits. Then it is written in disk order,
 * one write per 4 MiB piece of the disk, from the first to the last dirty
 * 4 KiB page in it (what the cache doesn't hold in between is read first
 * and written back unchanged), the partition's first piece (superblock,
 * boot sector) last; then the device's own cache is flushed once
 * (FlushFileBuffers), all before the tool's exit code is reported. On a
 * USB stick every separate write costs a second or more, however small:
 * resize2fs wrote twice per new block group, a sync in between.
 *
 * The cache holds at most 256 MiB. A tool that writes more has it written
 * out whenever it is full and, from then on, at every fsync ("spills" in
 * the statistics). A tool's fsync therefore promises nothing until the
 * tool ends: a tool that is cut off may have written nothing, or part of
 * it. A write or flush that fails, at any point, ends the tool with exit
 * code 8 and a message on stderr, never silently, so nothing is reported
 * done before it is on the disk.
 *
 * FUSABIT_IO_STATS=1 prints one line on stderr at exit:
 *   fusabit-io: writes=N write_bytes=N write_s=S sizes=<4K:N,<64K:N,
 *   <256K:N,<1M:N,>=1M:N largest=N reads=N read_bytes=N read_s=S
 *   syncs=N flushes=N flush_s=S total_s=S spills=N [failed=1]
 * (device requests, their sizes and time; syncs are the tool's fsync
 * calls, flushes the device cache flushes). disk-io sets it for every
 * bundled tool and writes the line to the helper's log.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#ifndef FUSABIT_DEV_H
#define FUSABIT_DEV_H

#include <sys/types.h>
#include <sys/stat.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <io.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>

#ifndef S_IFBLK
#define S_IFBLK 0x6000
#endif
#ifndef S_ISBLK
#define S_ISBLK(m) (((m) & S_IFMT) == S_IFBLK)
#endif

/* Linux block-device size requests, answered for our device paths. */
#define BLKGETSIZE   0x1260
#define BLKGETSIZE64 0x80081272
#define BLKSSZGET    0x1268
#define BLKPBSZGET   0x127B
#define BLKFLSBUF    0x1261
#define BLKROGET     0x125E

int fus_open(const char *path, int flags, ...);
int fus_close(int fd);
int fus_read(int fd, void *buf, unsigned int n);
int fus_write(int fd, const void *buf, unsigned int n);
ssize_t fus_pread(int fd, void *buf, size_t n, off_t at);
ssize_t fus_pwrite(int fd, const void *buf, size_t n, off_t at);
off_t fus_lseek(int fd, off_t at, int whence);
int fus_fstat(int fd, struct stat *st);
int fus_stat(const char *path, struct stat *st);
int fus_ioctl(int fd, unsigned long request, ...);
int fus_fsync(int fd);
int fus_dup(int fd);
/* 1 for a descriptor of one of our device ranges. */
int fus_is_device(int fd);

#ifndef FUSABIT_DEV_IMPL
#define open fus_open
#define close fus_close
#define read fus_read
#define write fus_write
#define pread fus_pread
#define pwrite fus_pwrite
#define lseek fus_lseek
#define fstat fus_fstat
/* Function-like, so that `struct stat` keeps its name. */
#define stat(path, st) fus_stat(path, st)
#define ioctl fus_ioctl
#define fsync fus_fsync
#define dup fus_dup
#endif

#endif
