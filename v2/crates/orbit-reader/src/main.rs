#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(all(windows, not(test)))]
fn main() -> ExitCode {
    use orbit_ntfs::Session;
    use orbit_reader::worker::{Metadata, run};

    // Only this executable binds the protocol to the read-only NTFS APIs.
    match run(|mount| {
        Ok(Metadata {
            session: Session::open_volume(mount)?,
            capture: Session::capture,
            changed: Session::changed,
            read: Session::read,
            read_many: Session::read_many,
        })
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(any(not(windows), test))]
fn main() -> ExitCode {
    ExitCode::FAILURE
}
