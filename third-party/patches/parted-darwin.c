/*
    libparted - a library for manipulating disk partitions
    macOS (Darwin) device backend for Fusabit Disks.

    Copyright (C) 2026 FUSA Management

    This program is free software; you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation; either version 3 of the License, or
    (at your option) any later version.

    This program is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License
    along with this program.  If not, see <http://www.gnu.org/licenses/>.
*/

/*
 * A deliberately small backend: it opens exactly the device (or image
 * file) it is given and reads and writes whole sectors with pread and
 * pwrite. It never lists disks (probe_all does nothing), and it never
 * writes a partition table to the OS: Fusabit Disks writes partition
 * tables itself and uses libparted only to resize a FAT file system on
 * one partition device (fatresize). disk_commit therefore refuses.
 *
 * A device that is mounted is reported busy.
 */

#include <config.h>

#include <parted/parted.h>
#include <parted/debug.h>

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/disk.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>

#if ENABLE_NLS
#  include <libintl.h>
#  define _(String) dgettext (PACKAGE, String)
#else
#  define _(String) (String)
#endif /* ENABLE_NLS */

#include "../architecture.h"

#define DARWIN_SPECIFIC(dev)	((DarwinSpecific*) (dev)->arch_specific)

typedef struct _DarwinSpecific DarwinSpecific;

struct _DarwinSpecific {
	int	fd;
};

static void
_set_bios_geometry (PedDevice* dev)
{
	dev->bios_geom.sectors = 63;
	dev->bios_geom.heads = 255;
	dev->bios_geom.cylinders
		= dev->length / (dev->bios_geom.sectors * dev->bios_geom.heads);
	dev->hw_geom = dev->bios_geom;
}

static int
_init_device (PedDevice* dev, const struct stat* st)
{
	if (S_ISREG (st->st_mode)) {
		if (st->st_size < PED_SECTOR_SIZE_DEFAULT)
			return 0;
		dev->type = PED_DEVICE_FILE;
		dev->sector_size = PED_SECTOR_SIZE_DEFAULT;
		dev->phys_sector_size = PED_SECTOR_SIZE_DEFAULT;
		dev->length = st->st_size / PED_SECTOR_SIZE_DEFAULT;
		dev->model = strdup (_("Disk Image"));
		return 1;
	}

	if (!S_ISBLK (st->st_mode) && !S_ISCHR (st->st_mode)) {
		ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
				     _("%s is not a disk device."), dev->path);
		return 0;
	}

	int fd = open (dev->path, O_RDONLY);
	if (fd < 0) {
		ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
				     _("Could not open %s: %s"), dev->path,
				     strerror (errno));
		return 0;
	}

	uint32_t block_size = 0;
	uint32_t phys_block_size = 0;
	uint64_t block_count = 0;
	int ok = ioctl (fd, DKIOCGETBLOCKSIZE, &block_size) == 0
		 && ioctl (fd, DKIOCGETBLOCKCOUNT, &block_count) == 0;
	if (ioctl (fd, DKIOCGETPHYSICALBLOCKSIZE, &phys_block_size) != 0)
		phys_block_size = block_size;
	close (fd);

	if (!ok || block_size < PED_SECTOR_SIZE_DEFAULT
	    || block_size % PED_SECTOR_SIZE_DEFAULT != 0 || block_count == 0) {
		ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
				     _("Could not read the size of %s."),
				     dev->path);
		return 0;
	}

	dev->type = PED_DEVICE_UNKNOWN;
	dev->sector_size = block_size;
	dev->phys_sector_size = phys_block_size;
	dev->length = block_count;
	dev->model = strdup ("");
	return 1;
}

static PedDevice*
darwin_new (const char* path)
{
	struct stat st;
	PedDevice* dev;

	PED_ASSERT (path != NULL);

	if (stat (path, &st) != 0)
		return NULL;

	dev = (PedDevice*) ped_malloc (sizeof (PedDevice));
	if (!dev)
		return NULL;
	memset (dev, 0, sizeof (PedDevice));

	dev->path = strdup (path);
	dev->arch_specific = ped_malloc (sizeof (DarwinSpecific));
	if (!dev->path || !dev->arch_specific)
		goto error;
	DARWIN_SPECIFIC (dev)->fd = -1;

	if (!_init_device (dev, &st))
		goto error;

	_set_bios_geometry (dev);
	dev->open_count = 0;
	dev->read_only = 0;
	dev->external_mode = 0;
	dev->dirty = 0;
	dev->boot_dirty = 0;
	return dev;

error:
	free (dev->model);
	free (dev->arch_specific);
	free (dev->path);
	free (dev);
	return NULL;
}

static void
darwin_destroy (PedDevice* dev)
{
	free (dev->arch_specific);
	free (dev->path);
	free (dev->model);
	free (dev);
}

/* "/dev/rdisk5s2" and "/dev/disk5s2" name the same device. */
static const char*
_block_name (const char* path)
{
	if (strncmp (path, "/dev/rdisk", 10) == 0)
		return path + 6;	/* "disk5s2" */
	if (strncmp (path, "/dev/disk", 9) == 0)
		return path + 5;
	return NULL;
}

/* Mounted, or a partition of it is mounted? */
static int
darwin_is_busy (PedDevice* dev)
{
	const char* name = _block_name (dev->path);
	struct statfs* mounts;
	int count, i;
	size_t len;

	if (!name)
		return 0;
	len = strlen (name);

	count = getmntinfo (&mounts, MNT_NOWAIT);
	for (i = 0; i < count; i++) {
		const char* from = _block_name (mounts[i].f_mntfromname);
		if (!from || strncmp (from, name, len) != 0)
			continue;
		/* disk5s2 itself, or disk5 when a partition disk5sN is
		   mounted; not disk5s20 for disk5s2. */
		if (from[len] == '\0')
			return 1;
		if (from[len] == 's' && strchr (name + 4, 's') == NULL)
			return 1;
	}
	return 0;
}

static int
darwin_open (PedDevice* dev)
{
	DarwinSpecific* arch_specific = DARWIN_SPECIFIC (dev);

retry:
	arch_specific->fd = open (dev->path, O_RDWR);
	if (arch_specific->fd < 0) {
		arch_specific->fd = open (dev->path, O_RDONLY);
		if (arch_specific->fd < 0) {
			if (ped_exception_throw (
				PED_EXCEPTION_ERROR,
				PED_EXCEPTION_RETRY_CANCEL,
				_("Error opening %s: %s"),
				dev->path, strerror (errno))
					!= PED_EXCEPTION_RETRY)
				return 0;
			goto retry;
		}
		dev->read_only = 1;
	} else {
		dev->read_only = 0;
	}
	return 1;
}

static int
darwin_refresh_open (PedDevice* dev)
{
	return 1;
}

static int
_flush (PedDevice* dev)
{
	int fd = DARWIN_SPECIFIC (dev)->fd;

	if (dev->read_only || fd < 0)
		return 1;
	/* F_FULLFSYNC asks the drive to empty its cache too; block and
	   character devices may not support it, then fsync. */
	if (fcntl (fd, F_FULLFSYNC) == 0)
		goto done;
	if (fsync (fd) == 0)
		goto done;
	ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
			     _("Could not flush %s: %s"), dev->path,
			     strerror (errno));
	return 0;
done:
	if (dev->type != PED_DEVICE_FILE)
		ioctl (fd, DKIOCSYNCHRONIZECACHE);
	dev->dirty = 0;
	return 1;
}

static int
darwin_close (PedDevice* dev)
{
	DarwinSpecific* arch_specific = DARWIN_SPECIFIC (dev);
	int ok = 1;

	if (dev->dirty)
		ok = _flush (dev);
	close (arch_specific->fd);
	arch_specific->fd = -1;
	return ok;
}

static int
darwin_refresh_close (PedDevice* dev)
{
	if (dev->dirty)
		return _flush (dev);
	return 1;
}

static int
darwin_read (const PedDevice* dev, void* buffer, PedSector start,
	     PedSector count)
{
	DarwinSpecific* arch_specific = DARWIN_SPECIFIC (dev);
	char* buf = buffer;
	off_t offset = (off_t) start * dev->sector_size;
	size_t left = (size_t) count * dev->sector_size;

	while (left > 0) {
		ssize_t n = pread (arch_specific->fd, buf, left, offset);
		if (n > 0) {
			buf += n;
			offset += n;
			left -= n;
			continue;
		}
		if (n < 0 && errno == EINTR)
			continue;
		ped_exception_throw (
			PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
			_("%s during read on %s"),
			n == 0 ? _("End of device") : strerror (errno),
			dev->path);
		return 0;
	}
	return 1;
}

static int
darwin_write (PedDevice* dev, const void* buffer, PedSector start,
	      PedSector count)
{
	DarwinSpecific* arch_specific = DARWIN_SPECIFIC (dev);
	const char* buf = buffer;
	off_t offset = (off_t) start * dev->sector_size;
	size_t left = (size_t) count * dev->sector_size;

	if (dev->read_only) {
		ped_exception_throw (
			PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
			_("Can't write to %s, because it is opened read-only."),
			dev->path);
		return 0;
	}
	if (start < 0 || start + count > dev->length) {
		ped_exception_throw (
			PED_EXCEPTION_BUG, PED_EXCEPTION_CANCEL,
			_("Attempt to write sectors %lld-%lld outside of %s."),
			(long long) start, (long long) (start + count - 1),
			dev->path);
		return 0;
	}

	dev->dirty = 1;
	while (left > 0) {
		ssize_t n = pwrite (arch_specific->fd, buf, left, offset);
		if (n > 0) {
			buf += n;
			offset += n;
			left -= n;
			continue;
		}
		if (n < 0 && errno == EINTR)
			continue;
		ped_exception_throw (
			PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
			_("%s during write on %s"),
			n == 0 ? _("End of device") : strerror (errno),
			dev->path);
		return 0;
	}
	return 1;
}

static PedSector
darwin_check (PedDevice* dev, void* buffer, PedSector start, PedSector count)
{
	PedSector done;

	for (done = 0; done < count; done++) {
		if (pread (DARWIN_SPECIFIC (dev)->fd, buffer, dev->sector_size,
			   (off_t) (start + done) * dev->sector_size)
		    != dev->sector_size)
			break;
	}
	return done;
}

static int
darwin_sync (PedDevice* dev)
{
	return _flush (dev);
}

static int
darwin_sync_fast (PedDevice* dev)
{
	return _flush (dev);
}

/* Never lists the computer's disks: only the device named is used. */
static void
darwin_probe_all ()
{
}

static char*
darwin_partition_get_path (const PedPartition* part)
{
	char* path = NULL;

	if (asprintf (&path, "%ss%d", part->disk->dev->path, part->num) < 0)
		return NULL;
	return path;
}

static int
darwin_partition_is_busy (const PedPartition* part)
{
	return 1;	/* never change partitions through libparted here */
}

static int
darwin_disk_commit (PedDisk* disk)
{
	ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
			     _("This build of libparted does not write "
			       "partition tables."));
	return 0;
}

static PedDeviceArchOps darwin_dev_ops = {
	._new =			darwin_new,
	.destroy =		darwin_destroy,
	.is_busy =		darwin_is_busy,
	.open =			darwin_open,
	.refresh_open =		darwin_refresh_open,
	.close =		darwin_close,
	.refresh_close =	darwin_refresh_close,
	.read =			darwin_read,
	.write =		darwin_write,
	.check =		darwin_check,
	.sync =			darwin_sync,
	.sync_fast =		darwin_sync_fast,
	.probe_all =		darwin_probe_all
};

static PedDiskArchOps darwin_disk_ops = {
	.partition_get_path =	darwin_partition_get_path,
	.partition_is_busy =	darwin_partition_is_busy,
	.disk_commit =		darwin_disk_commit
};

PedArchitecture ped_darwin_arch = {
	.dev_ops =	&darwin_dev_ops,
	.disk_ops =	&darwin_disk_ops
};
