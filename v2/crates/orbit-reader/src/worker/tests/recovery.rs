use super::*;
use std::io;
use windows_sys::Win32::Foundation::{ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE};

const PRIVATE: &str = r"C:\private\diagnostic.txt: slot 24753, contents";

fn private_os_error(code: u32) -> anyhow::Error {
    anyhow::Error::new(io::Error::from_raw_os_error(code as i32)).context(PRIVATE)
}

fn redacted(error: &anyhow::Error) -> String {
    let detail = format!("{error:#}");
    assert!(detail.len() < 256 && !detail.contains("private") && !detail.contains("24753"));
    error.to_string()
}

#[test]
fn changed_reports_each_churn_reason_and_preserves_the_approved_session() -> Result<()> {
    let mut metadata = mock();
    metadata.changed = |state, _, _, _| {
        let (next, reason) = match *state {
            DRIVE => ("limit", JournalChurn::Trimmed),
            "limit" => ("reuse", JournalChurn::TooManyChanges),
            "reuse" => ("expired", JournalChurn::DirectoryReused),
            "expired" => {
                *state = DRIVE;
                return Err(private_os_error(ERROR_JOURNAL_ENTRY_DELETED));
            }
            _ => unreachable!(),
        };
        *state = next;
        Err(anyhow::Error::new(reason).context(PRIVATE))
    };
    let (mut client, worker) = session(metadata)?;
    let cancel = AtomicBool::new(false);
    for reason in [
        JournalChurn::Trimmed,
        JournalChurn::TooManyChanges,
        JournalChurn::DirectoryReused,
        JournalChurn::Trimmed,
    ] {
        let error = client.changed(CURSOR, CURSOR, &cancel).unwrap_err();
        assert_eq!(error.downcast_ref::<JournalChurn>(), Some(&reason));
        assert!(error.is::<JournalUnavailable>());
        assert_eq!(redacted(&error), reason.to_string());
    }
    assert_eq!(client.capture()?, CURSOR);
    client.read(&cancel, &mut |_| Ok(()))?;
    drop(client);
    worker.join().unwrap()
}

#[test]
fn parser_diagnostics_are_specific_redacted_and_terminal() -> Result<()> {
    use orbit_core::InvalidJournal;
    let mut metadata = mock();
    metadata.changed = |_, _, _, _| Err(anyhow::Error::new(InvalidJournal::Order).context(PRIVATE));
    let (mut client, worker) = session(metadata)?;
    let error = client
        .changed(CURSOR, CURSOR, &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(redacted(&error), InvalidJournal::Order.to_string());
    assert!(!error.is::<JournalUnavailable>() && !error.is::<JournalChurn>());
    assert!(client.pipe.is_none());
    assert!(worker.join().unwrap().is_err());
    Ok(())
}

#[test]
fn invalid_provider_slots_are_terminal_and_redacted() -> Result<()> {
    let mut metadata = mock();
    metadata.changed = |_, _, _, _| Ok(vec![slot(24753), slot(24753)]);
    let (mut client, worker) = session(metadata)?;
    let error = client
        .changed(CURSOR, CURSOR, &AtomicBool::new(false))
        .unwrap_err();
    assert!(redacted(&error).contains("validate the NTFS USN journal changes"));
    assert!(!error.is::<JournalUnavailable>() && !error.is::<JournalChurn>());
    assert!(client.pipe.is_none());
    assert!(worker.join().unwrap().is_err());
    Ok(())
}

#[test]
fn journal_and_mft_results_cannot_complete_each_others_requests() -> Result<()> {
    let cancel = AtomicBool::new(false);
    let (server, worker) = test_pair()?;
    let mut client = mock_client(server)?;
    worker.send(&Packet::Entries(vec![entry(42)]), &cancel)?;
    assert!(client.changed(CURSOR, CURSOR, &cancel).is_err());
    assert!(client.pipe.is_none());

    let (server, worker) = test_pair()?;
    let mut client = mock_client(server)?;
    worker.send(&Packet::Slots(vec![slot(42)]), &cancel)?;
    assert!(client.read_many(&[42], &cancel).is_err());
    assert!(client.pipe.is_none());
    Ok(())
}

#[test]
fn truncated_evidence_or_missing_end_never_completes_a_targeted_read() -> Result<()> {
    for journal in [true, false] {
        let (server, worker) = test_pair()?;
        let mut client = mock_client(server)?;
        let handle = thread::spawn(move || -> Result<()> {
            let cancel = AtomicBool::new(false);
            let command = worker.response(&cancel)?;
            if journal {
                assert_eq!(command, Packet::Changed(CURSOR, CURSOR));
                worker.send_truncated(&Packet::Slots(vec![slot(42), slot(43)]), &cancel)
            } else {
                assert_eq!(command, Packet::ReadMany(vec![42, 43]));
                worker.send(&Packet::Entries(vec![entry(42)]), &cancel)?;
                worker.send_truncated(&Packet::End, &cancel)
            }
        });
        let cancel = AtomicBool::new(false);
        let error = if journal {
            client.changed(CURSOR, CURSOR, &cancel).unwrap_err()
        } else {
            client.read_many(&[42, 43], &cancel).unwrap_err()
        };
        assert!(!error.is::<TreeChanged>() && !error.is::<JournalUnavailable>());
        assert!(client.pipe.is_none());
        handle.join().unwrap()?;
    }
    Ok(())
}

#[test]
fn missing_journal_is_distinct_from_bad_data_or_access_denied() -> Result<()> {
    let mut metadata = mock();
    metadata.capture = |_, _| Err(private_os_error(ERROR_JOURNAL_NOT_ACTIVE));
    let (mut client, worker) = session(metadata)?;
    let error = client.capture().unwrap_err();
    assert!(error.is::<JournalUnavailable>() && !error.is::<JournalChurn>());
    let message = redacted(&error);
    assert!(message.contains("no active") && message.contains("Win32 1179"));
    assert!(client.pipe.is_some());
    drop(client);
    worker.join().unwrap()?;

    for is_capture in [true, false] {
        for io in [false, true] {
            let mut metadata = mock();
            if io {
                metadata.capture = |_, _| Err(private_os_error(5));
                metadata.changed = |_, _, _, _| Err(private_os_error(5));
            } else {
                metadata.capture = |_, _| bail!(PRIVATE);
                metadata.changed = |_, _, _, _| bail!(PRIVATE);
            }
            let (mut client, worker) = session(metadata)?;
            let error = if is_capture {
                client.capture().unwrap_err()
            } else {
                client
                    .changed(CURSOR, CURSOR, &AtomicBool::new(false))
                    .unwrap_err()
            };
            assert!(!error.is::<JournalUnavailable>() && !error.is::<JournalChurn>());
            let message = redacted(&error);
            assert!(message.contains("USN journal"));
            assert_eq!(message.contains("access denied (Win32 5)"), io);
            assert!(client.pipe.is_none());
            assert!(worker.join().unwrap().is_err());
        }
    }
    Ok(())
}

#[test]
fn verified_tree_change_discards_unsent_tail_and_allows_a_complete_new_scan() -> Result<()> {
    let mut metadata = mock();
    metadata.read = |state, _, emit| {
        if *state == DRIVE {
            for id in 0..COUNT {
                emit(entry(id as i64))?;
            }
            *state = "retry";
            return Err(anyhow::Error::new(TreeChanged).context(PRIVATE));
        }
        assert_eq!(*state, "retry");
        emit(entry(42))
    };
    metadata.capture = |_, _| Ok(CURSOR);
    let (mut client, worker) = session(metadata)?;
    let cancel = AtomicBool::new(false);
    let mut seen = 0;
    let error = client
        .read(&cancel, &mut |_| {
            seen += 1;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(seen, 2 * MAX_ENTRIES);
    assert!(error.is::<TreeChanged>() && !error.is::<JournalUnavailable>());
    assert_eq!(redacted(&error), TreeChanged.to_string());
    assert_eq!(client.capture()?, CURSOR);
    let mut retry = Vec::new();
    client.read(&cancel, &mut |record| {
        retry.push(record);
        Ok(())
    })?;
    assert_eq!(retry, [entry(42)]);
    drop(client);
    worker.join().unwrap()
}

#[test]
fn read_many_can_signal_tree_change_but_io_failure_is_terminal() -> Result<()> {
    let mut metadata = mock();
    metadata.read_many = |_, _, _| Err(anyhow::Error::new(TreeChanged).context(PRIVATE));
    let (mut client, worker) = session(metadata)?;
    let cancel = AtomicBool::new(false);
    let error = client.read_many(&[42], &cancel).unwrap_err();
    assert!(error.is::<TreeChanged>());
    assert_eq!(redacted(&error), TreeChanged.to_string());
    client.read(&cancel, &mut |_| Ok(()))?;
    drop(client);
    worker.join().unwrap()?;

    let mut metadata = mock();
    metadata.read_many = |_, _, _| Err(private_os_error(1117));
    let (mut client, worker) = session(metadata)?;
    let error = client.read_many(&[42], &cancel).unwrap_err();
    let text = redacted(&error);
    assert!(text.contains("changed NTFS records") && text.contains("Win32 1117"));
    assert!(!error.is::<TreeChanged>() && !error.is::<JournalUnavailable>());
    assert!(client.pipe.is_none());
    assert!(worker.join().unwrap().is_err());
    Ok(())
}

#[test]
fn an_emitter_error_of_the_same_type_does_not_preserve_the_pipe() -> Result<()> {
    let (mut client, worker) = session(mock())?;
    assert!(
        client
            .read(&AtomicBool::new(false), &mut |_| Err(TreeChanged.into()))
            .is_err()
    );
    assert!(client.pipe.is_none());
    let _ = worker.join().unwrap();
    Ok(())
}

#[test]
fn failed_writes_cannot_be_followed_by_recovery_or_completion_frames() {
    let mut metadata = mock();
    metadata.read = |_, _, emit| {
        for id in 0..MAX_ENTRIES {
            if emit(entry(id as i64)).is_err() {
                assert!(emit(entry(42)).is_err());
                return Err(TreeChanged.into());
            }
        }
        panic!("expected a failed write")
    };
    let mut attempts = 0;
    let result = dispatch(
        &mut metadata,
        &mut None,
        Packet::Read,
        &AtomicBool::new(false),
        &mut |packet| {
            assert!(matches!(packet, Packet::Entries(_)));
            attempts += 1;
            bail!("simulated partial write")
        },
    );
    assert!(result.is_err());
    assert_eq!(attempts, 1);
}

#[test]
fn invalid_entries_fail_before_any_part_of_the_frame_is_written() -> Result<()> {
    let mut metadata = mock();
    metadata.read = |_, _, emit| {
        let mut invalid = entry(0);
        invalid.entry.name = PRIVATE.into();
        emit(invalid)
    };
    let (mut client, worker) = session(metadata)?;
    let error = client
        .read(&AtomicBool::new(false), &mut |_| panic!("unexpected entry"))
        .unwrap_err();
    assert!(redacted(&error).contains("invalid NTFS metadata"));
    assert!(client.pipe.is_none());
    assert!(worker.join().unwrap().is_err());
    Ok(())
}

#[test]
fn retry_frames_are_accepted_only_for_their_own_command() -> Result<()> {
    let cancel = AtomicBool::new(false);
    for (command, reply) in [
        (Packet::Capture, Packet::TreeChanged),
        (Packet::Changed(CURSOR, CURSOR), Packet::TreeChanged),
        (Packet::Read, Packet::JournalChurn(JournalChurn::Trimmed)),
        (
            Packet::ReadMany(vec![]),
            Packet::JournalChurn(JournalChurn::DirectoryReused),
        ),
        (
            Packet::Capture,
            Packet::JournalChurn(JournalChurn::TooManyChanges),
        ),
        (
            Packet::Changed(CURSOR, CURSOR),
            Packet::JournalUnavailable(5),
        ),
    ] {
        let (server, worker) = test_pair()?;
        let mut client = mock_client(server)?;
        worker.send(&reply, &cancel)?;
        let error = client
            .request::<()>(command, &cancel, |_| bail!("unexpected packet"))
            .unwrap_err();
        assert!(!error.is::<TreeChanged>() && !error.is::<JournalUnavailable>());
        assert!(client.pipe.is_none());
    }
    Ok(())
}

#[test]
fn a_transport_error_after_a_batch_never_allows_retry() -> Result<()> {
    let (server, worker) = test_pair()?;
    let mut client = mock_client(server)?;
    let cancel = AtomicBool::new(false);
    let handle = thread::spawn(move || -> Result<()> {
        let cancel = AtomicBool::new(false);
        assert_eq!(worker.response(&cancel)?, Packet::Read);
        worker.send(&Packet::Entries(vec![entry(2)]), &cancel)?;
        worker.send_truncated(&Packet::TreeChanged, &cancel)
    });
    let mut seen = 0;
    let error = client
        .read(&cancel, &mut |_| {
            seen += 1;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(seen, 1);
    assert!(!error.is::<TreeChanged>() && !error.is::<JournalUnavailable>());
    assert!(client.pipe.is_none());
    handle.join().unwrap()
}
