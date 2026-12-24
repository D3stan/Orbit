use super::success;
use crate::diagnostic;
use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;

/// Only the GUID itself crosses the elevation boundary. The worker opens
/// the independently resolved local volume after matching this identifier.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct VolumeGuid(String);

impl VolumeGuid {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        ensure!(
            value.len() == 36
                && value.bytes().enumerate().all(|(i, byte)| match i {
                    8 | 13 | 18 | 23 => byte == b'-',
                    _ => byte.is_ascii_hexdigit(),
                })
                && value != "00000000-0000-0000-0000-000000000000",
            "Invalid volume GUID"
        );
        Ok(Self(value.to_ascii_lowercase()))
    }

    fn from_mount_name(name: &str) -> Result<Self> {
        let guid = name
            .strip_prefix(r"\\?\Volume{")
            .and_then(|part| part.strip_suffix(r"}\"))
            .context("Invalid Windows volume name")?;
        Self::parse(guid)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(not(test))]
pub(super) fn local_root(letter: u8) -> Result<[u16; 4]> {
    use windows_sys::Win32::{
        Storage::FileSystem::GetDriveTypeW,
        System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
    };
    let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    ensure!(
        matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK
        ),
        "Orbit requires a local drive"
    );
    Ok(root)
}

// Disable real drive lookups even if a test accidentally takes the launch path.
#[cfg(test)]
pub(super) fn local_root(_: u8) -> Result<[u16; 4]> {
    anyhow::bail!("Drive lookups disabled in tests")
}

pub(crate) fn volume_guid(letter: u8) -> Result<VolumeGuid> {
    let root = local_root(letter)?;
    // \\?\Volume{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}\ and its terminator.
    let mut name = [0u16; 50];
    unsafe {
        success(GetVolumeNameForVolumeMountPointW(
            root.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
        ))
        .map_err(|error| {
            // Keep the Win32 source for the worker's fixed status frame. The
            // desktop also needs the code in the outer display message.
            let error = anyhow::Error::new(error);
            let code = diagnostic::code(&error);
            error.context(diagnostic::message(
                "Cannot identify the selected volume",
                code,
            ))
        })?;
    }
    let name = name
        .strip_suffix(&[0])
        .context("Unterminated volume name")?;
    VolumeGuid::from_mount_name(&String::from_utf16(name)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_name_yields_only_a_canonical_guid() -> Result<()> {
        let name = r"\\?\Volume{01234567-89AB-cdef-0123-456789abcdef}\";
        assert_eq!(name.encode_utf16().count() + 1, 50);
        let guid = VolumeGuid::from_mount_name(name)?;
        assert_eq!(guid.as_str(), "01234567-89ab-cdef-0123-456789abcdef");
        assert_eq!(VolumeGuid::parse(guid.as_str())?, guid);
        for invalid in [
            name.replace('?', "."),
            name.replace("Volume", "Device"),
            name.trim_end_matches('\\').into(),
            format!("{name}folder"),
            name.replace('-', "0"),
            name.replace('A', "\0"),
        ] {
            assert!(VolumeGuid::from_mount_name(&invalid).is_err());
        }
        Ok(())
    }
}
