/* Fusabit Disks: Windows stand-in for <mntent.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <stdio.h>
struct mntent { char *mnt_fsname; char *mnt_dir; char *mnt_type; char *mnt_opts; };
static inline FILE *setmntent(const char *f, const char *m) { (void)f; (void)m; return 0; }
static inline struct mntent *getmntent(FILE *f) { (void)f; return 0; }
static inline int endmntent(FILE *f) { (void)f; return 1; }
