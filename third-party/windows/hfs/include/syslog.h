/* Fusabit Disks: Windows stand-in for <syslog.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#define LOG_ERR 3
#define LOG_WARNING 4
#define LOG_NOTICE 5
#define LOG_INFO 6
#define LOG_DEBUG 7
#define LOG_USER 8
#define LOG_DAEMON 24
#define LOG_PID 1
#define LOG_CONS 2
static inline void openlog(const char *a, int b, int c) { (void)a; (void)b; (void)c; }
static inline void closelog(void) {}
static inline void syslog(int p, const char *f, ...) { (void)p; (void)f; }
#include <stdarg.h>
static inline void vsyslog(int p, const char *f, va_list a) { (void)p; (void)f; (void)a; }
