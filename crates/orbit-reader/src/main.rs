#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(windows)]
fn metadata_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<orbit_ntfs::mft::TreeChanged>() {
        orbit_reader::TreeChanged.into()
    } else {
        error
    }
}

#[cfg(windows)]
fn journal_error(error: anyhow::Error) -> anyhow::Error {
    use orbit_ntfs::journal::Churn;
    use orbit_reader::JournalChurn;
    match error.downcast_ref::<Churn>() {
        Some(Churn::Trimmed) => JournalChurn::Trimmed.into(),
        Some(Churn::TooManyChanges) => JournalChurn::TooManyChanges.into(),
        Some(Churn::DirectoryReused) => JournalChurn::DirectoryReused.into(),
        None => error,
    }
}

#[cfg(windows)]
fn main() -> ExitCode {
    use orbit_ntfs::Session;
    use orbit_reader::worker::{Metadata, run};

    // Only this executable binds the protocol to the read-only NTFS APIs.
    match run(|mount| {
        Ok(Metadata {
            session: Session::open_volume(mount)?,
            capture: Session::capture,
            changed: |device, from, to, cancel| {
                device
                    .journal_slots(from, to, cancel)
                    .map_err(journal_error)
            },
            read: |device, cancel, emit| device.read_ntfs(cancel, emit).map_err(metadata_error),
            read_many: |device, ids, cancel| {
                device.read_many_ntfs(ids, cancel).map_err(metadata_error)
            },
        })
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    ExitCode::FAILURE
}

#[cfg(all(test, windows))]
#[test]
fn only_known_replay_errors_become_churn() {
    use orbit_ntfs::journal::Churn;
    use orbit_reader::JournalChurn;
    for (cause, expected) in [
        (Churn::Trimmed, JournalChurn::Trimmed),
        (Churn::TooManyChanges, JournalChurn::TooManyChanges),
        (Churn::DirectoryReused, JournalChurn::DirectoryReused),
    ] {
        let error = journal_error(anyhow::Error::new(cause).context("arbitrary worker text"));
        assert_eq!(error.downcast_ref::<JournalChurn>(), Some(&expected));
        assert!(!error.to_string().contains("arbitrary"));
    }
    let invalid = journal_error(anyhow::anyhow!("NTFS directory slot reused"));
    assert!(!invalid.is::<JournalChurn>());
    let io = std::io::Error::from_raw_os_error(5);
    let fatal = metadata_error(anyhow::Error::new(io).context("Missing NTFS parent directory"));
    assert!(!fatal.is::<orbit_reader::TreeChanged>());
    assert!(fatal.is::<std::io::Error>());
}
