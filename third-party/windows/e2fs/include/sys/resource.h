/* Fusabit Disks: e2fsck/resize2fs only print resource use with -t. */
#ifndef FUSABIT_SYS_RESOURCE_H
#define FUSABIT_SYS_RESOURCE_H
#include <sys/time.h>
#define RUSAGE_SELF 0
struct rusage {
    struct timeval ru_utime;
    struct timeval ru_stime;
    long ru_maxrss;
};
int getrusage(int who, struct rusage *r);
#endif
