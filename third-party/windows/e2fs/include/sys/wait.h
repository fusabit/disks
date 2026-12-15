/* Fusabit Disks: debugfs' "list requests" waits for a pager it never
   starts on Windows (fusabit-e2fs.c). */
#ifndef FUSABIT_SYS_WAIT_H
#define FUSABIT_SYS_WAIT_H
int wait(int *status);
#endif
