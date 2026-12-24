#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(all(windows, not(test)))]
fn main() -> ExitCode {
    use orbit_reader::worker::{Metadata, run};

    // Only this executable binds the protocol to the read-only NTFS APIs.
    let metadata = Metadata {
        capture: orbit_ntfs::journal::capture,
        changed: orbit_ntfs::journal::changed,
        read: orbit_ntfs::mft::read,
        read_many: orbit_ntfs::mft::read_many,
    };
    match run(metadata) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(any(not(windows), test))]
fn main() -> ExitCode {
    ExitCode::FAILURE
}
