//! Implementation shared with the standalone worker binary. Tests supply only
//! synthetic metadata providers; the library never opens a volume.

use crate::{
    check_cancel,
    protocol::{self, MAX_ENTRIES, Packet},
    windows::{self, IO_TIMEOUT, Pipe, VolumeGuid},
};
use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Cursor, Entry};
use std::{
    ffi::OsString,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const IDLE: Duration = Duration::from_secs(600);

type Read<T> = fn(&mut T, &AtomicBool, &mut dyn FnMut(Entry) -> Result<()>) -> Result<()>;

pub struct Metadata<T> {
    pub session: T,
    pub capture: fn(&mut T, &AtomicBool) -> Result<Cursor>,
    pub changed: fn(&mut T, Cursor, Cursor, &AtomicBool) -> Result<Vec<i64>>,
    pub read: Read<T>,
    pub read_many: fn(&mut T, &[i64], &AtomicBool) -> Result<Vec<Entry>>,
}

fn arguments(
    mut args: impl Iterator<Item = OsString>,
) -> Result<(String, u32, String, VolumeGuid)> {
    let mut next = || {
        args.next()
            .and_then(|arg| arg.into_string().ok())
            .context("Invalid reader arguments")
    };
    let nonce = next()?;
    windows::pipe_name(&nonce)?;
    let pid = next()?;
    ensure!(
        pid.bytes().all(|c| c.is_ascii_digit()),
        "Invalid parent process ID"
    );
    let pid = pid.parse::<u32>()?;
    let drive = protocol::drive(&next()?)?;
    let guid = VolumeGuid::parse(&next()?)?;
    ensure!(
        pid != 0 && args.next().is_none(),
        "Invalid reader arguments"
    );
    Ok((nonce, pid, drive, guid))
}

pub fn run<T>(open: impl FnOnce(&str) -> Result<Metadata<T>>) -> Result<()> {
    let (nonce, pid, drive, guid) = arguments(std::env::args_os().skip(1))?;
    ensure!(orbit_core::elevated()?, "Reader requires elevation");
    let pipe = Pipe::connect(&nonce, pid)?;
    // Resolve the drive in the elevated context. Open by its verified GUID
    // exactly once, so even a transient reassignment cannot redirect a read.
    let local = windows::volume_guid(drive.as_bytes()[0])?;
    ensure!(local == guid, "The selected volume changed");
    let metadata = open(&format!(r"\\?\Volume{{{}}}", local.as_str()))?;
    serve(pipe, &drive, guid, metadata, windows::volume_guid)
}

fn serve<T>(
    pipe: Pipe,
    drive: &str,
    guid: VolumeGuid,
    mut metadata: Metadata<T>,
    resolve: impl Fn(u8) -> Result<VolumeGuid>,
) -> Result<()> {
    let letter = drive.as_bytes()[0];
    let verify = || -> Result<()> {
        ensure!(resolve(letter)? == guid, "The selected volume changed");
        Ok(())
    };
    let cancel = AtomicBool::new(false);
    let deadline = Mutex::new(Instant::now() + IO_TIMEOUT);
    std::thread::scope(|scope| {
        let (done, stop) = mpsc::channel::<()>();
        let watch = (&pipe, &cancel, &deadline);
        // Monitor even during a silent journal/MFT operation. PeekNamedPipe is
        // nonblocking on this overlapped handle and consumes no request bytes.
        scope.spawn(move || {
            let (pipe, cancel, deadline) = watch;
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                stop.recv_timeout(Duration::from_millis(50))
            {
                if !pipe.connected() || Instant::now() >= *deadline.lock().unwrap() {
                    cancel.store(true, Ordering::Release);
                    break;
                }
            }
        });
        let _stop_monitor_on_exit = done;
        let mut send = |packet| {
            // Check the handshake, every streamed batch and the final result
            // (including journal fallback) before releasing anything to Orbit.
            verify()?;
            pipe.send(&packet, &cancel)?;
            *deadline.lock().unwrap() = Instant::now() + IO_TIMEOUT;
            Ok(())
        };
        send(Packet::Hello(letter))?;
        let mut serial = None;
        loop {
            let idle = Instant::now() + IDLE;
            *deadline.lock().unwrap() = idle;
            let command = match pipe.receive(&cancel, idle) {
                Err(_) if !pipe.connected() => return Ok(()),
                result => result?,
            };
            *deadline.lock().unwrap() = Instant::now() + IO_TIMEOUT;
            check_cancel(&cancel)?;
            // An old drive handle can remain readable after reassignment. End
            // the session instead of publishing under a different drive letter.
            verify()?;
            dispatch(&mut metadata, &mut serial, command, &cancel, &mut send)?;
        }
    })
}

fn dispatch<T>(
    metadata: &mut Metadata<T>,
    serial: &mut Option<u64>,
    command: Packet,
    cancel: &AtomicBool,
    send: &mut dyn FnMut(Packet) -> Result<()>,
) -> Result<()> {
    let device = &mut metadata.session;
    match command {
        Packet::Capture => {
            let Ok(cursor) = (metadata.capture)(device, cancel) else {
                return send(Packet::JournalUnavailable);
            };
            // A journal reset can be recovered on the same volume; a serial
            // change must never be mistaken for permission to rebuild.
            ensure!(
                *serial.get_or_insert(cursor.serial) == cursor.serial,
                "The NTFS volume serial changed"
            );
            send(if cursor.next_usn >= 0 {
                Packet::Checkpoint(cursor)
            } else {
                Packet::JournalUnavailable
            })
        }
        Packet::Changed(from, to) => {
            if !protocol::valid_interval(from, to) {
                return send(Packet::JournalUnavailable);
            }
            ensure!(
                serial.is_none_or(|known| known == from.serial),
                "Unexpected NTFS volume serial"
            );
            send(match (metadata.changed)(device, from, to, cancel) {
                Ok(ids) if protocol::check_ids(&ids).is_ok() => {
                    // The NTFS provider verified both cursors against the device.
                    *serial = Some(from.serial);
                    Packet::Ids(ids)
                }
                _ => Packet::JournalUnavailable,
            })
        }
        Packet::Read | Packet::ReadMany(_) => {
            let mut entries = Vec::with_capacity(MAX_ENTRIES);
            let mut write_failed = false;
            let mut emit = |entry| {
                check_cancel(cancel)?;
                entries.push(entry);
                if entries.len() == MAX_ENTRIES {
                    if let Err(error) = send(Packet::Entries(std::mem::take(&mut entries))) {
                        write_failed = true;
                        return Err(error);
                    }
                    entries.reserve(MAX_ENTRIES);
                }
                Ok(())
            };
            let result = if let Packet::ReadMany(ids) = command {
                (metadata.read_many)(device, &ids, cancel).and_then(|records| {
                    ensure!(records.len() <= ids.len(), "Unexpected NTFS record count");
                    records.into_iter().try_for_each(&mut emit)
                })
            } else {
                (metadata.read)(device, cancel, &mut emit)
            };
            if let Err(error) = result {
                // A failed write can leave a partial frame; never append to it.
                // Do not forward arbitrary error text, system data or content.
                if !write_failed && !cancel.load(Ordering::Acquire) {
                    let _ = send(Packet::Failure);
                }
                return Err(error);
            }
            if !entries.is_empty() {
                send(Packet::Entries(entries))?;
            }
            send(Packet::End)
        }
        _ => bail!("Unexpected reader command"),
    }
}

#[cfg(test)]
mod tests;
