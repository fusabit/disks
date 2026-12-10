/* Fusabit Disks: Windows stand-in for <grp.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <sys/types.h>
struct group { char *gr_name; gid_t gr_gid; };
struct group *getgrnam(const char *);
