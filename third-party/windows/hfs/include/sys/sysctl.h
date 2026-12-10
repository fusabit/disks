/* Fusabit Disks: Windows stand-in for <sys/sysctl.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <stddef.h>
static inline int sysctlbyname(const char *n, void *o, size_t *ol, void *ni, size_t nl) { (void)n; (void)o; (void)ol; (void)ni; (void)nl; return -1; }
static inline int sysctl(int *n, unsigned c, void *o, size_t *ol, void *ni, size_t nl) { (void)n; (void)c; (void)o; (void)ol; (void)ni; (void)nl; return -1; }
#define CTL_HW 6
#define HW_PHYSMEM 5
#define HW_MEMSIZE 24
