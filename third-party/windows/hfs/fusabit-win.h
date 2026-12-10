/*
 * Fusabit Disks: the Windows layer for Apple's diskdev_cmds (newfs_hfs,
 * fsck_hfs), force-included into every source file by
 * scripts/windows/build-fs-tools.ps1.
 *
 * Device access. The tools are given one partition as
 *
 *     <path>@<offset>+<length>
 *
 * where <path> is \\.\PhysicalDriveN (or, for tests, a regular file) and
 * <offset>/<length> are the partition's start and size in bytes. Every
 * read and write is checked to lie inside [0, length) of that range and is
 * done with whole sectors (unaligned pieces are read, merged and written
 * back), so a tool can never touch anything outside its partition. Any
 * other path is opened as an ordinary file.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#ifndef FUSABIT_WIN_H
#define FUSABIT_WIN_H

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
#include <time.h>
#include <signal.h>

#ifndef O_NDELAY
#define O_NDELAY 0
#endif
#ifndef O_EXLOCK
#define O_EXLOCK 0
#endif
#ifndef O_NONBLOCK
#define O_NONBLOCK 0
#endif
#ifndef S_IFBLK
#define S_IFBLK 0x6000
#endif
#ifndef S_ISBLK
#define S_ISBLK(m) (((m) & S_IFMT) == S_IFBLK)
#endif
#ifndef S_ISVTX
#define S_ISVTX 01000
#endif
#ifndef S_ISUID
#define S_ISUID 04000
#define S_ISGID 02000
#endif
#ifndef S_IFLNK
#define S_IFLNK 0xA000
#endif
#ifndef S_ISLNK
#define S_ISLNK(m) (((m) & S_IFMT) == S_IFLNK)
#endif
#ifndef SIGHUP
#define SIGHUP 1
#endif
#ifndef SIGQUIT
#define SIGQUIT 3
#endif
#ifndef SIGBUS
#define SIGBUS 10
#endif
#ifndef SIGINFO
#define SIGINFO 29
#endif

/* Linux block-device size requests, answered for our device paths. */
#define BLKGETSIZE   0x1260
#define BLKGETSIZE64 0x80081272
#define BLKSSZGET    0x1268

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

/* POSIX pieces Windows lacks. */
#ifndef F_GETFL
#define F_GETFL 3
#define F_SETFL 4
#define F_NOCACHE 48
#define F_FULLFSYNC 51
#endif
int fcntl(int fd, int cmd, ...);
#ifndef __P
#define __P(args) args
#endif
typedef unsigned char u_char;
typedef unsigned short u_short;
typedef unsigned int u_int;
typedef unsigned long u_long;
typedef uint8_t u_int8_t;
typedef uint16_t u_int16_t;
typedef uint32_t u_int32_t;
typedef uint64_t u_int64_t;
typedef unsigned int uid_t;
typedef unsigned int gid_t;
uid_t getuid(void);
uid_t geteuid(void);
int fork(void);
int sync(void);
char *fus_basename(const char *);
int getpagesize(void);
long random(void);
void srandom(unsigned int);
#define bzero(p, n) memset((p), 0, (n))
#define bcopy(s, d, n) memmove((d), (s), (n))
#define bcmp(a, b, n) memcmp((a), (b), (n))
#define index strchr
#define rindex strrchr
size_t strlcpy(char *, const char *, size_t);
size_t strlcat(char *, const char *, size_t);
int fus_mkdir(const char *path, int mode);
void setlinebuf(FILE *f);
gid_t getegid(void);
gid_t getgid(void);
char *strsep(char **s, const char *delim);
int getloadavg(double *l, int n);
/* Page alignment only mattered for unbuffered I/O, which the device
 * layer does with its own aligned buffers. */
#define valloc malloc
#include <sys/param.h>
#ifndef MIN
#define MIN(a, b) (((a) < (b)) ? (a) : (b))
#endif
#ifndef MAX
#define MAX(a, b) (((a) > (b)) ? (a) : (b))
#endif
#define mkdir fus_mkdir

#endif
