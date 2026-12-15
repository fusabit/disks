/* Fusabit Disks: Windows stand-in for <uuid/uuid.h> (libparted's labels
   make new GUIDs with uuid_generate). GPL-3.0-or-later. */
#pragma once
/* Windows' own headers call a GUID uuid_t: ours has another name. */
typedef unsigned char fus_uuid_t[16];
#undef uuid_t
#define uuid_t fus_uuid_t
void uuid_generate(uuid_t out);
