/* Fusabit Disks: what libparted and fatresize need on Windows besides the
   device backend (parted-windows.c). Copyright (C) 2026 FUSA Management.
   GPL-3.0-or-later. */
#include <windows.h>
#include <bcrypt.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

/* Random GUIDs (RFC 4122 version 4) from the system's generator.
   libparted only makes GUIDs for new disk labels, which fatresize never
   makes; it still links them. */
void uuid_generate(unsigned char out[16])
{
    if (BCryptGenRandom(NULL, out, 16, BCRYPT_USE_SYSTEM_PREFERRED_RNG) != 0)
        abort();
    out[6] = (unsigned char)((out[6] & 0x0F) | 0x40);
    out[8] = (unsigned char)((out[8] & 0x3F) | 0x80);
}

/* libparted's Linux swap code reads swap headers made with Linux's page
   size (4 KiB on x86-64); fatresize never opens swap. */
int getpagesize(void)
{
    return 4096;
}

/* POSIX getline, for fatresize's questions on standard input. */
ssize_t getline(char **line, size_t *size, FILE *in)
{
    size_t n = 0;
    int c;

    if (line == NULL || size == NULL || in == NULL)
        return -1;
    if (*line == NULL || *size == 0) {
        *size = 128;
        *line = malloc(*size);
        if (*line == NULL)
            return -1;
    }
    while ((c = fgetc(in)) != EOF) {
        if (n + 2 > *size) {
            size_t bigger = *size * 2;
            char *p = realloc(*line, bigger);
            if (p == NULL)
                return -1;
            *line = p;
            *size = bigger;
        }
        (*line)[n++] = (char)c;
        if (c == '\n')
            break;
    }
    if (n == 0)
        return -1;
    (*line)[n] = '\0';
    return (ssize_t)n;
}
