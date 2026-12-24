//! A session with the dedicated read-only Windows metadata helper. Only `start`
//! requests UAC consent. Dropping a session closes its sole pipe connection.

use anyhow::{Result, bail, ensure};
use orbit_core::{Cursor, Entry};
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Reject elevated callers before starting unprivileged Orbit operations.
pub fn require_unprivileged() -> Result<()> {
    #[cfg(windows)]
    ensure!(
        !windows::elevated()?,
        "Run Orbit as a standard user. Only the NTFS reader needs elevation."
    );
    Ok(())
}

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
impl Client {
    pub fn start(drive: &str, cancel: &AtomicBool) -> Result<Self> {
        check_cancel(cancel)?;
        let drive = protocol::drive(drive)?;
        let (pipe, guid) = windows::launch(&drive, cancel)?;
        let client = Self {
            drive,
            pipe: Some(pipe),
            guid,
            resolve: windows::volume_guid,
        };
        client.verify(cancel)?;
        Ok(client)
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
    // complete journal failure response permits fallback on the same session.
    fn request<T>(
        &mut self,
        command: Packet,
        cancel: &AtomicBool,
        consume: impl FnOnce(&dyn Fn() -> Result<Packet>, Packet) -> Result<T>,
    ) -> Result<T> {
        let Some(pipe) = self.pipe.take() else {
            bail!("NTFS reader session closed")
        };
        self.verify(cancel)?;
        pipe.send(&command, cancel)?;
        let receive = || {
            let packet = pipe.response(cancel)?;
            self.verify(cancel)?;
            Ok(packet)
        };
        let response = receive()?;
        if response == Packet::JournalUnavailable
            && matches!(command, Packet::Capture | Packet::Changed(..))
        {
            self.pipe = Some(pipe);
            return Err(JournalUnavailable.into());
        }
        if response == Packet::Failure {
            bail!("The elevated reader could not read NTFS metadata");
        }
        let result = consume(&receive, response)?;
        check_cancel(cancel)?;
        self.pipe = Some(pipe);
        Ok(result)
    }

    /// Cancelling while waiting for a checkpoint closes this session.
    pub fn capture_cancellable(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        self.request(Packet::Capture, cancel, |_, response| {
            let Packet::Checkpoint(cursor) = response else {
                bail!("Expected NTFS checkpoint")
            };
            ensure!(cursor.next_usn >= 0, "Invalid NTFS checkpoint");
            Ok(cursor)
        })
    }

    pub fn changed(&mut self, from: Cursor, to: Cursor, cancel: &AtomicBool) -> Result<Vec<i64>> {
        ensure!(
            protocol::valid_interval(from, to),
            "Invalid or oversized NTFS journal interval"
        );
        self.request(Packet::Changed(from, to), cancel, |_, response| {
            let Packet::Ids(ids) = response else {
                bail!("Expected NTFS record numbers")
            };
            Ok(ids)
        })
    }

    pub fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(Entry) -> Result<()>,
    ) -> Result<()> {
        self.entries(Packet::Read, cancel, emit)
    }

    pub fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<Entry>> {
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
        emit: &mut dyn FnMut(Entry) -> Result<()>,
    ) -> Result<()> {
        self.request(command, cancel, |receive, mut response| {
            loop {
                match response {
                    Packet::End => return Ok(()),
                    Packet::Entries(entries) => {
                        for entry in entries {
                            check_cancel(cancel)?;
                            emit(entry)?;
                        }
                    }
                    Packet::Failure => {
                        bail!("The elevated reader could not finish reading NTFS metadata")
                    }
                    _ => bail!("Unexpected NTFS reader response"),
                }
                response = receive()?;
            }
        })
    }
}

#[cfg(not(windows))]
impl Client {
    pub fn start(_: &str, cancel: &AtomicBool) -> Result<Self> {
        check_cancel(cancel)?;
        bail!("NTFS scans require Windows")
    }
    pub fn capture_cancellable(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        check_cancel(cancel)?;
        bail!("NTFS scans require Windows")
    }
    pub fn changed(&mut self, _: Cursor, _: Cursor, _: &AtomicBool) -> Result<Vec<i64>> {
        bail!("NTFS scans require Windows")
    }
    pub fn read(&mut self, _: &AtomicBool, _: &mut dyn FnMut(Entry) -> Result<()>) -> Result<()> {
        bail!("NTFS scans require Windows")
    }
    pub fn read_many(&mut self, _: &[i64], _: &AtomicBool) -> Result<Vec<Entry>> {
        bail!("NTFS scans require Windows")
    }
}
