/*
 * Fusabit Disks: extra POSIX pieces for debugfs, a test-only tool on
 * Windows (scripts/windows/test-apply.ps1 puts files on ext partitions
 * and reads them back with it; never bundled). Force-included after
 * fusabit-e2fs.h, only when debugfs is built.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#ifndef FUSABIT_DEBUGFS_H
#define FUSABIT_DEBUGFS_H
#include <direct.h>
#include <io.h>

/* Owners and links mean nothing to the files the tests dump. */
#define chown(path, uid, gid) 0
#define fchown(fd, uid, gid) 0
#define lchown(path, uid, gid) 0
#define symlink(target, path) (errno = ENOSYS, -1)
#define readlink(path, buf, len) (errno = ENOSYS, -1)
#define mkdir(path, mode) _mkdir(path)
#define fchmod(fd, mode) 0
#define sigdelset(set, sig) (*(set) &= ~(1UL << (sig)), 0)
#endif
