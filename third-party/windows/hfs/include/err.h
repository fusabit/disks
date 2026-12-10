/* Fusabit Disks: Windows stand-in for <err.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <stdarg.h>
void err(int, const char *, ...) __attribute__((noreturn));
void errx(int, const char *, ...) __attribute__((noreturn));
void warn(const char *, ...);
void warnx(const char *, ...);
void verr(int, const char *, va_list) __attribute__((noreturn));
void vwarn(const char *, va_list);
void vwarnx(const char *, va_list);
