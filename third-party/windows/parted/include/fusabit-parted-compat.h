/* Force-included into every file of GNU parted built for Windows by
   build-fatresize.sh (Fusabit Disks, FUSA Management, 2026; GPL-3.0 or
   later): BSD names mingw-w64 does not define. */
#ifndef FUSABIT_PARTED_COMPAT_H
#define FUSABIT_PARTED_COMPAT_H
typedef unsigned char u_char;
typedef unsigned short u_short;
typedef unsigned int u_int;
typedef unsigned long u_long;
typedef unsigned char u_int8_t;
typedef unsigned short u_int16_t;
typedef unsigned int u_int32_t;
typedef unsigned long long u_int64_t;
typedef long long loff_t;
#endif
