//! Implementation shared with the standalone worker binary. Tests supply only
//! synthetic metadata providers; the library never opens a volume.

use crate::{
    JournalChurn, JournalUnavailable, TreeChanged, check_cancel, diagnostic,
    protocol::{self, MAX_ENTRIES, Packet, Stage},
    windows::{self, IO_TIMEOUT, Pipe, VolumeGuid},
};
use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Cursor, JournalSlot, NtfsEntry};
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

type Read<T> = fn(&mut T, &AtomicBool, &mut dyn FnMut(NtfsEntry) -> Result<()>) -> Result<()>;

pub struct Metadata<T> {
    pub session: T,
    pub capture: fn(&mut T, &AtomicBool) -> Result<Cursor>,
    pub changed: fn(&mut T, Cursor, Cursor, &AtomicBool) -> Result<Vec<JournalSlot>>,
    pub read: Read<T>,
    pub read_many: fn(&mut T, &[i64], &AtomicBool) -> Result<Vec<NtfsEntry>>,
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
    let metadata = initialize(
        &pipe,
        drive.as_bytes()[0],
        &guid,
        windows::volume_guid,
        open,
    )?;
    serve(pipe, &drive, guid, metadata, windows::volume_guid)
}

fn initialize<T>(
    pipe: &Pipe,
    letter: u8,
    guid: &VolumeGuid,
    resolve: impl FnOnce(u8) -> Result<VolumeGuid>,
    open: impl FnOnce(&str) -> Result<Metadata<T>>,
) -> Result<Metadata<T>> {
    // Wait for the desktop to authenticate the connected process. Otherwise an
    // early volume-open failure could close the pipe before the server accepts.
    let cancel = AtomicBool::new(false);
    ensure!(
        pipe.receive(&cancel, Instant::now() + IO_TIMEOUT)? == Packet::Hello(letter),
        "Invalid NTFS reader handshake"
    );
    // Resolve the drive in the elevated context. Open by its verified GUID
    // exactly once, so even a transient reassignment cannot redirect a read.
    verify_volume(pipe, &cancel, guid, resolve(letter))?;
    open(&format!(r"\\?\Volume{{{}}}", guid.as_str())).inspect_err(|error| {
        let _ = pipe.send(
            &Packet::Failure(Stage::OpenVolume, diagnostic::code(error)),
            &cancel,
        );
    })
}

fn verify_volume(
    pipe: &Pipe,
    cancel: &AtomicBool,
    expected: &VolumeGuid,
    actual: Result<VolumeGuid>,
) -> Result<()> {
    actual
        .and_then(|guid| {
            ensure!(&guid == expected, "The selected volume changed");
            Ok(())
        })
        .inspect_err(|error| {
            // Only a terminal status may be released when the mapping is lost.
            let _ = pipe.send(
                &Packet::Failure(Stage::VerifyVolume, diagnostic::code(error)),
                cancel,
            );
        })
}

fn serve<T>(
    pipe: Pipe,
    drive: &str,
    guid: VolumeGuid,
    mut metadata: Metadata<T>,
    resolve: impl Fn(u8) -> Result<VolumeGuid>,
) -> Result<()> {
    let letter = drive.as_bytes()[0];
    let cancel = AtomicBool::new(false);
    let verify = || verify_volume(&pipe, &cancel, &guid, resolve(letter));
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

fn journal_failure(
    stage: Stage,
    error: anyhow::Error,
    send: &mut dyn FnMut(Packet) -> Result<()>,
) -> Result<()> {
    let code = diagnostic::code(&error);
    if stage == Stage::Changed {
        if let Some(issue) = error.downcast_ref::<orbit_core::InvalidJournal>() {
            send(Packet::InvalidJournal(*issue))?;
            return Err(error);
        }
        if let Some(reason) = error.downcast_ref::<JournalChurn>() {
            return send(Packet::JournalChurn(*reason));
        }
        if code == windows_sys::Win32::Foundation::ERROR_JOURNAL_ENTRY_DELETED {
            return send(Packet::JournalChurn(JournalChurn::Trimmed));
        }
    }
    if diagnostic::journal_code(code) && (code != 0 || error.is::<JournalUnavailable>()) {
        return send(Packet::JournalUnavailable(code));
    }
    send(Packet::Failure(stage, code))?;
    Err(error)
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
            let cursor = match (metadata.capture)(device, cancel) {
                Ok(cursor) => cursor,
                Err(error) => return journal_failure(Stage::Capture, error, send),
            };
            // A journal reset can be recovered on the same volume; a serial
            // change must never be mistaken for permission to rebuild.
            if *serial.get_or_insert(cursor.serial) != cursor.serial {
                send(Packet::Failure(Stage::VerifyVolume, 0))?;
                bail!("The NTFS volume serial changed")
            }
            if cursor.next_usn < 0 {
                send(Packet::Failure(Stage::Capture, 0))?;
                bail!("Invalid NTFS journal checkpoint")
            }
            send(Packet::Checkpoint(cursor))
        }
        Packet::Changed(from, to) => {
            if !protocol::valid_interval(from, to) {
                return send(Packet::JournalUnavailable(0));
            }
            if serial.is_some_and(|known| known != from.serial) {
                send(Packet::Failure(Stage::VerifyVolume, 0))?;
                bail!("Unexpected NTFS volume serial")
            }
            match (metadata.changed)(device, from, to, cancel) {
                Ok(slots) if protocol::check_slots(&slots).is_ok() => {
                    // The NTFS provider verified both cursors against the device.
                    *serial = Some(from.serial);
                    send(Packet::Slots(slots))
                }
                Ok(slots) if slots.len() > protocol::MAX_IDS => {
                    send(Packet::JournalChurn(JournalChurn::TooManyChanges))
                }
                Ok(_) => {
                    send(Packet::Failure(Stage::Changed, 0))?;
                    bail!("Invalid NTFS journal slots")
                }
                Err(error) => journal_failure(Stage::Changed, error, send),
            }
        }
        Packet::Read | Packet::ReadMany(_) => {
            let mut entries = Vec::with_capacity(MAX_ENTRIES);
            let mut write_failed = false;
            let mut emit = |entry| {
                check_cancel(cancel)?;
                ensure!(!write_failed, "The NTFS metadata stream was interrupted");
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
            let (stage, result) = if let Packet::ReadMany(ids) = command {
                let result = (metadata.read_many)(device, &ids, cancel).and_then(|records| {
                    ensure!(records.len() <= ids.len(), "Unexpected NTFS record count");
                    records.into_iter().try_for_each(&mut emit)
                });
                (Stage::ReadMany, result)
            } else {
                (Stage::Read, (metadata.read)(device, cancel, &mut emit))
            };
            if let Err(error) = result {
                // A failed write can leave a partial frame; never append to it.
                // Do not forward arbitrary error text, system data or content.
                if !write_failed && !cancel.load(Ordering::Acquire) {
                    if error.is::<TreeChanged>() {
                        // A complete terminal frame replaces End; discard any
                        // unsent entries. The coordinator owns the retry budget.
                        return send(Packet::TreeChanged);
                    }
                    let _ = send(Packet::Failure(stage, diagnostic::code(&error)));
                }
                return Err(error);
            }
            ensure!(!write_failed, "The NTFS metadata stream was interrupted");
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
