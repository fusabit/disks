//! Runs `diskutil` and `hdiutil` for discovery. Only the read-only
//! `diskutil list`, `diskutil info` and `hdiutil info` queries can be
//! expressed here: there is no way to pass arbitrary arguments.

use std::collections::HashMap;
use std::process::Command;

use fusabit_core::Inventory;

use super::plist_types::DiskutilInfo;
use super::{build_inventory, ids_needing_info, parse_hdiutil_info, parse_info, parse_list, Error};

const DISKUTIL: &str = "/usr/sbin/diskutil";
const HDIUTIL: &str = "/usr/bin/hdiutil";

/// The only discovery invocations this module makes.
enum ReadOnlyQuery<'a> {
    List,
    Info(&'a str),
    /// `hdiutil info`: which disk images are attached, and from which file.
    Images,
}

/// `disk<N>` optionally followed by `s<N>` groups, e.g. `disk4s2`,
/// `disk3s1s1`. Anything else is rejected before reaching diskutil.
pub fn is_valid_device_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("disk") else {
        return false;
    };
    let mut parts = rest.split('s');
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_some_and(all_digits) && parts.all(all_digits)
}

fn run(query: ReadOnlyQuery<'_>) -> Result<Vec<u8>, Error> {
    let (program, args): (&str, Vec<&str>) = match query {
        ReadOnlyQuery::List => (DISKUTIL, vec!["list", "-plist"]),
        ReadOnlyQuery::Info(id) => {
            if !is_valid_device_id(id) {
                return Err(Error::InvalidDeviceId(id.to_string()));
            }
            (DISKUTIL, vec!["info", "-plist", id])
        }
        ReadOnlyQuery::Images => (HDIUTIL, vec!["info", "-plist"]),
    };
    let started = std::time::Instant::now();
    let out = Command::new(program).args(&args).output()?;
    if std::env::var_os("FUSABIT_TIMING").is_some() {
        eprintln!(
            "fusabit:   {program} {} took {:?}",
            args.join(" "),
            started.elapsed()
        );
    }
    if !out.status.success() {
        return Err(Error::Command {
            args: format!("{program} {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(out.stdout)
}

/// List all disks, partitions and APFS volumes. Read-only.
///
/// If `diskutil info` fails for one device, that device is still listed
/// with fewer details (and is treated as protected).
pub fn discover() -> Result<Inventory, Error> {
    let started = std::time::Instant::now();
    // `hdiutil info` runs alongside the diskutil queries.
    let (list, images) = std::thread::scope(|scope| {
        let images = scope.spawn(image_paths);
        let list = run(ReadOnlyQuery::List).and_then(|b| parse_list(&b));
        (list, images.join().unwrap_or_default())
    });
    let list = list?;
    let ids = ids_needing_info(&list);
    let infos = query_infos_in_parallel(&ids);
    let inventory = build_inventory(&list, &infos, &images);
    if std::env::var_os("FUSABIT_TIMING").is_some() {
        eprintln!("fusabit: discovery took {:?}", started.elapsed());
    }
    Ok(inventory)
}

/// Fast first look: `diskutil list` and `hdiutil info` only (tens of
/// milliseconds), without the per-device `diskutil info` queries, which can
/// take seconds while a sleeping USB drive wakes up. Without those details
/// every disk's location is unknown, so every disk is protected; the result
/// is marked `details_pending` and must be followed by [`discover`].
pub fn discover_quick() -> Result<Inventory, Error> {
    let (list, images) = std::thread::scope(|scope| {
        let images = scope.spawn(image_paths);
        let list = run(ReadOnlyQuery::List).and_then(|b| parse_list(&b));
        (list, images.join().unwrap_or_default())
    });
    let mut inventory = build_inventory(&list?, &HashMap::new(), &images);
    inventory.details_pending = true;
    Ok(inventory)
}

/// Attached disk images by whole-disk id. Failure only loses the names.
fn image_paths() -> HashMap<String, String> {
    match run(ReadOnlyQuery::Images).and_then(|b| parse_hdiutil_info(&b)) {
        Ok(info) => info.image_paths(),
        Err(e) => {
            eprintln!("fusabit: hdiutil info: {e}");
            HashMap::new()
        }
    }
}

/// How many `diskutil info` processes may run at the same time.
const MAX_PARALLEL_QUERIES: usize = 8;

/// Runs the read-only `diskutil info` queries on a few threads. Each query
/// is independent, so order does not matter; results are keyed by id.
fn query_infos_in_parallel(ids: &[String]) -> HashMap<String, DiskutilInfo> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let chunk = ids.len().div_ceil(MAX_PARALLEL_QUERIES);
    std::thread::scope(|scope| {
        let workers: Vec<_> = ids
            .chunks(chunk)
            .map(|batch| {
                scope.spawn(move || {
                    batch
                        .iter()
                        .filter_map(|id| {
                            match run(ReadOnlyQuery::Info(id)).and_then(|b| parse_info(&b)) {
                                Ok(info) => Some((id.clone(), info)),
                                Err(e) => {
                                    eprintln!("fusabit: diskutil info {id}: {e}");
                                    None
                                }
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    })
}
