use super::*;
use std::cell::Cell;

#[test]
fn startup_opens_the_selected_guid_once_and_leaves_a_ready_session() -> Result<()> {
    let (server, worker) = test_pair()?;
    let guid = VolumeGuid::parse(GUID)?;
    let handle = thread::spawn(move || -> Result<()> {
        let metadata = initialize(&worker, b'Q', &guid, resolve, |mount| {
            assert_eq!(mount, format!(r"\\?\Volume{{{GUID}}}"));
            Ok(mock())
        })?;
        serve(worker, DRIVE, guid, metadata, resolve)
    });
    windows::handshake(
        &server,
        b'Q',
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(3),
    )?;
    let mut client = mock_client(server)?;
    assert_eq!(client.capture()?, CURSOR);
    drop(client);
    handle.join().unwrap()
}

#[test]
fn startup_authenticates_before_open_and_reports_only_the_stage_and_code() -> Result<()> {
    for replaced in [false, true] {
        let (server, worker) = test_pair()?;
        let guid = VolumeGuid::parse(GUID)?;
        let handle = thread::spawn(move || {
            let resolve = |_| VolumeGuid::parse(if replaced { OTHER_GUID } else { GUID });
            initialize(&worker, b'Q', &guid, resolve, |mount| -> Result<Mock> {
                assert!(!replaced);
                assert_eq!(mount, format!(r"\\?\Volume{{{GUID}}}"));
                Err(std::io::Error::from_raw_os_error(5))
                    .with_context(|| format!("private {mount}"))
            })
            .is_err()
        });
        let error = windows::handshake(
            &server,
            b'Q',
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap_err();
        assert!(handle.join().unwrap());
        if replaced {
            assert!(error.to_string().contains("verify the selected volume"));
        } else {
            assert!(error.to_string().contains("open the NTFS volume"));
            assert!(error.to_string().contains("access denied (Win32 5)"));
        }
        assert!(!format!("{error:#}").contains(GUID));
    }
    Ok(())
}

#[test]
fn a_mismatched_startup_request_never_opens_a_volume() -> Result<()> {
    let (server, worker) = test_pair()?;
    let guid = VolumeGuid::parse(GUID)?;
    server.send(&Packet::Hello(b'Z'), &AtomicBool::new(false))?;
    assert!(
        initialize(
            &worker,
            b'Q',
            &guid,
            |_| panic!("wrong letter"),
            |_| -> Result<Mock> { panic!("unexpected open") }
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn recovery_signals_are_withheld_when_the_mapping_changes() -> Result<()> {
    let cancel = AtomicBool::new(false);
    for tree in [true, false] {
        let mut metadata = mock();
        metadata.read = |_, _, _| Err(TreeChanged.into());
        metadata.changed = |_, _, _, _| Err(JournalChurn::DirectoryReused.into());
        let (mut client, worker) = session_with(metadata, replace_after(2, false))?;
        let error = if tree {
            client
                .read(&cancel, &mut |_| panic!("unexpected entry"))
                .unwrap_err()
        } else {
            client.changed(CURSOR, CURSOR, &cancel).unwrap_err()
        };
        assert!(!error.is::<TreeChanged>() && !error.is::<JournalUnavailable>());
        assert!(client.pipe.is_none());
        assert!(worker.join().unwrap().is_err());
    }
    Ok(())
}

// Model a persistent reassignment or removal at a specific verification point.
fn replace_after(checks: usize, removed: bool) -> impl Fn(u8) -> Result<VolumeGuid> {
    let remaining = Cell::new(checks);
    move |letter| {
        assert_eq!(letter, b'Q');
        if remaining.get() > 0 {
            remaining.set(remaining.get() - 1);
            VolumeGuid::parse(GUID)
        } else if removed {
            bail!("volume unavailable")
        } else {
            VolumeGuid::parse(OTHER_GUID)
        }
    }
}

#[test]
fn replacement_during_consent_prevents_the_handshake() -> Result<()> {
    for removed in [false, true] {
        let (server, worker) = test_pair()?;
        let guid = VolumeGuid::parse(GUID)?;
        let handle =
            thread::spawn(move || serve(worker, DRIVE, guid, mock(), replace_after(0, removed)));
        let result = server.receive(
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(3),
        );
        drop(server);
        assert!(handle.join().unwrap().is_err());
        assert_eq!(result?, Packet::Failure(Stage::VerifyVolume, 0));
    }
    Ok(())
}

#[test]
fn replacement_between_commands_never_reaches_the_provider() -> Result<()> {
    for removed in [false, true] {
        let mut metadata = mock();
        metadata.read = |_, _, _| panic!("opened replacement drive");
        // Hello and both checks of the first capture succeed.
        let (mut client, worker) = session_with(metadata, replace_after(3, removed))?;
        assert_eq!(client.capture()?, CURSOR);
        let error = client
            .read(&AtomicBool::new(false), &mut |_| panic!("unexpected entry"))
            .unwrap_err();
        assert!(!error.is::<JournalUnavailable>());
        assert!(client.pipe.is_none());
        assert!(worker.join().unwrap().is_err());
    }
    Ok(())
}

#[test]
fn replacement_during_a_request_withholds_data_and_fallback() -> Result<()> {
    let cancel = AtomicBool::new(false);
    for removed in [false, true] {
        for command in [
            Packet::Capture,
            Packet::Changed(CURSOR, CURSOR),
            Packet::Read,
            Packet::ReadMany(vec![17]),
            Packet::ReadMany(vec![]),
        ] {
            // Hello and the pre-operation check succeed. The first packet
            // after that would contain a checkpoint, IDs, a batch, or End.
            let (mut client, worker) = session_with(mock(), replace_after(2, removed))?;
            let error = match command {
                Packet::Capture => client.capture().unwrap_err(),
                Packet::Changed(a, b) => client.changed(a, b, &cancel).unwrap_err(),
                Packet::Read => client
                    .read(&cancel, &mut |_| panic!("unexpected entry"))
                    .unwrap_err(),
                Packet::ReadMany(ids) => client.read_many(&ids, &cancel).unwrap_err(),
                _ => unreachable!(),
            };
            assert!(!error.is::<JournalUnavailable>());
            assert!(client.pipe.is_none());
            assert!(worker.join().unwrap().is_err());
        }
        let mut metadata = mock();
        metadata.capture = |_, _| Err(JournalUnavailable.into());
        let (mut client, worker) = session_with(metadata, replace_after(2, removed))?;
        assert!(!client.capture().unwrap_err().is::<JournalUnavailable>());
        assert!(client.pipe.is_none());
        assert!(worker.join().unwrap().is_err());
    }
    Ok(())
}

#[test]
fn streaming_stops_before_any_unverified_batch_or_completion() -> Result<()> {
    // Hello, pre-read, first batch, second batch, partial batch, End.
    for (checks, expected) in [(3, MAX_ENTRIES), (4, 2 * MAX_ENTRIES), (5, COUNT)] {
        let (mut client, worker) = session_with(mock(), replace_after(checks, false))?;
        let mut seen = 0;
        let result = client.read(&AtomicBool::new(false), &mut |_| {
            seen += 1;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(seen, expected);
        assert!(client.pipe.is_none());
        assert!(worker.join().unwrap().is_err());
    }
    Ok(())
}

#[test]
fn stable_guid_cannot_mask_a_changed_ntfs_serial() -> Result<()> {
    let mut metadata = mock();
    metadata.capture = |device, _| {
        let previous = *device;
        *device = if previous == DRIVE {
            "reset"
        } else {
            "replaced"
        };
        Ok(match previous {
            DRIVE => CURSOR,
            "reset" => Cursor {
                journal_id: 0,
                ..CURSOR
            },
            _ => Cursor {
                serial: 9,
                ..CURSOR
            },
        })
    };
    let (mut client, worker) = session(metadata)?;
    assert_eq!(client.capture()?, CURSOR);
    assert_eq!(client.capture()?.journal_id, 0);
    assert!(!client.capture().unwrap_err().is::<JournalUnavailable>());
    assert!(client.pipe.is_none());
    assert!(worker.join().unwrap().is_err());
    Ok(())
}

#[test]
fn changed_rejects_an_interval_for_a_different_volume() -> Result<()> {
    let mut metadata = mock();
    metadata.changed = |_, _, _, _| panic!("unexpected volume serial");
    let (mut client, worker) = session(metadata)?;
    assert_eq!(client.capture()?, CURSOR);
    let other = Cursor {
        serial: 9,
        ..CURSOR
    };
    let error = client
        .changed(other, other, &AtomicBool::new(false))
        .unwrap_err();
    assert!(!error.is::<JournalUnavailable>());
    assert!(client.pipe.is_none());
    assert!(worker.join().unwrap().is_err());
    Ok(())
}

#[test]
fn a_client_only_remap_blocks_the_request() -> Result<()> {
    let mut metadata = mock();
    metadata.capture = |_, _| panic!("request crossed remapped client drive");
    let (mut client, worker) = session(metadata)?;
    client.resolve = |_| bail!("volume unavailable");
    let error = client.capture().unwrap_err();
    assert_eq!(error.to_string(), "volume unavailable");
    assert!(client.pipe.is_none());
    worker.join().unwrap()
}

#[test]
fn a_queued_batch_is_discarded_if_the_client_mapping_changes() -> Result<()> {
    let (mut client, worker) = session(mock())?;
    // The worker still sees the approved volume. The client sees it before
    // sending the request and when receiving the first batch, then loses it.
    client.resolve = |letter| {
        thread_local!(static CHECKS: Cell<u8> = const { Cell::new(0) });
        CHECKS.set(CHECKS.get() + 1);
        if CHECKS.get() <= 2 {
            resolve(letter)
        } else {
            VolumeGuid::parse(OTHER_GUID)
        }
    };
    let mut seen = 0;
    let error = client
        .read(&AtomicBool::new(false), &mut |_| {
            seen += 1;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "The selected volume changed");
    assert_eq!(seen, MAX_ENTRIES);
    assert!(client.pipe.is_none());
    let _ = worker.join().unwrap();
    Ok(())
}
