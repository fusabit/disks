/*
 * Fusabit Disks: the device layer for the bundled Windows tools. See
 * fusabit-dev.h for what a device path is, what is guaranteed, and how
 * the write-back cache works.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#define FUSABIT_DEV_IMPL
#include "fusabit-dev.h"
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

#include <windows.h>
#include <winioctl.h>
#include <stdarg.h>

/* Our own descriptors start here, far above the C runtime's. */
#define FUS_FD_BASE 4000
#define FUS_MAX 16
#define FUS_RANGES 8

/* Cache geometry: 1 MiB blocks, 64 of them per range. */
#define BLOCK_SHIFT 20
#define BLOCK ((uint64_t)1 << BLOCK_SHIFT)
#define CACHE_BLOCKS 64
/* Reads fetch at least this much (aligned), so small sequential reads
 * don't become one device request each. */
#define READ_AHEAD ((uint64_t)64 << 10)
/* Written spans start and end on this boundary (inside the range). */
#define ALIGN 4096
/* Exit code when data could not be written (fsck's "operational error"). */
#define EXIT_IO 8

struct cblock {
    uint64_t index;    /* block number within the range */
    uint64_t stamp;    /* last use, for eviction */
    char *data;        /* BLOCK bytes, 4096-aligned */
    uint8_t *valid;    /* per sector: data holds the device's (or newer) bytes */
    uint8_t *dirty;    /* per sector: newer than the device */
    int ndirty;
    int used;
};

/* One partition range, shared by every descriptor open on it. */
struct range {
    char spec[1100];
    HANDLE h;
    uint64_t base;    /* the partition's first byte on the disk or file */
    uint64_t length;  /* its size */
    uint32_t sector;  /* every device request is in whole sectors */
    int writable;
    int refs;
    uint64_t clock;
    struct cblock blocks[CACHE_BLOCKS];
};

struct fus_dev {
    struct range *r;
    uint64_t pos;  /* for read/write/lseek */
    int writable;
    int used;
};

static struct fus_dev devs[FUS_MAX];
static struct range *ranges[FUS_RANGES];
static int exit_hook;

/* Write sizes, by bucket: < 4 KiB, < 64 KiB, < 256 KiB, < 1 MiB, >= 1 MiB. */
#define SIZE_BUCKETS 5
static const char *const bucket_names[SIZE_BUCKETS] = { "<4K", "<64K", "<256K", "<1M", ">=1M" };

static struct {
    uint64_t reads, read_bytes, writes, write_bytes;
    uint64_t sizes[SIZE_BUCKETS], largest;
    uint64_t syncs;    /* fsync and BLKFLSBUF calls from the tool */
    uint64_t flushes;  /* device cache flushes (FlushFileBuffers) */
    LONGLONG read_t, write_t, flush_t;  /* time in each, in counter ticks */
    LARGE_INTEGER t0;
} stats;

static LONGLONG ticks(void)
{
    LARGE_INTEGER t;
    QueryPerformanceCounter(&t);
    return t.QuadPart;
}

static void count_write(uint64_t n)
{
    int b = n < 4096 ? 0 : n < (64u << 10) ? 1 : n < (256u << 10) ? 2 : n < (1u << 20) ? 3 : 4;
    stats.sizes[b]++;
    if (n > stats.largest)
        stats.largest = n;
}

static struct fus_dev *dev_of(int fd)
{
    if (fd < FUS_FD_BASE || fd >= FUS_FD_BASE + FUS_MAX)
        return NULL;
    struct fus_dev *d = &devs[fd - FUS_FD_BASE];
    return d->used ? d : NULL;
}

int fus_is_device(int fd) { return dev_of(fd) != NULL; }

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
    case ERROR_DISK_FULL:
    case ERROR_HANDLE_DISK_FULL: errno = ENOSPC; break;
    default: errno = EIO; break;
    }
    return -1;
}

/* ---- device requests: whole sectors, sector-aligned, inside the range ---- */

static int raw_io(struct range *r, void *buf, uint64_t n, uint64_t at, int writing)
{
    if (at % r->sector || n % r->sector || at > r->length || n > r->length - at) {
        errno = EINVAL;  /* never outside the partition */
        return -1;
    }
    while (n > 0) {
        DWORD chunk = n > (1u << 24) ? (1u << 24) : (DWORD)n;
        OVERLAPPED ov = {0};
        uint64_t abs = r->base + at;
        ov.Offset = (DWORD)abs;
        ov.OffsetHigh = (DWORD)(abs >> 32);
        DWORD done = 0;
        LONGLONG t = ticks();
        BOOL ok = writing ? WriteFile(r->h, buf, chunk, &done, &ov)
                          : ReadFile(r->h, buf, chunk, &done, &ov);
        t = ticks() - t;
        if (writing) stats.write_t += t; else stats.read_t += t;
        if (!ok)
            return set_errno_from_win();
        if (done != chunk) { errno = EIO; return -1; }
        if (writing) { stats.writes++; stats.write_bytes += chunk; count_write(chunk); }
        else { stats.reads++; stats.read_bytes += chunk; }
        buf = (char *)buf + chunk;
        at += chunk;
        n -= chunk;
    }
    return 0;
}

/* ---- the cache ---- */

static uint64_t block_len(struct range *r, uint64_t index)
{
    uint64_t start = index << BLOCK_SHIFT;
    uint64_t left = r->length - start;
    return left < BLOCK ? left : BLOCK;
}

/* Writes a block's dirty sectors with one request: the span from the
 * first to the last dirty sector, gaps that are not valid read first. */
static int write_back(struct range *r, struct cblock *b)
{
    if (!b->ndirty)
        return 0;
    uint32_t s = r->sector;
    uint32_t count = (uint32_t)(block_len(r, b->index) / s);
    uint32_t first = 0, last = count;
    while (first < count && !b->dirty[first]) first++;
    while (last > first && !b->dirty[last - 1]) last--;
    /* Whole 4 KiB pages (flash writes pages; a smaller write makes the
     * device read, merge and rewrite one), within the block. */
    uint32_t page = s >= ALIGN ? 1 : (uint32_t)(ALIGN / s);
    first = first / page * page;
    last = (last + page - 1) / page * page;
    if (last > count) last = count;
    uint64_t at = (b->index << BLOCK_SHIFT);
    /* Sectors in the span that hold nothing yet (gaps between dirty ones,
     * the page edges) are read from the device first: each run of them
     * once, or, with many runs, the span from the first to the last of
     * them in one request (valid sectors in it are left as they are). */
    int runs = 0;
    uint32_t hi = first;
    for (uint32_t i = first; i < last; i++)
        if (!b->valid[i]) {
            if (i == first || b->valid[i - 1]) runs++;
            hi = i + 1;
        }
    for (uint32_t i = first; i < last; i++) {
        if (b->valid[i])
            continue;
        uint32_t j = i;
        if (runs > 4)
            j = hi;  /* one read for all of them */
        else
            while (j < last && !b->valid[j]) j++;
        uint64_t n = (uint64_t)(j - i) * s;
        char *tmp = _aligned_malloc((size_t)n, 4096);
        if (!tmp) { errno = ENOMEM; return -1; }
        if (raw_io(r, tmp, n, at + (uint64_t)i * s, 0) < 0) {
            _aligned_free(tmp);
            return -1;
        }
        /* Only sectors that hold nothing: never over valid or dirty ones. */
        for (uint32_t k = i; k < j; k++)
            if (!b->valid[k]) {
                memcpy(b->data + (size_t)k * s, tmp + (size_t)(k - i) * s, s);
                b->valid[k] = 1;
            }
        _aligned_free(tmp);
        i = j;
    }
    if (raw_io(r, b->data + (size_t)first * s, (uint64_t)(last - first) * s,
               at + (uint64_t)first * s, 1) < 0)
        return -1;
    memset(b->dirty + first, 0, last - first);
    b->ndirty = 0;
    return 0;
}

static int cmp_blocks(const void *a, const void *b)
{
    const struct cblock *x = *(struct cblock *const *)a, *y = *(struct cblock *const *)b;
    return x->index < y->index ? -1 : x->index > y->index;
}

/* Every dirty block to the device, in disk order; then, with `hard`,
 * the device's own cache. Only closing the device and exit are hard:
 * a tool's fsync writes the cache out (in disk order, so the device gets
 * everything before the sync point first) but does not make the device
 * commit its own cache each time. resize2fs syncs after every new block
 * group (about 100 for 1 GB of ext2), and each FlushFileBuffers on a USB
 * stick took seconds. */
static int flush_range(struct range *r, int hard)
{
    struct cblock *order[CACHE_BLOCKS];
    int n = 0;
    for (int i = 0; i < CACHE_BLOCKS; i++)
        if (r->blocks[i].used && r->blocks[i].ndirty)
            order[n++] = &r->blocks[i];
    qsort(order, n, sizeof order[0], cmp_blocks);
    for (int i = 0; i < n; i++)
        if (write_back(r, order[i]) < 0)
            return -1;
    if (hard && r->writable) {
        stats.flushes++;
        LONGLONG t = ticks();
        BOOL ok = FlushFileBuffers(r->h);
        stats.flush_t += ticks() - t;
        if (!ok)
            return set_errno_from_win();
    }
    return 0;
}

/* fsync, BLKFLSBUF: the cache to the device, not the device's cache. */
static int sync_range(struct range *r)
{
    stats.syncs++;
    return flush_range(r, 0);
}

static struct cblock *get_block(struct range *r, uint64_t index)
{
    struct cblock *free_b = NULL, *old = NULL;
    for (int i = 0; i < CACHE_BLOCKS; i++) {
        struct cblock *b = &r->blocks[i];
        if (b->used && b->index == index) {
            b->stamp = ++r->clock;
            return b;
        }
        if (!b->used) {
            if (!free_b) free_b = b;
        } else if (!old || b->stamp < old->stamp) {
            old = b;
        }
    }
    struct cblock *b = free_b;
    if (!b) {
        /* Evict the least recently used block, and with it every other
         * dirty block, in disk order: the device sees long runs. */
        if (old->ndirty && flush_range(r, 0) < 0)
            return NULL;
        b = old;
    }
    if (!b->data) {
        uint32_t per = (uint32_t)(BLOCK / r->sector);
        b->data = _aligned_malloc((size_t)BLOCK, 4096);
        b->valid = calloc(per, 1);
        b->dirty = calloc(per, 1);
        if (!b->data || !b->valid || !b->dirty) { errno = ENOMEM; return NULL; }
    } else {
        memset(b->valid, 0, (size_t)(BLOCK / r->sector));
    }
    b->index = index;
    b->ndirty = 0;
    b->used = 1;
    b->stamp = ++r->clock;
    return b;
}

/* Makes sectors [a, e) of block b valid: one device request for the span
 * of those that are not (widened to READ_AHEAD), never over dirty ones. */
static int fill(struct range *r, struct cblock *b, uint32_t a, uint32_t e)
{
    uint32_t s = r->sector;
    while (a < e && b->valid[a]) a++;
    while (e > a && b->valid[e - 1]) e--;
    if (a >= e)
        return 0;
    uint32_t count = (uint32_t)(block_len(r, b->index) / s);
    uint32_t ra = (uint32_t)(READ_AHEAD / s);
    uint32_t wa = a / ra * ra;
    uint32_t we = (e + ra - 1) / ra * ra;
    if (we > count) we = count;
    /* Widen only over sectors that are not valid yet. */
    while (wa < a && b->valid[wa]) wa++;
    while (we > e && b->valid[we - 1]) we--;
    uint64_t at = (b->index << BLOCK_SHIFT) + (uint64_t)wa * s;
    uint64_t n = (uint64_t)(we - wa) * s;
    char *tmp = _aligned_malloc((size_t)n, 4096);
    if (!tmp) { errno = ENOMEM; return -1; }
    if (raw_io(r, tmp, n, at, 0) < 0) { _aligned_free(tmp); return -1; }
    for (uint32_t i = wa; i < we; i++)
        if (!b->valid[i]) {
            memcpy(b->data + (size_t)i * s, tmp + (size_t)(i - wa) * s, s);
            b->valid[i] = 1;
        }
    _aligned_free(tmp);
    return 0;
}

static ssize_t dev_io(struct fus_dev *d, void *buf, size_t n, uint64_t at, int writing)
{
    struct range *r = d->r;
    if (writing && !d->writable) { errno = EBADF; return -1; }
    if (n == 0)
        return 0;
    /* Never outside the partition. */
    if (at >= r->length || n > r->length - at) {
        if (!writing && at < r->length)
            n = (size_t)(r->length - at);  /* a short read at the end */
        else if (writing) { errno = ENOSPC; return -1; }
        else return 0;
    }
    uint32_t s = r->sector;
    size_t done = 0;
    while (done < n) {
        uint64_t pos = at + done;
        uint64_t index = pos >> BLOCK_SHIFT;
        uint64_t in = pos - (index << BLOCK_SHIFT);
        uint64_t take = block_len(r, index) - in;
        if (take > n - done) take = n - done;
        struct cblock *b = get_block(r, index);
        if (!b)
            return -1;
        uint32_t a = (uint32_t)(in / s), e = (uint32_t)((in + take + s - 1) / s);
        if (!writing) {
            if (fill(r, b, a, e) < 0)
                return -1;
            memcpy((char *)buf + done, b->data + in, (size_t)take);
        } else {
            /* Partly covered sectors at either edge are read first. */
            if (in % s && fill(r, b, a, a + 1) < 0)
                return -1;
            if ((in + take) % s && fill(r, b, e - 1, e) < 0)
                return -1;
            memcpy(b->data + in, (const char *)buf + done, (size_t)take);
            for (uint32_t i = a; i < e; i++) {
                b->valid[i] = 1;
                if (!b->dirty[i]) { b->dirty[i] = 1; b->ndirty++; }
            }
        }
        done += (size_t)take;
    }
    return (ssize_t)n;
}

/* ---- exit: nothing written stays in the cache ---- */

static void at_exit(void)
{
    int failed = 0;
    for (int i = 0; i < FUS_RANGES; i++) {
        struct range *r = ranges[i];
        if (r && r->writable && flush_range(r, 1) < 0) {
            fprintf(stderr, "fusabit: could not write to the partition at byte %llu: %s\n",
                    (unsigned long long)r->base, strerror(errno));
            failed = 1;
        }
    }
    if (getenv("FUSABIT_IO_STATS")) {
        LARGE_INTEGER f;
        QueryPerformanceFrequency(&f);
        double hz = (double)f.QuadPart;
        char sizes[160];
        int n = 0;
        for (int i = 0; i < SIZE_BUCKETS; i++)
            n += snprintf(sizes + n, sizeof sizes - (size_t)n, "%s%s:%llu", i ? "," : "",
                          bucket_names[i], (unsigned long long)stats.sizes[i]);
        /* One line, key=value, read by disk-io (helper log) and the test
         * scripts. */
        fprintf(stderr,
                "fusabit-io: writes=%llu write_bytes=%llu write_s=%.3f sizes=%s largest=%llu "
                "reads=%llu read_bytes=%llu read_s=%.3f syncs=%llu flushes=%llu flush_s=%.3f "
                "total_s=%.3f%s\n",
                (unsigned long long)stats.writes, (unsigned long long)stats.write_bytes,
                (double)stats.write_t / hz, sizes, (unsigned long long)stats.largest,
                (unsigned long long)stats.reads, (unsigned long long)stats.read_bytes,
                (double)stats.read_t / hz, (unsigned long long)stats.syncs,
                (unsigned long long)stats.flushes, (double)stats.flush_t / hz,
                (double)(ticks() - stats.t0.QuadPart) / hz, failed ? " failed=1" : "");
    }
    fflush(stderr);
    if (failed)
        _exit(EXIT_IO);
}

/* ---- the POSIX calls ---- */

static HANDLE open_handle(const char *file, int writable, int disk)
{
    DWORD access = GENERIC_READ | (writable ? GENERIC_WRITE : 0);
    DWORD attrs = FILE_ATTRIBUTE_NORMAL;
#ifdef FUS_TEST_UNBUFFERED_FILES
    /* Measurements only: a file behaves like a disk (every request
     * synchronous and uncached). */
    disk = 1;
#endif
    if (disk)
        attrs = FILE_FLAG_NO_BUFFERING;
    return CreateFileA(file, access, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL,
                       OPEN_EXISTING, attrs, NULL);
}

static struct range *open_range(const char *spec, const char *file, uint64_t off,
                                uint64_t len, int writable)
{
    /* The same range opened again shares its cache (and is reopened for
     * writing if it now needs to be). */
    for (int i = 0; i < FUS_RANGES; i++) {
        struct range *r = ranges[i];
        if (!r || strcmp(r->spec, spec))
            continue;
        if (writable && !r->writable) {
            int disk = strncmp(file, "\\\\.\\PhysicalDrive", 17) == 0;
            HANDLE h = open_handle(file, 1, disk);
            if (h == INVALID_HANDLE_VALUE) { set_errno_from_win(); return NULL; }
            CloseHandle(r->h);
            r->h = h;
            r->writable = 1;
        }
        r->refs++;
        return r;
    }
    int slot = -1;
    for (int i = 0; i < FUS_RANGES; i++)
        if (!ranges[i]) { slot = i; break; }
    if (slot < 0 || strlen(spec) >= sizeof ranges[0]->spec) { errno = EMFILE; return NULL; }

    int disk = strncmp(file, "\\\\.\\PhysicalDrive", 17) == 0;
    HANDLE h = open_handle(file, writable, disk);
    if (h == INVALID_HANDLE_VALUE) { set_errno_from_win(); return NULL; }
    uint32_t sector = 512;
    uint64_t total = 0;
    if (disk) {
        DISK_GEOMETRY_EX g;
        DWORD got;
        if (!DeviceIoControl(h, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, NULL, 0, &g, sizeof g, &got, NULL)) {
            set_errno_from_win();
            CloseHandle(h);
            return NULL;
        }
        sector = g.Geometry.BytesPerSector;
        total = (uint64_t)g.DiskSize.QuadPart;
    } else {
        LARGE_INTEGER sz;
        if (!GetFileSizeEx(h, &sz)) { set_errno_from_win(); CloseHandle(h); return NULL; }
        total = (uint64_t)sz.QuadPart;
    }
    /* The range must be whole sectors and lie on the disk (or file). */
    if (sector < 512 || sector > 65536 || (sector & (sector - 1)) || off % sector ||
        len % sector || off + len > total) {
        CloseHandle(h);
        errno = EINVAL;
        return NULL;
    }
    struct range *r = calloc(1, sizeof *r);
    if (!r) { CloseHandle(h); errno = ENOMEM; return NULL; }
    strcpy(r->spec, spec);
    r->h = h;
    r->base = off;
    r->length = len;
    r->sector = sector;
    r->writable = writable;
    r->refs = 1;
    ranges[slot] = r;
    if (!exit_hook) {
        exit_hook = 1;
        QueryPerformanceCounter(&stats.t0);
        atexit(at_exit);
    }
    return r;
}

static int close_range(struct range *r)
{
    if (--r->refs > 0)
        return 0;
    int rc = r->writable ? flush_range(r, 1) : 0;
    int e = errno;
    if (rc < 0)
        fprintf(stderr, "fusabit: could not write to the partition at byte %llu: %s\n",
                (unsigned long long)r->base, strerror(e));
    CloseHandle(r->h);
    for (int i = 0; i < FUS_RANGES; i++)
        if (ranges[i] == r) ranges[i] = NULL;
    for (int i = 0; i < CACHE_BLOCKS; i++) {
        _aligned_free(r->blocks[i].data);
        free(r->blocks[i].valid);
        free(r->blocks[i].dirty);
    }
    free(r);
    if (rc < 0) {
        /* Data the tool believes written is not: never go on. */
        fflush(stderr);
        _exit(EXIT_IO);
    }
    return 0;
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
    /* POSIX's empty device (e2fsck keeps descriptors 0-2 taken with it). */
    if (strcmp(path, "/dev/null") == 0)
        path = "NUL";
    if (!parse_spec(path, file, sizeof file, &off, &len))
        return _open(path, flags | O_BINARY, mode);

    int slot = -1;
    for (int i = 0; i < FUS_MAX; i++)
        if (!devs[i].used) { slot = i; break; }
    if (slot < 0) { errno = EMFILE; return -1; }
    int writable = (flags & O_ACCMODE) != O_RDONLY;
    struct range *r = open_range(path, file, off, len, writable);
    if (!r)
        return -1;
    devs[slot] = (struct fus_dev){ r, 0, writable, 1 };
    return FUS_FD_BASE + slot;
}

int fus_close(int fd)
{
    struct fus_dev *d = dev_of(fd);
    if (!d)
        return _close(fd);
    struct range *r = d->r;
    d->used = 0;
    d->r = NULL;
    return close_range(r);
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
    int64_t base = whence == SEEK_SET ? 0 : whence == SEEK_CUR ? (int64_t)d->pos : (int64_t)d->r->length;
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
    st->st_size = (off_t)d->r->length;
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
    case BLKGETSIZE64: *(uint64_t *)arg = d->r->length; return 0;
    case BLKGETSIZE: *(unsigned long *)arg = (unsigned long)(d->r->length / 512); return 0;
    case BLKSSZGET:
    case BLKPBSZGET: *(int *)arg = (int)d->r->sector; return 0;
    case BLKROGET: *(int *)arg = 0; return 0;
    case BLKFLSBUF: return sync_range(d->r);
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
        devs[i] = *d;
        devs[i].pos = 0;
        d->r->refs++;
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
    return sync_range(d->r);
}
