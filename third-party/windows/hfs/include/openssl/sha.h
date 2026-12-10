/* Fusabit Disks: Windows stand-in for <openssl/sha.h> (diskdev_cmds). GPL-3.0-or-later. */
#pragma once
#include <stddef.h>
#define SHA_DIGEST_LENGTH 20
typedef struct { void *alg; void *hash; } SHA_CTX;
int SHA1_Init(SHA_CTX *c);
int SHA1_Update(SHA_CTX *c, const void *data, size_t len);
int SHA1_Final(unsigned char *md, SHA_CTX *c);
