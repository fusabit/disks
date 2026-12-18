/*
    libparted - a library for manipulating disk partitions
    Windows device backend for Fusabit Disks.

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
 * The Windows counterpart of parted-darwin.c, just as small. The device is
 * opened through the device layer every bundled Windows tool shares
 * (third-party/windows/fusabit-dev.c, force-included as fusabit-dev.h):
 * "\\.\PhysicalDriveN@<start>+<length>" is one partition's bytes of the
 * whole disk, and every read and write outside them is refused there. A
 * plain file (tests) is opened as it is. This backend never lists disks
 * (probe_all does nothing) and never writes a partition table to Windows:
 * Fusabit Disks writes partition tables itself and uses libparted only to
 * resize a FAT file system inside one partition (fatresize).
 * disk_commit therefore refuses.
 *
 * Nothing here is ever "busy": the partition's volume is locked and
 * dismounted by Fusabit Disks (disk-io) for as long as the tool runs.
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

#ifndef O_BINARY
#  define O_BINARY 0
#endif

/* The shared device layer, for this file only (gnulib's replacements of
   open, close and so on stay out of its way elsewhere). */
#undef open
#undef close
#undef read
#undef write
#undef pread
#undef pwrite
#undef lseek
#undef fstat
#undef stat
#undef ioctl
#undef fsync
#undef dup
#include "fusabit-dev.h"

#if ENABLE_NLS
#  include <libintl.h>
#  define _(String) dgettext (PACKAGE, String)
#else
#  define _(String) (String)
#endif /* ENABLE_NLS */

#include "../architecture.h"

#define WIN_SPECIFIC(dev)	((WinSpecific*) (dev)->arch_specific)

typedef struct _WinSpecific WinSpecific;

struct _WinSpecific {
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
_init_device (PedDevice* dev)
{
	int fd = open (dev->path, O_RDONLY | O_BINARY);
	if (fd < 0) {
		ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
				     _("Could not open %s: %s"), dev->path,
				     strerror (errno));
		return 0;
	}

	uint64_t bytes = 0;
	int sector = PED_SECTOR_SIZE_DEFAULT;
	int ok;
	if (fus_is_device (fd)) {
		ok = ioctl (fd, BLKGETSIZE64, &bytes) == 0
		     && ioctl (fd, BLKSSZGET, &sector) == 0;
		dev->type = PED_DEVICE_UNKNOWN;
		dev->model = strdup ("");
	} else {
		struct stat st;
		ok = fstat (fd, &st) == 0;
		bytes = ok ? (uint64_t) st.st_size : 0;
		dev->type = PED_DEVICE_FILE;
		dev->model = strdup (_("Disk Image"));
	}
	close (fd);

	if (!ok || sector < PED_SECTOR_SIZE_DEFAULT
	    || sector % PED_SECTOR_SIZE_DEFAULT != 0
	    || bytes < (uint64_t) sector || !dev->model) {
		ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
				     _("Could not read the size of %s."),
				     dev->path);
		return 0;
	}
	dev->sector_size = sector;
	dev->phys_sector_size = sector;
	dev->length = bytes / sector;
	return 1;
}

static PedDevice*
windows_new (const char* path)
{
	PedDevice* dev;

	PED_ASSERT (path != NULL);

	dev = (PedDevice*) ped_malloc (sizeof (PedDevice));
	if (!dev)
		return NULL;
	memset (dev, 0, sizeof (PedDevice));

	dev->path = strdup (path);
	dev->arch_specific = ped_malloc (sizeof (WinSpecific));
	if (!dev->path || !dev->arch_specific)
		goto error;
	WIN_SPECIFIC (dev)->fd = -1;

	if (!_init_device (dev))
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
windows_destroy (PedDevice* dev)
{
	free (dev->arch_specific);
	free (dev->path);
	free (dev->model);
	free (dev);
}

static int
windows_is_busy (PedDevice* dev)
{
	return 0;
}

static int
windows_open (PedDevice* dev)
{
	WinSpecific* arch_specific = WIN_SPECIFIC (dev);

retry:
	arch_specific->fd = open (dev->path, O_RDWR | O_BINARY);
	if (arch_specific->fd < 0) {
		arch_specific->fd = open (dev->path, O_RDONLY | O_BINARY);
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
windows_refresh_open (PedDevice* dev)
{
	return 1;
}

/* The layer writes its cache out (the device's own cache is flushed once,
   when the device is closed or the tool exits); a failure is reported,
   never ignored. */
static int
_flush (PedDevice* dev)
{
	int fd = WIN_SPECIFIC (dev)->fd;

	if (dev->read_only || fd < 0)
		return 1;
	if (fsync (fd) != 0) {
		ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
				     _("Could not flush %s: %s"), dev->path,
				     strerror (errno));
		return 0;
	}
	dev->dirty = 0;
	return 1;
}

static int
windows_close (PedDevice* dev)
{
	WinSpecific* arch_specific = WIN_SPECIFIC (dev);
	int ok = 1;

	if (dev->dirty)
		ok = _flush (dev);
	if (close (arch_specific->fd) != 0)
		ok = 0;
	arch_specific->fd = -1;
	return ok;
}

static int
windows_refresh_close (PedDevice* dev)
{
	if (dev->dirty)
		return _flush (dev);
	return 1;
}

static int
windows_read (const PedDevice* dev, void* buffer, PedSector start,
	      PedSector count)
{
	WinSpecific* arch_specific = WIN_SPECIFIC (dev);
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
windows_write (PedDevice* dev, const void* buffer, PedSector start,
	       PedSector count)
{
	WinSpecific* arch_specific = WIN_SPECIFIC (dev);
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
windows_check (PedDevice* dev, void* buffer, PedSector start, PedSector count)
{
	PedSector done;

	for (done = 0; done < count; done++) {
		if (pread (WIN_SPECIFIC (dev)->fd, buffer, dev->sector_size,
			   (off_t) (start + done) * dev->sector_size)
		    != dev->sector_size)
			break;
	}
	return done;
}

static int
windows_sync (PedDevice* dev)
{
	return _flush (dev);
}

static int
windows_sync_fast (PedDevice* dev)
{
	return _flush (dev);
}

/* Never lists the computer's disks: only the device named is used. */
static void
windows_probe_all ()
{
}

static char*
windows_partition_get_path (const PedPartition* part)
{
	size_t len = strlen (part->disk->dev->path) + 16;
	char* path = malloc (len);

	if (path)
		snprintf (path, len, "%s#%d", part->disk->dev->path, part->num);
	return path;
}

static int
windows_partition_is_busy (const PedPartition* part)
{
	return 1;	/* never change partitions through libparted here */
}

static int
windows_disk_commit (PedDisk* disk)
{
	ped_exception_throw (PED_EXCEPTION_ERROR, PED_EXCEPTION_CANCEL,
			     _("This build of libparted does not write "
			       "partition tables."));
	return 0;
}

/* In the order of struct _PedDeviceArchOps, without field names: gnulib's
   headers rename open, close, read and write (rpl_close, ...) where
   <parted/device.h> is read, and the device layer renames them again. */
static PedDeviceArchOps windows_dev_ops = {
	windows_new,
	windows_destroy,
	windows_is_busy,
	windows_open,
	windows_refresh_open,
	windows_close,
	windows_refresh_close,
	windows_read,
	windows_write,
	windows_sync,
	windows_sync_fast,
	windows_check,
	windows_probe_all,
	NULL,
	NULL
};

static PedDiskArchOps windows_disk_ops = {
	.partition_get_path =	windows_partition_get_path,
	.partition_is_busy =	windows_partition_is_busy,
	.disk_commit =		windows_disk_commit
};

PedArchitecture ped_windows_arch = {
	.dev_ops =	&windows_dev_ops,
	.disk_ops =	&windows_disk_ops
};
