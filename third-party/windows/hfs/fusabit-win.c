/*
 * Fusabit Disks: what diskdev_cmds needs from POSIX on Windows. Device
 * access is ../fusabit-dev.c.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#define FUSABIT_WIN_IMPL
#include "fusabit-win.h"
#undef mkdir

#include <windows.h>
#include <winioctl.h>
#include <stdarg.h>
#include <direct.h>

uid_t getuid(void) { return 0; }
uid_t geteuid(void) { return 0; }
int fork(void) { errno = ENOSYS; return -1; }
int sync(void) { return 0; }
int getpagesize(void) { return 4096; }
long random(void) { return rand(); }
void srandom(unsigned int s) { srand(s); }
int fus_mkdir(const char *path, int mode) { (void)mode; return _mkdir(path); }

size_t strlcpy(char *d, const char *s, size_t cap)
{
    size_t n = strlen(s);
    if (cap) {
        size_t c = n >= cap ? cap - 1 : n;
        memcpy(d, s, c);
        d[c] = 0;
    }
    return n;
}

size_t strlcat(char *d, const char *s, size_t cap)
{
    size_t have = strnlen(d, cap);
    if (have == cap)
        return cap + strlen(s);
    return have + strlcpy(d + have, s, cap - have);
}

int fcntl(int fd, int cmd, ...)
{
    (void)cmd;
    if (fus_is_device(fd))
        return 0;
    return _get_osfhandle(fd) == -1 ? -1 : 0;
}

/* err.h */
static void vmsg(const char *fmt, va_list ap, int with_errno)
{
    int e = errno;
    fputs("fsck/newfs: ", stderr);
    if (fmt)
        vfprintf(stderr, fmt, ap);
    if (with_errno)
        fprintf(stderr, "%s%s", fmt ? ": " : "", strerror(e));
    fputc('\n', stderr);
}
void vwarn(const char *f, va_list ap) { vmsg(f, ap, 1); }
void vwarnx(const char *f, va_list ap) { vmsg(f, ap, 0); }
void verr(int code, const char *f, va_list ap) { vmsg(f, ap, 1); exit(code); }
void warn(const char *f, ...) { va_list ap; va_start(ap, f); vmsg(f, ap, 1); va_end(ap); }
void warnx(const char *f, ...) { va_list ap; va_start(ap, f); vmsg(f, ap, 0); va_end(ap); }
void err(int code, const char *f, ...) { va_list ap; va_start(ap, f); vmsg(f, ap, 1); va_end(ap); exit(code); }
void errx(int code, const char *f, ...) { va_list ap; va_start(ap, f); vmsg(f, ap, 0); va_end(ap); exit(code); }

/* pwd.h, grp.h: one user, root (the tools only read the numbers). */
#include <pwd.h>
#include <grp.h>
static struct passwd root_pw = { "root", ".", 0, 0 };
static struct group root_gr = { "wheel", 0 };
struct passwd *getpwnam(const char *n) { (void)n; return &root_pw; }
struct passwd *getpwuid(uid_t u) { (void)u; return &root_pw; }
struct group *getgrnam(const char *n) { (void)n; return &root_gr; }

/* uuid/uuid.h, from the system's random generator. */
#include <bcrypt.h>
#include <uuid/uuid.h>
void uuid_generate_random(uuid_t out)
{
    if (BCryptGenRandom(NULL, out, 16, BCRYPT_USE_SYSTEM_PREFERRED_RNG) != 0) {
        fputs("no random numbers from Windows\n", stderr);
        exit(1);
    }
    out[6] = (out[6] & 0x0F) | 0x40;
    out[8] = (out[8] & 0x3F) | 0x80;
}
void uuid_generate(uuid_t out) { uuid_generate_random(out); }
void uuid_clear(uuid_t u) { memset(u, 0, 16); }
int uuid_is_null(const uuid_t u) { for (int i = 0; i < 16; i++) if (u[i]) return 0; return 1; }
void uuid_unparse(const uuid_t u, char *out)
{
    sprintf(out, "%02X%02X%02X%02X-%02X%02X-%02X%02X-%02X%02X-%02X%02X%02X%02X%02X%02X",
            u[0], u[1], u[2], u[3], u[4], u[5], u[6], u[7], u[8], u[9], u[10], u[11], u[12], u[13], u[14], u[15]);
}

/* openssl/sha.h: SHA-1 from Windows (CNG). */
#include <openssl/sha.h>
int SHA1_Init(SHA_CTX *c)
{
    BCRYPT_ALG_HANDLE alg;
    BCRYPT_HASH_HANDLE h;
    if (BCryptOpenAlgorithmProvider(&alg, BCRYPT_SHA1_ALGORITHM, NULL, 0) != 0)
        return 0;
    if (BCryptCreateHash(alg, &h, NULL, 0, NULL, 0, 0) != 0) {
        BCryptCloseAlgorithmProvider(alg, 0);
        return 0;
    }
    c->alg = alg;
    c->hash = h;
    return 1;
}
int SHA1_Update(SHA_CTX *c, const void *data, size_t len)
{
    return BCryptHashData(c->hash, (PUCHAR)data, (ULONG)len, 0) == 0;
}
int SHA1_Final(unsigned char *md, SHA_CTX *c)
{
    int ok = BCryptFinishHash(c->hash, md, SHA_DIGEST_LENGTH, 0) == 0;
    BCryptDestroyHash(c->hash);
    BCryptCloseAlgorithmProvider(c->alg, 0);
    return ok;
}

/* sys/mman.h: anonymous memory only (fsck_hfs's cache). */
#include <sys/mman.h>
void *fus_mmap(void *a, size_t n, int prot, int flags, int fd, long long off)
{
    (void)a; (void)prot; (void)off;
    if (fd != -1 || !(flags & MAP_ANON)) { errno = ENODEV; return MAP_FAILED; }
    void *p = VirtualAlloc(NULL, n, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!p) { errno = ENOMEM; return MAP_FAILED; }
    return p;
}
int fus_munmap(void *a, size_t n) { (void)n; return VirtualFree(a, 0, MEM_RELEASE) ? 0 : -1; }

gid_t getegid(void) { return 0; }
gid_t getgid(void) { return 0; }
int getloadavg(double *l, int n) { (void)l; (void)n; return -1; }
char *strsep(char **sp, const char *delim)
{
    char *s = *sp;
    if (!s)
        return NULL;
    char *end = s + strcspn(s, delim);
    if (*end) {
        *end = 0;
        *sp = end + 1;
    } else {
        *sp = NULL;
    }
    return s;
}

/* Windows has no line buffering: unbuffered keeps the order of lines. */
void setlinebuf(FILE *f) { setvbuf(f, NULL, _IONBF, 0); }
