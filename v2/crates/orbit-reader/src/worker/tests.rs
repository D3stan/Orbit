use super::*;
use crate::{Client, protocol::MAX_IDS, windows::test_pair};
use std::thread;

const DRIVE: &str = "Q:";
const CURSOR: Cursor = Cursor {
    journal_id: u64::MAX,
    next_usn: 1234,
    serial: 8,
};
const COUNT: usize = 2 * MAX_ENTRIES + 1;

fn entry(id: i64) -> Entry {
    Entry {
        id,
        parent_id: 5,
        name: "日".repeat(255),
        is_directory: false,
        size: 14,
        allocated: 0,
        modified_utc: 90,
        reparse: false,
    }
}

fn mock() -> Metadata {
    Metadata {
        capture: |drive| {
            assert_eq!(drive, DRIVE);
            Ok(CURSOR)
        },
        changed: |drive, from, to, _| {
            assert_eq!(drive, DRIVE);
            assert_eq!(from, CURSOR);
            assert_eq!(to, CURSOR);
            Ok((0..MAX_IDS as i64).collect())
        },
        read: |drive, _, emit| {
            assert_eq!(drive, DRIVE);
            for i in 0..COUNT {
                emit(entry(i as i64))?;
            }
            Ok(())
        },
        read_many: |drive, ids, _| {
            assert_eq!(drive, DRIVE);
            Ok(ids.iter().copied().take(2).map(entry).collect())
        },
    }
}

fn session(metadata: Metadata) -> Result<(Client, thread::JoinHandle<Result<()>>)> {
    let (server, worker) = test_pair()?;
    let handle = thread::spawn(move || serve(worker, DRIVE, metadata));
    let hello = server.receive(
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(3),
    )?;
    assert_eq!(hello, Packet::Hello(b'Q'));
    Ok((
        Client {
            pipe: Some(server),
            drive: DRIVE.into(),
        },
        handle,
    ))
}

#[test]
fn arguments_cannot_redirect_the_worker() {
    const NONCE: &str = "d270eaf462efc9d030c0b9f91d488a91";
    let parse = |args: &[&str]| arguments(args.iter().map(OsString::from));
    assert_eq!(
        parse(&[NONCE, "4023", "q:"]).unwrap(),
        (NONCE.into(), 4023, DRIVE.into())
    );
    for args in [
        &[NONCE, "0", DRIVE][..],
        &[NONCE, "-1", DRIVE],
        &[NONCE, "+1", DRIVE],
        &[NONCE, "4294967296", DRIVE],
        &[NONCE, "1", r"\\.\C:"],
        &[NONCE, "1", DRIVE, "C:"],
        &["00000000000000000000000000000000", "1", DRIVE],
        &[r"\\server\pipe\other", "1", DRIVE],
        &[NONCE, "1"],
        &[],
    ] {
        assert!(parse(args).is_err());
    }
}

#[test]
fn metadata_round_trips_in_bounded_batches_on_one_connection() -> Result<()> {
    let cancel = AtomicBool::new(false);
    let (mut client, worker) = session(mock())?;
    assert_eq!(client.drive(), DRIVE);
    let from = client.capture()?;
    let ids = client.changed(from, CURSOR, &cancel)?;
    assert_eq!(ids.len(), MAX_IDS);
    assert_eq!(client.read_many(&ids, &cancel)?, [entry(0), entry(1)]);
    let mut count = 0;
    client.read(&cancel, &mut |e| {
        assert_eq!(e, entry(count));
        count += 1;
        Ok(())
    })?;
    assert_eq!(count as usize, COUNT);
    assert_eq!(client.capture()?, CURSOR);
    drop(client);
    worker.join().unwrap()
}

#[test]
fn journal_failures_allow_same_session_fallback() -> Result<()> {
    let mut metadata = mock();
    metadata.capture = |_| bail!("private diagnostic");
    metadata.changed = |_, _, _, _| Ok(vec![0; MAX_IDS + 1]);
    let (mut client, worker) = session(metadata)?;
    let cancel = AtomicBool::new(false);
    assert!(
        !client
            .capture()
            .unwrap_err()
            .to_string()
            .contains("private diagnostic")
    );
    assert!(client.changed(CURSOR, CURSOR, &cancel).is_err());
    assert!(client.read_many(&[-1], &cancel).is_err());
    assert!(client.read_many(&[], &cancel)?.is_empty());
    let mut seen = 0;
    client.read(&cancel, &mut |_| {
        seen += 1;
        Ok(())
    })?;
    assert_eq!(seen, COUNT);
    drop(client);
    worker.join().unwrap()
}

#[test]
fn invalid_requests_never_reach_a_metadata_provider() -> Result<()> {
    let cancel = AtomicBool::new(false);
    let mut packets = vec![];
    let mut sink = |packet| {
        packets.push(packet);
        Ok(())
    };
    let invalid = Cursor {
        next_usn: i64::MAX,
        ..CURSOR
    };
    dispatch(
        &mock(),
        DRIVE,
        Packet::Changed(CURSOR, invalid),
        &cancel,
        &mut sink,
    )?;
    for command in [
        Packet::End,
        Packet::Hello(b'Q'),
        Packet::Ids(vec![]),
        Packet::Failure,
    ] {
        assert!(dispatch(&mock(), DRIVE, command, &cancel, &mut sink).is_err());
    }
    assert_eq!(packets, [Packet::JournalUnavailable]);
    Ok(())
}

#[test]
fn partial_consumption_and_cancellation_close_session() -> Result<()> {
    for abort in [false, true] {
        let (mut client, worker) = session(mock())?;
        let cancel = AtomicBool::new(false);
        let mut seen = 0;
        let error = client
            .read(&cancel, &mut |_| {
                seen += 1;
                if abort {
                    bail!("emitter failed");
                }
                cancel.store(true, Ordering::Release);
                Ok(())
            })
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(if abort { "emitter failed" } else { "cancelled" })
        );
        assert_eq!(seen, 1);
        assert!(client.capture().is_err());
        let _ = worker.join().unwrap();
    }
    Ok(())
}

#[test]
fn cancellation_abandons_a_pending_checkpoint_and_closes_the_pipe() -> Result<()> {
    let (server, worker) = test_pair()?;
    let mut client = Client {
        pipe: Some(server),
        drive: DRIVE.into(),
    };
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| -> Result<()> {
        let capture = scope.spawn(|| client.capture_cancellable(&cancel));
        let receive = || {
            worker.receive(
                &AtomicBool::new(false),
                Instant::now() + Duration::from_secs(3),
            )
        };
        assert_eq!(receive()?, Packet::Capture);
        cancel.store(true, Ordering::Release);
        // Withhold the reply. A cancelled capture must disconnect on its own.
        assert!(receive().is_err());
        let disconnected = !worker.connected();
        drop(worker);
        assert!(disconnected);
        let error = capture.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("cancelled"));
        Ok(())
    })?;
    assert!(client.capture().is_err());
    Ok(())
}

#[test]
fn cancellation_interrupts_a_pending_read_and_a_silent_provider() -> Result<()> {
    use std::sync::OnceLock;

    // Wait for the provider to start before cancelling. Dropping the server
    // earlier could discard the command before the worker ever saw it.
    static STARTED: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
    let (tx, rx) = mpsc::sync_channel(1);
    STARTED.set(tx).unwrap();
    let mut metadata = mock();
    metadata.read = |_, stop, _| {
        STARTED.get().unwrap().send(())?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !stop.load(Ordering::Acquire) {
            ensure!(Instant::now() < deadline, "missed disconnect");
            thread::park_timeout(Duration::from_millis(5));
        }
        bail!("worker cancelled")
    };
    let (mut client, handle) = session(metadata)?;
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| {
        let read = scope.spawn(|| client.read(&cancel, &mut |_| panic!("unexpected data")));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        cancel.store(true, Ordering::Release);
        let error = read.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    });
    assert!(client.capture().is_err());
    assert_eq!(
        handle.join().unwrap().unwrap_err().to_string(),
        "worker cancelled"
    );
    Ok(())
}

#[test]
fn metadata_failure_after_a_batch_is_terminal_and_redacted() -> Result<()> {
    let mut metadata = mock();
    metadata.read = |_, _, emit| {
        for id in 0..MAX_ENTRIES as i64 {
            emit(entry(id))?;
        }
        bail!("private diagnostic")
    };
    let (mut client, handle) = session(metadata)?;
    let mut count = 0;
    let error = client
        .read(&AtomicBool::new(false), &mut |_| {
            count += 1;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(count, MAX_ENTRIES);
    assert!(error.to_string().contains("could not finish"));
    assert!(!format!("{error:#}").contains("private diagnostic"));
    assert!(client.capture().is_err());
    assert_eq!(
        handle.join().unwrap().unwrap_err().to_string(),
        "private diagnostic"
    );
    Ok(())
}
