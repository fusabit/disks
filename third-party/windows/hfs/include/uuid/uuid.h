/* Fusabit Disks: Windows stand-in for <uuid/uuid.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <stdint.h>
/* Windows' own headers call a GUID uuid_t: ours has another name. */
typedef unsigned char fus_uuid_t[16];
#undef uuid_t
#define uuid_t fus_uuid_t
void uuid_generate(uuid_t out);
void uuid_generate_random(uuid_t out);
void uuid_unparse(const uuid_t in, char *out);
void uuid_clear(uuid_t u);
int uuid_is_null(const uuid_t u);
