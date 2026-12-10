/* Fusabit Disks: Windows stand-in for <byteswap.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <stdint.h>
#define bswap_16(x) __builtin_bswap16(x)
#define bswap_32(x) __builtin_bswap32(x)
#define bswap_64(x) __builtin_bswap64(x)
