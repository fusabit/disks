/*
 * Fusabit Disks: what debugfs (test-only on Windows) needs beyond
 * fusabit-e2fs.c. e2fsprogs leaves mknod out of its Windows build.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#include "config.h"
#include "ext2fs/ext2fs.h"

errcode_t do_mknod_internal(ext2_filsys fs, ext2_ino_t cwd, const char *name,
                            unsigned int st_mode, unsigned int st_rdev)
{
    (void)fs; (void)cwd; (void)name; (void)st_mode; (void)st_rdev;
    return EXT2_ET_UNIMPLEMENTED;
}
