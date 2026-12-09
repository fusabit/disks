use super::*;
use crate::ResizeLimits;

fn disk(bus: &str, virt: bool) -> Disk {
    let mut d = crate::ops::tests::test_image();
    d.bus = Some(bus.into());
    d.is_virtual = virt;
    d.image_path = None;
    d
}

fn move_op(d: &Disk, by: u64) -> Operation {
    let p = &d.partitions[1];
    Operation::ResizePartition {
        disk: d.id.clone(),
        partition: p.id.clone(),
        offset: p.offset,
        size: p.size,
        new_start: Some(p.offset.unwrap() + by),
    }
}

#[test]
fn moves_take_time_by_space_in_use_and_bus() {
    let mut d = disk("USB", false);
    d.partitions[1].size = 100_000 * MIB;
    d.partitions[1].resize_limits = Some(ResizeLimits {
        min: 100 * MIB,
        max: 0,
        ..Default::default()
    });
    let nearly_empty = step(&move_op(&d, 64 * MIB), &d);
    d.partitions[1].resize_limits = Some(ResizeLimits {
        min: 80_000 * MIB,
        max: 0,
        ..Default::default()
    });
    let full = step(&move_op(&d, 64 * MIB), &d);
    assert!(nearly_empty.max < 180, "{nearly_empty:?}");
    assert!(
        full.min > 10 * nearly_empty.min && full.max > 3600,
        "{full:?}"
    );
    // Unknown use: the whole partition counts.
    d.partitions[1].resize_limits = None;
    d.partitions[1].free_space = None;
    assert!(step(&move_op(&d, 64 * MIB), &d).max >= full.max);
    // A disk image is much faster than USB.
    let mut img = disk("Disk Image", true);
    img.partitions[1] = d.partitions[1].clone();
    img.partitions[1].resize_limits = Some(ResizeLimits {
        min: 80_000 * MIB,
        max: 0,
        ..Default::default()
    });
    assert!(step(&move_op(&img, 64 * MIB), &img).max < full.max / 5);
}

#[test]
fn estimates_read_as_plain_words() {
    assert_eq!(describe(Estimate { min: 3, max: 40 }), "less than a minute");
    assert_eq!(
        describe(Estimate { min: 30, max: 200 }),
        "about 30 seconds to 4 minutes"
    );
    assert_eq!(
        describe(Estimate { min: 120, max: 540 }),
        "about 2 to 9 minutes"
    );
    assert_eq!(
        describe(Estimate {
            min: 600,
            max: 7200
        }),
        "about 10 minutes to 2 hours"
    );
    assert_eq!(describe(Estimate { min: 61, max: 61 }), "about 61 seconds");
}
