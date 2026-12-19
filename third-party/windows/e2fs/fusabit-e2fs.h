/*
 * Fusabit Disks: the Windows layer for e2fsprogs (mke2fs, e2fsck,
 * resize2fs, tune2fs, e2label), force-included into every source file by
 * scripts/windows/build-fs-tools.ps1 (at make time only, not while
 * configure probes the system).
 *
 * Device access is the shared layer in ../fusabit-dev.h: a tool is given
 * \\.\PhysicalDriveN@<start>+<length> and can read and write only those
 * bytes, its writes held until it closes the device. e2fsprogs uses its
 * POSIX I/O manager (unix_io.c, selected by our patch instead of
 * windows_io.c), whose open/pread/pwrite/fsync/ioctl calls land here.
 * This file adds the few POSIX pieces Windows lacks.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#ifndef FUSABIT_E2FS_H
#define FUSABIT_E2FS_H

#define FUSABIT 1

/* e2fsprogs' include/mingw/sys/stat.h is empty without this (config.h,
   which defines it too, comes after this file). */
#define HAVE_SYS_STAT_H 1
#define HAVE_SYS_TYPES_H 1
#define HAVE_UNISTD_H 1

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
#include "../fusabit-dev.h"

/* The 64-bit names e2fsprogs prefers: off_t is 64 bits already. */
#define open64 fus_open
#define lseek64 fus_lseek
#define pread64 fus_pread
#define pwrite64 fus_pwrite

#ifndef O_BINARY
#define O_BINARY 0x8000
#endif

#ifndef NAME_MAX
#define NAME_MAX 255
#endif

/* Signals e2fsck installs handlers for (progress on/off, Ctrl+C). */
#ifndef SIGUSR1
#define SIGUSR1 30
#define SIGUSR2 31
#endif
#ifndef SIGALRM
#define SIGALRM 14
#endif
#ifndef SA_RESTART
#define SA_RESTART 0x10000000
#define SA_SIGINFO 4
#endif
/* Only read by e2fsck's crash report (sigcatcher.c), never filled. */
typedef struct { int si_signo, si_code, si_errno; int si_pid; void *si_addr; } fus_siginfo_t;
#ifndef SI_USER
#define SI_USER 0
#endif
#ifndef SIGBUS
#define SIGBUS 10
#endif
#ifndef SIGCHLD
#define SIGCHLD 17
#endif
#define siginfo_t fus_siginfo_t
typedef unsigned long fus_sigset_t;
#define sigset_t fus_sigset_t
#ifndef SIG_BLOCK
#define SIG_BLOCK 0
#define SIG_UNBLOCK 1
#define SIG_SETMASK 2
#endif
#ifndef SIGCONT
#define SIGCONT 18
#endif
#ifndef SIGPIPE
#define SIGPIPE 13
#endif
struct sigaction {
    void (*sa_handler)(int);
    void (*sa_sigaction)(int, siginfo_t *, void *);
    int sa_flags;
    sigset_t sa_mask;
};
int sigaction(int sig, const struct sigaction *act, struct sigaction *old);
#define sigemptyset(set) (*(set) = 0, 0)
#define sigaddset(set, sig) (*(set) |= 1UL << (sig), 0)
/* No signal masks on Windows: nothing is blocked. */
#define sigprocmask(how, set, old) ((old) ? (*(sigset_t *)(old) = 0, 0) : 0)

long random(void);
void srandom(unsigned int seed);
unsigned int alarm(unsigned int seconds);
/* Only for the memory figures e2fsck -t and resize2fs -d print. */
void *sbrk(intptr_t increment);

#endif
