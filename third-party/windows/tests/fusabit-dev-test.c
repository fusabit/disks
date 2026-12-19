/*
 * Test of the shared device layer (../fusabit-dev.c), run by
 * scripts/windows/build-fs-tools.ps1 on a temporary file (never a disk):
 * thousands of random reads and writes of random sizes and offsets,
 * through several descriptors of the same range, compared with a copy
 * kept in memory; after close and at exit the file must hold exactly
 * that copy inside the range and its original bytes outside it.
 *
 * Copyright (C) 2026 FUSA Management. GPL-3.0-or-later.
 */
#include "../fusabit-dev.h"
#include <stdio.h>

#define FAIL(...) do { fprintf(stderr, "FAIL: " __VA_ARGS__); fputc('\n', stderr); exit(1); } while (0)

static uint64_t rng = 88172645463325252ull;
static uint64_t next(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng; }

int main(int argc, char **argv)
{
    if (argc == 3) {
        /* Written, never closed: the exit hook must write it. */
        char spec[1200];
        snprintf(spec, sizeof spec, "%s@%s", argv[1], argv[2]);
        int fd = open(spec, O_RDWR);
        if (fd < 0 || pwrite(fd, "unclosed", 8, 512) != 8) FAIL("unclosed write");
        /* A whole page, so nothing is read and only the write-out at exit
         * can fail (build-fs-tools.ps1 locks it to see that it does). A
         * held write is not an error at the sync. */
        static char page[4096];
        if (pwrite(fd, page, sizeof page, 1 << 20) != sizeof page || fsync(fd)) FAIL("page write");
        return 0;
    }
    if (argc != 2)
        FAIL("usage: fusabit-dev-test <scratch file>");
    const char *file = argv[1];
    /* 8 MiB and 5 sectors before (blocks lie across the disk's 4 MiB
     * pieces), a 150 MiB + 3 sectors range, 1 MiB after. */
    const uint64_t before = (8u << 20) + 5 * 512, len = (150u << 20) + 3 * 512, after = 1u << 20;
    const uint64_t total = before + len + after;
    unsigned char *shadow = malloc(total);
    FILE *f = fopen(file, "wb");
    if (!f || !shadow) FAIL("cannot create %s", file);
    for (uint64_t i = 0; i < total; i++) shadow[i] = (unsigned char)next();
    if (fwrite(shadow, 1, total, f) != total) FAIL("cannot fill %s", file);
    fclose(f);

    char spec[1200];
    snprintf(spec, sizeof spec, "%s@%llu+%llu", file, (unsigned long long)before, (unsigned long long)len);
    int fds[3];
    fds[0] = open(spec, O_RDWR);
    fds[1] = dup(fds[0]);
    fds[2] = open(spec, O_RDONLY);  /* shares the cache */
    if (fds[0] < 0 || fds[1] < 0 || fds[2] < 0) FAIL("open %s", spec);
    if (!fus_is_device(fds[0])) FAIL("not a device");
    struct stat st;
    if (fstat(fds[0], &st) || (uint64_t)st.st_size != len) FAIL("fstat size");
    uint64_t sz = 0;
    if (ioctl(fds[0], BLKGETSIZE64, &sz) || sz != len) FAIL("BLKGETSIZE64");

    unsigned char *buf = malloc(8u << 20);
    unsigned char *range = shadow + before;
    for (int i = 0; i < 6000; i++) {
        uint64_t kind = next() % 10;
        uint64_t n = kind < 6 ? next() % 9000 + 1 : kind < 9 ? next() % (3u << 20) + 1 : next() % (8u << 20) + 1;
        uint64_t at = next() % len;
        if (next() % 4 == 0) at = at / 512 * 512;
        if (at + n > len) n = len - at;
        int fd = fds[next() % 3];
        if (next() % 2 && fd != fds[2]) {
            for (uint64_t j = 0; j < n; j++) buf[j] = (unsigned char)next();
            if (pwrite(fd, buf, n, (off_t)at) != (ssize_t)n) FAIL("pwrite %llu at %llu", (unsigned long long)n, (unsigned long long)at);
            memcpy(range + at, buf, n);
        } else {
            if (pread(fd, buf, n, (off_t)at) != (ssize_t)n) FAIL("pread");
            if (memcmp(buf, range + at, n)) FAIL("read differs at %llu+%llu", (unsigned long long)at, (unsigned long long)n);
        }
        if (i % 1000 == 999 && fsync(fds[0])) FAIL("fsync");
    }
    /* Nothing outside the range, ever. */
    if (pwrite(fds[0], buf, 1, (off_t)len) != -1 || errno != ENOSPC) FAIL("write past the end allowed");
    if (pwrite(fds[0], buf, 2, (off_t)len - 1) != -1) FAIL("write across the end allowed");
    if (pwrite(fds[2], buf, 1, 0) != -1) FAIL("write through a read-only descriptor");
    if (pread(fds[0], buf, 10, (off_t)len - 4) != 4) FAIL("short read at the end");
    if (lseek(fds[0], 100, SEEK_SET) != 100 || write(fds[0], "abc", 3) != 3) FAIL("write");
    memcpy(range + 100, "abc", 3);
    if (lseek(fds[1], 99, SEEK_SET) != 99 || read(fds[1], buf, 5) != 5 || memcmp(buf, range + 99, 5)) FAIL("read");

    close(fds[2]);
    close(fds[1]);
    close(fds[0]);

    f = fopen(file, "rb");
    unsigned char *disk = malloc(total);
    if (!f || fread(disk, 1, total, f) != total) FAIL("read back");
    fclose(f);
    for (uint64_t i = 0; i < total; i++)
        if (disk[i] != shadow[i])
            FAIL("byte %llu differs (%s the range)", (unsigned long long)i,
                 i < before ? "before" : i >= before + len ? "after" : "inside");
    /* A second run writes without closing; the exit hook must flush. */
    char cmd[2600];
    snprintf(cmd, sizeof cmd, "\"\"%s\" \"%s\" %llu+%llu\"", argv[0], file,
             (unsigned long long)before, (unsigned long long)len);
    if (system(cmd) != 0) FAIL("unclosed run");
    f = fopen(file, "rb");
    if (!f || fseek(f, (long)(before + 512), SEEK_SET) || fread(disk, 1, 8, f) != 8 || memcmp(disk, "unclosed", 8))
        FAIL("a write never closed was lost at exit");
    fclose(f);
    printf("fusabit-dev-test: ok\n");
    return 0;
}
