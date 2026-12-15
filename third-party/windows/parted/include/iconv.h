/* Fusabit Disks (FUSA Management, 2026; GPL-3.0 or later): mingw-w64 has
   no iconv. GNU parted uses it only for GPT partition names, which
   fatresize never reads or writes (it changes only the file system):
   conversion is reported as unavailable. */
#ifndef FUSABIT_ICONV_H
#define FUSABIT_ICONV_H
#include <stddef.h>
#include <errno.h>
typedef void *iconv_t;
static inline iconv_t iconv_open (const char *to, const char *from)
{ (void) to; (void) from; errno = EINVAL; return (iconv_t) -1; }
static inline size_t iconv (iconv_t cd, char **in, size_t *inleft,
                            char **out, size_t *outleft)
{ (void) cd; (void) in; (void) inleft; (void) out; (void) outleft;
  errno = EINVAL; return (size_t) -1; }
static inline int iconv_close (iconv_t cd) { (void) cd; return 0; }
#endif
