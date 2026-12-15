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
 * write-back cache of 1 MiB blocks (64 MiB): writes only fill the cache,
 * reads are served from it, and dirty blocks reach the device as large,
 * sector-aligned writes (one per block, the gaps between dirty sectors
 * read once and written back unchanged) when a block is evicted, when the
 * tool calls fsync, and when the device is closed or the tool exits. The
 * device's own cache is flushed (FlushFileBuffers) at fsync, at close and
 * at exit. A write that fails at any of those points ends the tool with
 * exit code 8 and a message on stderr, never silently.
 *
 * FUSABIT_IO_STATS=1 prints the number of device requests and bytes, and
 * the time spent, on stderr at exit (for measurements only).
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
