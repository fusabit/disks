/* Fusabit Disks: Windows stand-in for <sys/mount.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <sys/types.h>
#define MNT_NOWAIT 2
#define MNT_WAIT 1
#define MNT_RDONLY 1
#define MFSNAMELEN 16
#define MNAMELEN 1024
struct statfs { unsigned long f_flags; char f_fstypename[MFSNAMELEN]; char f_mntonname[MNAMELEN]; char f_mntfromname[MNAMELEN]; long f_bsize; long long f_blocks; long long f_bfree; };
/* Windows mounts no HFS+: nothing is ever reported mounted. */
static inline int getmntinfo(struct statfs **m, int f) { (void)f; *m = 0; return 0; }
static inline int statfs(const char *p, struct statfs *s) { (void)p; (void)s; return -1; }
static inline int unmount(const char *p, int f) { (void)p; (void)f; return -1; }
