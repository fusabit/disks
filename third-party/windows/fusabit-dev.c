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

/* Cache geometry: 1 MiB blocks, at most CACHE_BLOCKS of them per range
 * (the cap on held writes; memory is taken as blocks are used). While
 * more than CLEAN_KEEP blocks hold nothing unwritten, the oldest of those
 * is reused, so a tool that only reads stays small. */
#define BLOCK_SHIFT 20
#define BLOCK ((uint64_t)1 << BLOCK_SHIFT)
#ifndef CACHE_BLOCKS /* the layer's test also builds it with a small cap */
#define CACHE_BLOCKS 256
#endif
#define CLEAN_KEEP (CACHE_BLOCKS / 4)
#define CLEAN_MIN (CACHE_BLOCKS / 16)
/* Written in pieces of at most this much, aligned on the disk itself. */
#define CHUNK ((uint64_t)4 << 20)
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
    int spilled;      /* the cap was reached: syncs write the cache out */
    int failed;       /* a write or flush failed: the tool must fail */
    char *chunk;      /* CHUNK bytes, 4096-aligned, for write-out */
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
    uint64_t spills;   /* times the cache was full and written out early */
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

static struct cblock *find_block(struct range *r, uint64_t index)
{
    for (int i = 0; i < CACHE_BLOCKS; i++)
        if (r->blocks[i].used && r->blocks[i].index == index)
            return &r->blocks[i];
    return NULL;
}

/* Writes what is dirty in [lo, hi) of the range (one CHUNK of the disk)
 * with one request: from the first to the last dirty 4 KiB page. What the
 * cache doesn't hold in between is read from the device first and written
 * back unchanged. */
static int write_chunk(struct range *r, uint64_t lo, uint64_t hi)
{
    uint32_t s = r->sector;
    struct cblock *held[CHUNK / BLOCK + 2];
    uint64_t b0 = lo >> BLOCK_SHIFT, b1 = (hi - 1) >> BLOCK_SHIFT;
    uint64_t first = hi, last = lo;
    for (uint64_t x = b0; x <= b1; x++) {
        struct cblock *b = held[x - b0] = find_block(r, x);
        if (!b || !b->ndirty)
            continue;
        uint64_t start = x << BLOCK_SHIFT, end = start + block_len(r, x);
        for (uint64_t p = start < lo ? lo : start; p < end && p < hi; p += s)
            if (b->dirty[(p - start) / s]) {
                if (p < first) first = p;
                last = p + s;
            }
    }
    if (first >= last)
        return 0;
    /* Whole 4 KiB pages of the disk, inside the chunk. */
    uint64_t down = (r->base + first) % ALIGN, up = (r->base + last) % ALIGN;
    first = first - lo > down ? first - down : lo;
    if (up) last = hi - last > ALIGN - up ? last + ALIGN - up : hi;

    if (!r->chunk && !(r->chunk = _aligned_malloc((size_t)CHUNK, 4096))) {
        errno = ENOMEM;
        return -1;
    }
#define HOLDS(p) (held[((p) >> BLOCK_SHIFT) - b0] && \
                  held[((p) >> BLOCK_SHIFT) - b0]->valid[((p) & (BLOCK - 1)) / s])
    /* The gaps: one read each, or one for all of them when there are many. */
    int runs = 0, in_gap = 0;
    uint64_t g0 = 0, g1 = 0;
    for (uint64_t p = first; p < last; p += s) {
        int gap = !HOLDS(p);
        if (gap && !in_gap && !runs++) g0 = p;
        if (gap) g1 = p + s;
        in_gap = gap;
    }
    if (runs > 4) {
        if (raw_io(r, r->chunk + (g0 - first), g1 - g0, g0, 0) < 0)
            return -1;
    } else if (runs) {
        for (uint64_t p = g0; p < g1; p += s) {
            if (HOLDS(p))
                continue;
            uint64_t e = p;
            while (e < g1 && !HOLDS(e)) e += s;
            if (raw_io(r, r->chunk + (p - first), e - p, p, 0) < 0)
                return -1;
            p = e - s;
        }
    }
    /* What the cache holds always wins over what was read. */
    for (uint64_t p = first; p < last; p += s)
        if (HOLDS(p))
            memcpy(r->chunk + (p - first),
                   held[(p >> BLOCK_SHIFT) - b0]->data + (p & (BLOCK - 1)), s);
#undef HOLDS
    if (raw_io(r, r->chunk, last - first, first, 1) < 0)
        return -1;
    for (uint64_t p = first; p < last; p += s) {
        struct cblock *b = held[(p >> BLOCK_SHIFT) - b0];
        uint64_t i = (p & (BLOCK - 1)) / s;
        if (b && b->dirty[i]) { b->dirty[i] = 0; b->ndirty--; }
    }
    return 0;
}

static int cmp_u64(const void *a, const void *b)
{
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return x < y ? -1 : x > y;
}

/* Every dirty block to the device, in disk order, one write per CHUNK;
 * then, with `hard`, the device's own cache. The partition's first chunk
 * (superblock, boot sector, volume header) goes last, so a write-out that
 * is cut off leaves the old one in place. A failure is never forgotten:
 * closing the device fails the tool even if a later attempt works. */
static int flush_range(struct range *r, int hard)
{
    static uint64_t order[2 * CACHE_BLOCKS];
    int n = 0;
    for (int i = 0; i < CACHE_BLOCKS; i++) {
        struct cblock *b = &r->blocks[i];
        if (!b->used || !b->ndirty)
            continue;
        /* A block can lie across two chunks of the disk. */
        uint64_t start = r->base + (b->index << BLOCK_SHIFT);
        order[n++] = start / CHUNK;
        order[n++] = (start + block_len(r, b->index) - 1) / CHUNK;
    }
    qsort(order, n, sizeof order[0], cmp_u64);
    uint64_t head = r->base / CHUNK;
    for (int pass = 0; pass < 2; pass++)
        for (int i = 0; i < n; i++) {
            if ((i && order[i] == order[i - 1]) || (order[i] == head) != pass)
                continue;
            uint64_t from = order[i] * CHUNK, to = from + CHUNK;
            uint64_t lo = from > r->base ? from - r->base : 0;
            uint64_t hi = to - r->base < r->length ? to - r->base : r->length;
            if (write_chunk(r, lo, hi) < 0) {
                r->failed = 1;
                return -1;
            }
        }
    if (hard && r->writable) {
        stats.flushes++;
        LONGLONG t = ticks();
        BOOL ok = FlushFileBuffers(r->h);
        stats.flush_t += ticks() - t;
        if (!ok) {
            r->failed = 1;
            return set_errno_from_win();
        }
        if (r->failed) { errno = EIO; return -1; }
    }
    return 0;
}

/* fsync, BLKFLSBUF: held until the device is closed. Once the cap was
 * reached, the cache is written out at every sync. */
static int sync_range(struct range *r)
{
    stats.syncs++;
    return r->spilled ? flush_range(r, 0) : 0;
}

static int spill(struct range *r)
{
    r->spilled = 1;
    stats.spills++;
    return flush_range(r, 0);
}

static struct cblock *get_block(struct range *r, uint64_t index)
{
    struct cblock *b = find_block(r, index);
    if (b) {
        b->stamp = ++r->clock;
        return b;
    }
    for (int tries = 0; tries < 2; tries++) {
        struct cblock *free_b = NULL, *clean = NULL;
        int nclean = 0;
        for (int i = 0; i < CACHE_BLOCKS; i++) {
            struct cblock *c = &r->blocks[i];
            if (!c->used) {
                if (!free_b) free_b = c;
            } else if (!c->ndirty) {
                nclean++;
                if (!clean || c->stamp < clean->stamp) clean = c;
            }
        }
        b = NULL;
        if (clean && (nclean > CLEAN_KEEP || (!free_b && nclean > CLEAN_MIN)))
            b = clean;
        else if (free_b) {
            uint32_t per = (uint32_t)(BLOCK / r->sector);
            if (!free_b->data) free_b->data = _aligned_malloc((size_t)BLOCK, 4096);
            if (!free_b->valid) free_b->valid = calloc(per, 1);
            if (!free_b->dirty) free_b->dirty = calloc(per, 1);
            if (free_b->data && free_b->valid && free_b->dirty)
                b = free_b;
            else if (tries)
                b = clean;  /* no memory: the cache stays as small as it is */
        } else if (tries)
            b = clean;
        if (b)
            break;
        /* Full of held writes (or no memory for more): write them out. */
        if (!tries && spill(r) < 0)
            return NULL;
    }
    if (!b) { errno = ENOMEM; return NULL; }
    memset(b->valid, 0, (size_t)(BLOCK / r->sector));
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
                "total_s=%.3f spills=%llu%s\n",
                (unsigned long long)stats.writes, (unsigned long long)stats.write_bytes,
                (double)stats.write_t / hz, sizes, (unsigned long long)stats.largest,
                (unsigned long long)stats.reads, (unsigned long long)stats.read_bytes,
                (double)stats.read_t / hz, (unsigned long long)stats.syncs,
                (unsigned long long)stats.flushes, (double)stats.flush_t / hz,
                (double)(ticks() - stats.t0.QuadPart) / hz,
                (unsigned long long)stats.spills, failed ? " failed=1" : "");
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
    _aligned_free(r->chunk);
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
