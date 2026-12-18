use super::*;
use crate::identify::identify;
use crate::identify::tests as tests_support;

#[test]
fn a_request_line_round_trips() {
    let r = ReadRequest {
        disk: 3,
        start: 1 << 20,
    };
    assert_eq!(r.line(), "fusabit-reader 1 3 1048576\n");
    assert_eq!(parse_request(r.line().as_bytes()), Ok(r));
    assert_eq!(
        parse_request(b"fusabit-reader 1 0 0\n"),
        Ok(ReadRequest { disk: 0, start: 0 })
    );
}

#[test]
fn anything_but_the_exact_request_is_refused() {
    let bad: &[&[u8]] = &[
        b"",
        b"fusabit-reader 1 3 1048576",         // no newline
        b"fusabit-reader 1 3 1048576\n\n",     // something after it
        b"fusabit-reader 1 3 1048576\nmore\n", // a second line
        b"fusabit-reader 1 3 1048576\r\n",     // CR
        b"fusabit-reader 2 3 1048576\n",       // other version
        b"fusabit-reader 1 3\n",               // three words
        b"fusabit-reader 1 3 1048576 x\n",     // five words
        b"fusabit-reader  1 3 1048576\n",      // two spaces
        b"fusabit-reader 1 -3 1048576\n",      // sign
        b"fusabit-reader 1 +3 1048576\n",
        b"fusabit-reader 1 03 1048576\n",             // leading zero
        b"fusabit-reader 1 3 1048577\n",              // not on a sector
        b"fusabit-reader 1 4096 1048576\n",           // disk number too high
        b"fusabit-reader 1 3 99999999999999999999\n", // overflows
        b"fusabit-reader 1 3 18446744073709551104\n", // above i64::MAX
        b"FUSABIT-READER 1 3 1048576\n",
        b"fusabit-reader 1 \\\\.\\PhysicalDrive3 0\n",
        b"fusabit-reader 1 3 0x100000\n",
        b"fusabit-reader 1 3 1048576\0\n",
        "fusabit-reader 1 ٣ 1048576\n".as_bytes(), // non-ASCII digit
    ];
    for b in bad {
        assert!(
            parse_request(b).is_err(),
            "{:?} was accepted",
            String::from_utf8_lossy(b)
        );
    }
    let long = format!("fusabit-reader 1 3 {}\n", "1".repeat(60));
    assert!(parse_request(long.as_bytes()).is_err());
}

#[test]
fn the_pipe_lets_no_client_create_an_instance_and_no_network_logon_in() {
    // FILE_APPEND_DATA (= FILE_CREATE_PIPE_INSTANCE, 0x4) must not be
    // granted to users; GENERIC_* never to them either.
    let iu = PIPE_SDDL.split(")(").find(|a| a.ends_with("IU)")).unwrap();
    let mask =
        u32::from_str_radix(iu.split(";;").nth(1).unwrap().trim_start_matches("0x"), 16).unwrap();
    assert_eq!(mask & 0x4, 0);
    assert_eq!(mask & 0xF000_0000, 0);
    assert_eq!(mask, 0x0012_0083);
    assert!(PIPE_SDDL.starts_with("D:P(D;;GA;;;NU)"));
    assert!(
        !PIPE_SDDL.contains(";;;WD)")
            && !PIPE_SDDL.contains(";;;AU)")
            && !PIPE_SDDL.contains(";;;AN)")
    );
}

#[test]
fn an_ext4_answer_fills_in_the_partition() {
    let head = tests_support::ext_head("linux", 0x40 | 0x200, 262_144, 200_000);
    let a = ReadAnswer::found(identify(&head), 1 << 30);
    assert_eq!(a.fs.as_deref(), Some("ext4"));
    assert_eq!(a.label.as_deref(), Some("linux"));
    let mut p = tests_support::unknown(1 << 30);
    assert!(apply_answer(&mut p, &a));
    assert_eq!(p.fs, FsKind::Ext4);
    assert_eq!(p.display_name, "linux");
    assert!(!p.details_need_admin);
    assert!(p.resize_limits.is_some_and(|l| l.estimated));
}

#[test]
fn an_answer_about_another_size_a_refusal_or_unknown_changes_nothing() {
    let head = tests_support::ext_head("linux", 0x40, 1000, 10);
    let mut p = tests_support::unknown(1 << 30);
    let before = p.clone();
    // Another size: the table changed between the scans.
    assert!(!apply_answer(
        &mut p,
        &ReadAnswer::found(identify(&head), 1 << 29)
    ));
    // A refusal.
    assert!(!apply_answer(
        &mut p,
        &ReadAnswer::refused("no partition starts there")
    ));
    // Nothing recognised, or a key core doesn't know, or Unknown itself.
    assert!(!apply_answer(
        &mut p,
        &ReadAnswer::found(identify(&[0u8; 4096]), 1 << 30)
    ));
    for key in ["btrfs-but-not-really", "unknown", "unallocated"] {
        let a = ReadAnswer {
            fs: Some(key.into()),
            ..ReadAnswer::found(Default::default(), 1 << 30)
        };
        assert!(!apply_answer(&mut p, &a), "{key}");
    }
    // Another protocol version.
    let mut a = ReadAnswer::found(identify(&head), 1 << 30);
    a.version = 2;
    assert!(!apply_answer(&mut p, &a));
    assert_eq!(p, before);
    // A partition that is not unread (Windows read it, or it is locked).
    let mut locked = tests_support::unknown(1 << 30);
    locked.locked = Some("Windows needs it.".into());
    assert!(!apply_answer(
        &mut locked,
        &ReadAnswer::found(identify(&head), 1 << 30)
    ));
}

#[test]
fn labels_lose_control_characters_and_are_bounded() {
    let a = ReadAnswer::found(
        Found {
            fs: Some(FsKind::Ext4),
            name: Some(format!("a\u{1b}[31mb\n{}", "x".repeat(400))),
            used: None,
        },
        1,
    );
    let l = a.label.unwrap();
    assert!(l.starts_with("a[31mb"));
    assert!(!l.chars().any(char::is_control));
    assert_eq!(l.chars().count(), MAX_LABEL_CHARS);
}

#[test]
fn answers_are_plain_json_with_no_other_fields() {
    let a = ReadAnswer::found(
        Found {
            fs: Some(FsKind::HfsPlus),
            name: None,
            used: Some(4096),
        },
        1 << 20,
    );
    let json = serde_json::to_string(&a).unwrap();
    assert_eq!(
        json,
        r#"{"version":1,"fs":"hfsplus","label":null,"size":1048576,"used":4096,"error":null}"#
    );
    assert!(serde_json::from_str::<ReadAnswer>(
        r#"{"version":1,"fs":null,"label":null,"size":1,"used":null,"error":null,"path":"C:\\"}"#
    )
    .is_err());
}

#[test]
fn the_app_asks_for_no_more_than_the_pipe_grants_users() {
    let users = PIPE_SDDL
        .split('(')
        .find(|ace| ace.starts_with("A;") && ace.ends_with(";;;IU)"))
        .and_then(|ace| ace.split(';').nth(2))
        .and_then(|m| u32::from_str_radix(m.trim_start_matches("0x"), 16).ok())
        .expect("an allow entry for interactive users");
    assert_eq!(
        CLIENT_ACCESS & !users,
        0,
        "{CLIENT_ACCESS:#x} vs {users:#x}"
    );
    // Read data, write data, read attributes, synchronize: no generic
    // rights (GENERIC_READ | GENERIC_WRITE was refused by Windows).
    assert_eq!(CLIENT_ACCESS, 0x1 | 0x2 | 0x80 | 0x0010_0000);
}

#[test]
fn every_rejected_answer_says_why() {
    let head = tests_support::ext_head("linux", 0x40, 1000, 10);
    let p = tests_support::unknown(1 << 30);
    let why = |a: &ReadAnswer| answer_verdict(&p, a).unwrap_err();
    assert!(why(&ReadAnswer::found(identify(&head), 1 << 29)).contains("536870912 bytes"));
    assert!(why(&ReadAnswer::refused("no partition starts there"))
        .contains("refused: no partition starts there"));
    assert!(why(&ReadAnswer::found(identify(&[0u8; 4096]), 1 << 30)).contains("no file system"));
    let mut a = ReadAnswer::found(identify(&head), 1 << 30);
    a.version = 2;
    assert!(why(&a).contains("version 2"));
    assert_eq!(
        answer_verdict(&p, &ReadAnswer::found(identify(&head), 1 << 30)),
        Ok(FsKind::Ext4)
    );
}
