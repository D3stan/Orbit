//! A session with the dedicated read-only Windows metadata helper. Only `start`
//! requests UAC consent. Dropping a session closes its sole pipe connection.

use anyhow::{Result, bail, ensure};
use orbit_core::{Cursor, JournalSlot, NtfsEntry};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(windows)]
mod diagnostic;
#[cfg(any(windows, test))]
mod protocol;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
#[doc(hidden)]
pub mod worker;

#[cfg(windows)]
use {
    protocol::Packet,
    windows::{Pipe, VolumeGuid},
};

pub use orbit_core::require_unprivileged;

/// The reader completed a journal request without a usable result. The same
/// session can still be used for a full scan of the approved volume.
#[derive(Debug)]
pub struct JournalUnavailable;

impl std::fmt::Display for JournalUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NTFS journal unavailable, replaced, or outside the supported interval")
    }
}

impl std::error::Error for JournalUnavailable {}

/// A complete change-journal response that permits starting a fresh baseline.
/// Client errors carrying this reason also carry `JournalUnavailable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalChurn {
    Trimmed,
    TooManyChanges,
    DirectoryReused,
}

impl std::fmt::Display for JournalChurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Trimmed => {
                "The NTFS USN journal no longer contains all changes needed for this scan."
            }
            Self::TooManyChanges => {
                "The NTFS USN journal contains too many changes to replay in one scan."
            }
            Self::DirectoryReused => "NTFS reused a directory record during the journal interval.",
        })
    }
}

impl std::error::Error for JournalChurn {}

/// The directory tree changed during a read. Discard all entries from this
/// attempt. The coordinator can retry a full scan on the verified connection.
#[derive(Debug)]
pub struct TreeChanged;

impl std::fmt::Display for TreeChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "The NTFS directory tree changed during the scan. Retry when disk activity slows.",
        )
    }
}

impl std::error::Error for TreeChanged {}

/// The caller owns one session per drive, with at most one operation in flight.
pub struct Client {
    #[cfg(windows)]
    pipe: Option<Pipe>,
    #[cfg(windows)]
    guid: VolumeGuid,
    #[cfg(windows)]
    resolve: fn(u8) -> Result<VolumeGuid>,
    drive: String,
}

impl Client {
    pub fn drive(&self) -> &str {
        &self.drive
    }

    pub fn capture(&mut self) -> Result<Cursor> {
        self.capture_cancellable(&AtomicBool::new(false))
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "NTFS scan cancelled");
    Ok(())
}

#[cfg(windows)]
pub struct SelectedVolume {
    drive: String,
    guid: VolumeGuid,
}

#[cfg(windows)]
impl SelectedVolume {
    /// Consume the desktop's verified file so it stays locked even if the
    /// client cancels before Windows finishes displaying its consent prompt.
    pub fn start(self, verified: std::fs::File, cancel: &AtomicBool) -> Result<Client> {
        check_cancel(cancel)?;
        let Self { drive, guid } = self;
        let lock = verified
            .try_clone()
            .map_err(diagnostic::io("Cannot retain the verified NTFS reader"))?;
        let pipe = windows::launch(&drive, &guid, lock, cancel)?;
        let client = Client {
            drive,
            pipe: Some(pipe),
            guid,
            resolve: windows::volume_guid,
        };
        client.verify(cancel)?;
        Ok(client)
    }
}

#[cfg(windows)]
impl Client {
    /// Bind the selection before the native confirmation dialog, without UAC.
    pub fn prepare(drive: &str) -> Result<SelectedVolume> {
        let drive = protocol::drive(drive)?;
        let guid = windows::volume_guid(drive.as_bytes()[0])?;
        Ok(SelectedVolume { drive, guid })
    }

    // Drive mappings can differ between logon sessions, and a reply can
    // already be queued when the unelevated user's mapping changes.
    fn verify(&self, cancel: &AtomicBool) -> Result<()> {
        check_cancel(cancel)?;
        ensure!(
            (self.resolve)(self.drive.as_bytes()[0])? == self.guid,
            "The selected volume changed"
        );
        check_cancel(cancel)
    }

    // Take ownership until the *whole* response has been consumed. An emitter
    // error, panic, timeout or protocol failure must drop the connection. Only a
    // complete, verified journal or tree change reply permits a retry. Never
    // infer this from a callback error, even if it has the same Rust type.
    fn request<T>(
        &mut self,
        command: Packet,
        cancel: &AtomicBool,
        mut consume: impl FnMut(Packet) -> Result<Option<T>>,
    ) -> Result<T> {
        let Some(pipe) = self.pipe.take() else {
            bail!("NTFS reader session closed")
        };
        self.verify(cancel)?;
        pipe.send(&command, cancel)?;
        loop {
            let packet = pipe.response(cancel)?;
            self.verify(cancel)?;
            match packet {
                Packet::Failure(stage, code) => return Err(diagnostic::failure(stage, code)),
                Packet::InvalidJournal(issue) if matches!(command, Packet::Changed(..)) => {
                    return Err(issue.into());
                }
                Packet::JournalChurn(reason) if matches!(command, Packet::Changed(..)) => {
                    self.pipe = Some(pipe);
                    return Err(anyhow::Error::new(JournalUnavailable).context(reason));
                }
                Packet::JournalUnavailable(code)
                    if matches!(command, Packet::Capture | Packet::Changed(..))
                        && diagnostic::journal_code(code) =>
                {
                    self.pipe = Some(pipe);
                    return Err(diagnostic::journal(
                        code,
                        matches!(command, Packet::Capture),
                    ));
                }
                Packet::TreeChanged if matches!(command, Packet::Read | Packet::ReadMany(_)) => {
                    self.pipe = Some(pipe);
                    return Err(TreeChanged.into());
                }
                response => {
                    if let Some(result) = consume(response)? {
                        check_cancel(cancel)?;
                        self.pipe = Some(pipe);
                        return Ok(result);
                    }
                }
            }
        }
    }

    /// Cancelling while waiting for a checkpoint closes this session.
    pub fn capture_cancellable(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        self.request(Packet::Capture, cancel, |response| {
            let Packet::Checkpoint(cursor) = response else {
                bail!("Expected NTFS checkpoint")
            };
            ensure!(cursor.next_usn >= 0, "Invalid NTFS checkpoint");
            Ok(Some(cursor))
        })
    }

    /// Complete evidence for the interval, in strictly increasing MFT slot order.
    pub fn changed(
        &mut self,
        from: Cursor,
        to: Cursor,
        cancel: &AtomicBool,
    ) -> Result<Vec<JournalSlot>> {
        ensure!(
            protocol::valid_interval(from, to),
            "Invalid or oversized NTFS journal interval"
        );
        self.request(Packet::Changed(from, to), cancel, |response| {
            let Packet::Slots(slots) = response else {
                bail!("Expected NTFS journal slots")
            };
            Ok(Some(slots))
        })
    }

    pub fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()> {
        self.entries(Packet::Read, cancel, emit)
    }

    pub fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<NtfsEntry>> {
        check_cancel(cancel)?;
        protocol::check_ids(ids)?;
        let mut entries = Vec::with_capacity(ids.len());
        self.entries(Packet::ReadMany(ids.to_vec()), cancel, &mut |entry| {
            ensure!(entries.len() < ids.len(), "Too many NTFS records returned");
            entries.push(entry);
            Ok(())
        })?;
        Ok(entries)
    }

    fn entries(
        &mut self,
        command: Packet,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()> {
        self.request(command, cancel, |response| match response {
            Packet::End => Ok(Some(())),
            Packet::Entries(entries) => {
                for entry in entries {
                    check_cancel(cancel)?;
                    emit(entry)?;
                }
                Ok(None)
            }
            _ => bail!("Unexpected NTFS reader response"),
        })
    }
}

#[cfg(not(windows))]
impl Client {
    pub fn capture_cancellable(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        check_cancel(cancel)?;
        bail!("NTFS scans require Windows")
    }
    pub fn changed(&mut self, _: Cursor, _: Cursor, _: &AtomicBool) -> Result<Vec<JournalSlot>> {
        bail!("NTFS scans require Windows")
    }
    pub fn read(
        &mut self,
        _: &AtomicBool,
        _: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()> {
        bail!("NTFS scans require Windows")
    }
    pub fn read_many(&mut self, _: &[i64], _: &AtomicBool) -> Result<Vec<NtfsEntry>> {
        bail!("NTFS scans require Windows")
    }
}
