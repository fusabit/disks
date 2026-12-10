/*
 * Fusabit Disks: the Windows layer for Apple's diskdev_cmds. See
 * fusabit-win.h for what a device path is and what is guaranteed.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#define FUSABIT_WIN_IMPL
#include "fusabit-win.h"
#undef open
#undef close
#undef read
#undef write
#undef pread
#undef pwrite
#undef lseek
#undef fstat
#undef stat
#undef ioctl
#undef fsync
#undef dup
#undef mkdir

#include <windows.h>
#include <winioctl.h>
#include <stdarg.h>
#include <direct.h>

/* Our own descriptors start here, far above the C runtime's. */
#define FUS_FD_BASE 4000
#define FUS_MAX 8

struct fus_dev {
    HANDLE h;
    uint64_t base;    /* the partition's first byte on the disk or file */
    uint64_t length;  /* its size */
    uint64_t pos;     /* for read/write/lseek */
    uint32_t sector;  /* every I/O is in whole sectors of this size */
    int writable;
    int used;
};

static struct fus_dev devs[FUS_MAX];

static struct fus_dev *dev_of(int fd)
{
    if (fd < FUS_FD_BASE || fd >= FUS_FD_BASE + FUS_MAX)
        return NULL;
    struct fus_dev *d = &devs[fd - FUS_FD_BASE];
    return d->used ? d : NULL;
}

/* "<path>@<offset>+<length>": 1 and the parts, 0 for any other path. */
static int parse_spec(const char *spec, char *path, size_t cap, uint64_t *off, uint64_t *len)
{
    const char *at = strrchr(spec, '@');
    if (!at)
        return 0;
    const char *plus = strchr(at, '+');
    if (!plus || (size_t)(at - spec) >= cap || at == spec)
        return 0;
    char *end;
    errno = 0;
    unsigned long long o = strtoull(at + 1, &end, 10);
    if (end != plus || errno)
        return 0;
    unsigned long long l = strtoull(plus + 1, &end, 10);
    if (*end || errno || l == 0 || o + l < o)
        return 0;
    memcpy(path, spec, (size_t)(at - spec));
    path[at - spec] = 0;
    *off = o;
    *len = l;
    return 1;
}

static int set_errno_from_win(void)
{
    DWORD e = GetLastError();
    switch (e) {
    case ERROR_ACCESS_DENIED: errno = EACCES; break;
    case ERROR_SHARING_VIOLATION:
    case ERROR_LOCK_VIOLATION: errno = EBUSY; break;
    case ERROR_FILE_NOT_FOUND:
    case ERROR_PATH_NOT_FOUND: errno = ENOENT; break;
    case ERROR_WRITE_PROTECT: errno = EROFS; break;
    default: errno = EIO; break;
    }
    return -1;
}

int fus_open(const char *path, int flags, ...)
{
    int mode = 0;
    if (flags & O_CREAT) {
        va_list ap;
        va_start(ap, flags);
        mode = va_arg(ap, int);
        va_end(ap);
    }
    char file[1024];
    uint64_t off, len;
    if (!parse_spec(path, file, sizeof file, &off, &len))
        return _open(path, flags | O_BINARY, mode);

    int slot = -1;
    for (int i = 0; i < FUS_MAX; i++)
        if (!devs[i].used) { slot = i; break; }
    if (slot < 0) { errno = EMFILE; return -1; }

    int writable = (flags & O_ACCMODE) != O_RDONLY;
    int disk = strncmp(file, "\\\\.\\PhysicalDrive", 17) == 0;
    DWORD access = GENERIC_READ | (writable ? GENERIC_WRITE : 0);
    DWORD attrs = disk ? (FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH) : FILE_ATTRIBUTE_NORMAL;
    HANDLE h = CreateFileA(file, access, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL,
                           OPEN_EXISTING, attrs, NULL);
    if (h == INVALID_HANDLE_VALUE)
        return set_errno_from_win();

    uint32_t sector = 512;
    uint64_t total = 0;
    if (disk) {
        DISK_GEOMETRY_EX g;
        DWORD got;
        if (!DeviceIoControl(h, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, NULL, 0, &g, sizeof g, &got, NULL)) {
            set_errno_from_win();
            CloseHandle(h);
            return -1;
        }
        sector = g.Geometry.BytesPerSector;
        total = (uint64_t)g.DiskSize.QuadPart;
    } else {
        LARGE_INTEGER sz;
        if (!GetFileSizeEx(h, &sz)) {
            set_errno_from_win();
            CloseHandle(h);
            return -1;
        }
        total = (uint64_t)sz.QuadPart;
    }
    /* The range must be whole sectors and lie on the disk (or file). */
    if (sector < 512 || (sector & (sector - 1)) || off % sector || len % sector ||
        off + len > total) {
        CloseHandle(h);
        errno = EINVAL;
        return -1;
    }
    devs[slot] = (struct fus_dev){ h, off, len, 0, sector, writable, 1 };
    return FUS_FD_BASE + slot;
}

int fus_close(int fd)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return _close(fd);
    if (d->writable)
        FlushFileBuffers(d->h);
    CloseHandle(d->h);
    d->used = 0;
    return 0;
}

/* Whole-sector I/O at a sector-aligned offset inside the range. */
static int raw_io(struct fus_dev *d, void *buf, size_t n, uint64_t at, int writing)
{
    while (n > 0) {
        DWORD chunk = n > (1u << 24) ? (1u << 24) : (DWORD)n;
        OVERLAPPED ov = {0};
        uint64_t abs = d->base + at;
        ov.Offset = (DWORD)abs;
        ov.OffsetHigh = (DWORD)(abs >> 32);
        DWORD done = 0;
        BOOL ok = writing ? WriteFile(d->h, buf, chunk, &done, &ov)
                          : ReadFile(d->h, buf, chunk, &done, &ov);
        if (!ok)
            return set_errno_from_win();
        if (done != chunk) { errno = EIO; return -1; }
        buf = (char *)buf + chunk;
        at += chunk;
        n -= chunk;
    }
    return 0;
}

static ssize_t dev_io(struct fus_dev *d, void *buf, size_t n, uint64_t at, int writing)
{
    if (writing && !d->writable) { errno = EBADF; return -1; }
    if (n == 0)
        return 0;
    /* Never outside the partition. */
    if (at >= d->length || n > d->length - at) {
        if (!writing && at < d->length)
            n = (size_t)(d->length - at);  /* a short read at the end */
        else { errno = writing ? ENOSPC : 0; return writing ? -1 : 0; }
    }
    uint64_t s = d->sector;
    uint64_t first = at / s * s;
    uint64_t last = (at + n + s - 1) / s * s;
    size_t span = (size_t)(last - first);
    /* Aligned and in place: straight through (buffers of the tools are
     * malloc'd, which Windows accepts for unbuffered I/O on disks with
     * 512- and 4096-byte sectors only if aligned: always bounce). */
    char *bounce = _aligned_malloc(span, 4096);
    if (!bounce) { errno = ENOMEM; return -1; }
    int rc;
    if (!writing) {
        rc = raw_io(d, bounce, span, first, 0);
        if (rc == 0)
            memcpy(buf, bounce + (at - first), n);
    } else {
        rc = 0;
        if (first != at || last != at + n)
            rc = raw_io(d, bounce, span, first, 0);  /* merge partial sectors */
        if (rc == 0) {
            memcpy(bounce + (at - first), buf, n);
            rc = raw_io(d, bounce, span, first, 1);
        }
    }
    _aligned_free(bounce);
    return rc < 0 ? -1 : (ssize_t)n;
}

ssize_t fus_pread(int fd, void *buf, size_t n, off_t at)
{
    struct fus_dev *d = dev_of(fd);
    if (!d) {
        if (_lseeki64(fd, at, SEEK_SET) < 0)
            return -1;
        return _read(fd, buf, (unsigned)n);
    }
    if (at < 0) { errno = EINVAL; return -1; }
    return dev_io(d, buf, n, (uint64_t)at, 0);
}

ssize_t fus_pwrite(int fd, const void *buf, size_t n, off_t at)
{
    struct fus_dev *d = dev_of(fd);
    if (!d) {
        if (_lseeki64(fd, at, SEEK_SET) < 0)
            return -1;
        return _write(fd, buf, (unsigned)n);
    }
    if (at < 0) { errno = EINVAL; return -1; }
    return dev_io(d, (void *)buf, n, (uint64_t)at, 1);
}

int fus_read(int fd, void *buf, unsigned int n)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return _read(fd, buf, n);
    ssize_t r = dev_io(d, buf, n, d->pos, 0);
    if (r > 0)
        d->pos += (uint64_t)r;
    return (int)r;
}

int fus_write(int fd, const void *buf, unsigned int n)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return _write(fd, buf, n);
    ssize_t r = dev_io(d, (void *)buf, n, d->pos, 1);
    if (r > 0)
        d->pos += (uint64_t)r;
    return (int)r;
}

off_t fus_lseek(int fd, off_t at, int whence)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return _lseeki64(fd, at, whence);
    int64_t base = whence == SEEK_SET ? 0 : whence == SEEK_CUR ? (int64_t)d->pos : (int64_t)d->length;
    int64_t p = base + (int64_t)at;
    if (p < 0) { errno = EINVAL; return -1; }
    d->pos = (uint64_t)p;
    return (off_t)p;
}

int fus_fstat(int fd, struct stat *st)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return fstat(fd, st);
    memset(st, 0, sizeof *st);
    st->st_mode = S_IFBLK | 0600;
    st->st_size = (off_t)d->length;
    return 0;
}

/* A device path is a block device of the range's size (nothing is
 * opened); anything else is the real file. */
int fus_stat(const char *path, struct stat *st)
{
    char file[1024];
    uint64_t off, len;
    if (!parse_spec(path, file, sizeof file, &off, &len))
        return stat(path, st);
    memset(st, 0, sizeof *st);
    st->st_mode = S_IFBLK | 0600;
    st->st_size = (off_t)len;
    return 0;
}

int fus_ioctl(int fd, unsigned long request, ...)
{
    struct fus_dev *d = dev_of(fd);
    va_list ap;
    va_start(ap, request);
    void *arg = va_arg(ap, void *);
    va_end(ap);
    if (!d) { errno = ENOTTY; return -1; }
    switch (request) {
    case BLKGETSIZE64: *(uint64_t *)arg = d->length; return 0;
    case BLKGETSIZE: *(unsigned long *)arg = (unsigned long)(d->length / 512); return 0;
    case BLKSSZGET: *(int *)arg = (int)d->sector; return 0;
    default: errno = ENOTTY; return -1;
    }
}

/* A second descriptor for the same range, with its own position. */
int fus_dup(int fd)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return _dup(fd);
    for (int i = 0; i < FUS_MAX; i++) {
        if (devs[i].used)
            continue;
        HANDLE h;
        if (!DuplicateHandle(GetCurrentProcess(), d->h, GetCurrentProcess(), &h, 0, FALSE,
                             DUPLICATE_SAME_ACCESS))
            return set_errno_from_win();
        devs[i] = *d;
        devs[i].h = h;
        devs[i].pos = 0;
        return FUS_FD_BASE + i;
    }
    errno = EMFILE;
    return -1;
}

int fus_fsync(int fd)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return _commit(fd);
    return FlushFileBuffers(d->h) ? 0 : set_errno_from_win();
}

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
    if (dev_of(fd))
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
