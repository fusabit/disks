//! Runs `diskutil`. Only the read-only `list` and `info` subcommands can be
//! expressed here: there is no way to pass arbitrary arguments.

use std::collections::HashMap;
use std::process::Command;

use fusabit_core::Inventory;

use super::plist_types::DiskutilInfo;
use super::{build_inventory, ids_needing_info, parse_info, parse_list, Error};

const DISKUTIL: &str = "/usr/sbin/diskutil";

/// The only diskutil invocations this program makes.
enum ReadOnlyQuery<'a> {
    List,
    Info(&'a str),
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
    let args: Vec<&str> = match query {
        ReadOnlyQuery::List => vec!["list", "-plist"],
        ReadOnlyQuery::Info(id) => {
            if !is_valid_device_id(id) {
                return Err(Error::InvalidDeviceId(id.to_string()));
            }
            vec!["info", "-plist", id]
        }
    };
    let out = Command::new(DISKUTIL).args(&args).output()?;
    if !out.status.success() {
        return Err(Error::Command {
            args: args.join(" "),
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
    let list = parse_list(&run(ReadOnlyQuery::List)?)?;
    let ids = ids_needing_info(&list);
    let infos = query_infos_in_parallel(&ids);
    Ok(build_inventory(&list, &infos))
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
