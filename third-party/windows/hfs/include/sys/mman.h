/* Fusabit Disks: Windows stand-in for <sys/mman.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <stddef.h>
#include <sys/types.h>
#define PROT_READ 1
#define PROT_WRITE 2
#define MAP_ANON 0x20
#define MAP_ANONYMOUS 0x20
#define MAP_PRIVATE 2
#define MAP_SHARED 1
#define MAP_FAILED ((void *)-1)
void *fus_mmap(void *a, size_t n, int prot, int flags, int fd, long long off);
int fus_munmap(void *a, size_t n);
#define mmap fus_mmap
#define munmap fus_munmap
