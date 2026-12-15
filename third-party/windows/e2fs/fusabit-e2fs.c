/*
 * Fusabit Disks: what e2fsprogs needs from POSIX on Windows. Device
 * access is ../fusabit-dev.c.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#include "fusabit-e2fs.h"
#include <sys/resource.h>

int sigaction(int sig, const struct sigaction *act, struct sigaction *old)
{
    if (old)
        memset(old, 0, sizeof *old);
    /* Windows' CRT knows SIGINT and SIGTERM; the others are ignored. */
    if (act && (sig == SIGINT || sig == SIGTERM) && !(act->sa_flags & SA_SIGINFO))
        signal(sig, act->sa_handler);
    return 0;
}

long random(void) { return ((long)rand() << 15) ^ rand(); }
void srandom(unsigned int seed) { srand(seed); }
unsigned int alarm(unsigned int seconds) { (void)seconds; return 0; }

int getrusage(int who, struct rusage *r)
{
    (void)who;
    memset(r, 0, sizeof *r);
    return 0;
}

void *sbrk(intptr_t increment)
{
    static char base;
    (void)increment;
    return &base;
}

/* GNU argument order (lib/support/sort_r.h picks it for MinGW). */
struct sort_ctx {
    int (*cmp)(const void *, const void *, void *);
    void *arg;
};
static int sort_tramp(void *c, const void *a, const void *b)
{
    struct sort_ctx *s = c;
    return s->cmp(a, b, s->arg);
}
void qsort_r(void *base, size_t n, size_t size,
             int (*cmp)(const void *, const void *, void *), void *arg)
{
    struct sort_ctx s = { cmp, arg };
    qsort_s(base, n, size, sort_tramp, &s);
}

struct tm *gmtime_r(const time_t *t, struct tm *out)
{
    return gmtime_s(out, t) ? NULL : out;
}

struct tm *localtime_r(const time_t *t, struct tm *out)
{
    return localtime_s(out, t) ? NULL : out;
}

int gethostname(char *name, size_t len)
{
    if (len)
        strncpy(name, "localhost", len), name[len - 1] = 0;
    return 0;
}

/* e2fsck's log file can be piped through a compressor; not on Windows. */
int pipe(int fds[2]) { (void)fds; errno = ENOSYS; return -1; }
int fork(void) { errno = ENOSYS; return -1; }
int daemon(int nochdir, int noclose) { (void)nochdir; (void)noclose; errno = ENOSYS; return -1; }

/* No child processes are ever started (fork fails). */
int wait(int *status) { (void)status; errno = ECHILD; return -1; }
