/* Fusabit Disks: Windows stand-in for <pwd.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <sys/types.h>
struct passwd { char *pw_name; char *pw_dir; uid_t pw_uid; gid_t pw_gid; };
struct passwd *getpwnam(const char *);
struct passwd *getpwuid(uid_t);
