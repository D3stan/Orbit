//! The client builds all messages locally. Only fixed stages and error numbers
//! cross the pipe; even the source chain of a provider error stays in the worker.
use crate::{JournalUnavailable, protocol::Stage};
use anyhow::{Error, anyhow};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_JOURNAL_DELETE_IN_PROGRESS,
    ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE, ERROR_NOT_READY,
    ERROR_PRIVILEGE_NOT_HELD, ERROR_SHARING_VIOLATION,
};

pub(crate) fn code(error: &Error) -> u32 {
    error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error)
        .unwrap_or(0) as u32
}

pub(crate) fn io(stage: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    move |error| message(stage, error.raw_os_error().unwrap_or(0) as u32)
}

// Only use for local transport routines, which return either an OS error or
// fixed protocol/timeout/cancellation messages. Never format provider errors.
pub(crate) fn transport(stage: &'static str) -> impl FnOnce(Error) -> Error {
    move |error| {
        if error.is::<std::io::Error>() {
            message(stage, code(&error))
        } else {
            anyhow!("{stage}: {error}")
        }
    }
}

pub(crate) fn message(stage: &'static str, code: u32) -> Error {
    let reason = match code {
        0 => return anyhow!(stage),
        ERROR_ACCESS_DENIED => ": access denied",
        ERROR_PRIVILEGE_NOT_HELD => ": required privilege unavailable",
        ERROR_SHARING_VIOLATION => ": sharing violation",
        ERROR_NOT_READY => ": device not ready",
        ERROR_BROKEN_PIPE => ": connection closed",
        _ => "",
    };
    anyhow!("{stage}{reason} (Win32 {code})")
}

pub(crate) fn failure(stage: Stage, code: u32) -> Error {
    let text = match stage {
        Stage::VerifyVolume if code == 0 => {
            "The elevated reader could not verify the selected volume. It may have changed"
        }
        Stage::VerifyVolume => "The elevated reader could not verify the selected volume",
        Stage::OpenVolume => {
            "The elevated reader could not open the NTFS volume for read-only access"
        }
        Stage::Capture if code == 0 => {
            "The NTFS volume or USN journal returned an invalid or unsupported checkpoint"
        }
        Stage::Capture => "Could not query the NTFS volume and USN journal",
        Stage::Changed if code == 0 => {
            "The elevated reader could not validate the NTFS USN journal changes"
        }
        Stage::Changed => "Could not read changes from the NTFS USN journal",
        Stage::Read => {
            "The elevated reader could not finish reading the NTFS master file table (MFT)"
        }
        Stage::ReadMany => "The elevated reader could not read changed NTFS records from the MFT",
        Stage::ValidateEntries => {
            "The elevated reader rejected invalid NTFS metadata before sending it"
        }
    };
    message(text, code)
}

// Zero denotes a logical failure (e.g. expired interval), never arbitrary OS
// failures such as access denied or a device I/O error.
pub(crate) fn journal_code(code: u32) -> bool {
    matches!(
        code,
        0 | ERROR_JOURNAL_NOT_ACTIVE
            | ERROR_JOURNAL_DELETE_IN_PROGRESS
            | ERROR_JOURNAL_ENTRY_DELETED
    )
}

pub(crate) fn journal(code: u32, capture: bool) -> Error {
    let reason = match code {
        ERROR_JOURNAL_NOT_ACTIVE => "This volume has no active NTFS USN journal",
        ERROR_JOURNAL_DELETE_IN_PROGRESS => "Windows is deleting the NTFS USN journal",
        ERROR_JOURNAL_ENTRY_DELETED => "The requested NTFS USN journal entries have expired",
        _ if capture => "Could not obtain a usable NTFS USN journal checkpoint",
        _ => "The NTFS USN journal changed or the requested interval is unavailable",
    };
    Error::new(JournalUnavailable).context(message(reason, code))
}
