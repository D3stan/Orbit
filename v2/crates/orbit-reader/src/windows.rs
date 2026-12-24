//! Windows-only transport. The unelevated process owns the only pipe instance.

use crate::{check_cancel, diagnostic, protocol::Packet};
use anyhow::{Result, bail, ensure};
use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    Security::{
        ACL_REVISION, AddAccessAllowedAce,
        Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        EqualSid, GetKernelObjectSecurity, GetSecurityDescriptorOwner, GetTokenInformation,
        InitializeAcl, InitializeSecurityDescriptor, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, SetSecurityDescriptorDacl,
        SetSecurityDescriptorOwner, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
        FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS,
        SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
            GetNamedPipeServerProcessId, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PeekNamedPipe,
        },
        SystemServices::SECURITY_DESCRIPTOR_REVISION,
        Threading::{
            CreateEventW, GetCurrentProcess, GetProcessId, OpenProcessToken, WaitForSingleObject,
        },
    },
};

mod launch;
mod volume;
#[cfg(test)]
pub(crate) use launch::handshake;
pub(crate) use launch::launch;
pub(crate) use volume::{VolumeGuid, volume_guid};

const POLL: Duration = Duration::from_millis(50);
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(120);
const PIPE_BUFFER: u32 = 64 * 1024;
// Read the owner SID and exchange data; do not grant FILE_CREATE_PIPE_INSTANCE.
const PIPE_RIGHTS: u32 = FILE_GENERIC_READ | FILE_WRITE_DATA;

fn success(status: i32) -> io::Result<()> {
    if status == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// SAFETY: the caller transfers ownership of a freshly returned Win32 handle.
unsafe fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

fn process_token() -> io::Result<OwnedHandle> {
    let mut handle = null_mut();
    unsafe {
        success(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut handle,
        ))?;
        owned(handle)
    }
}

fn with_user<T>(use_sid: impl FnOnce(PSID) -> Result<T>) -> Result<T> {
    // TOKEN_USER contains a pointer into this buffer. Keep the buffer aligned
    // and stationary throughout the call, including CreateNamedPipeW.
    #[repr(C)]
    struct User {
        info: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut user = User {
        info: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let token = process_token()?;
    let mut len = 0;
    unsafe {
        success(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of::<User>() as u32,
            &mut len,
        ))?;
    }
    use_sid(user.info.User.Sid)
}

fn check_owner(handle: HANDLE) -> Result<()> {
    with_user(|user| {
        // OWNER_SECURITY_INFORMATION returns a self-relative descriptor plus a SID.
        let mut descriptor = [0usize; 32];
        let mut len = 0;
        let mut owner = null_mut();
        let mut defaulted = 0;
        unsafe {
            success(GetKernelObjectSecurity(
                handle,
                OWNER_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(),
                size_of_val(&descriptor) as u32,
                &mut len,
            ))?;
            success(GetSecurityDescriptorOwner(
                descriptor.as_mut_ptr().cast(),
                &mut owner,
                &mut defaulted,
            ))?;
            ensure!(
                !owner.is_null() && EqualSid(owner, user) != 0,
                "Unexpected reader pipe owner"
            );
        }
        Ok(())
    })
}

fn nonce() -> Result<String> {
    let mut random = [0u8; 16];
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            random.as_mut_ptr(),
            random.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    ensure!(status >= 0, "Could not generate reader pipe name");
    Ok(format!("{:032x}", u128::from_be_bytes(random)))
}

pub(crate) fn pipe_name(nonce: &str) -> Result<Vec<u16>> {
    ensure!(
        nonce.len() == 32
            && nonce.bytes().all(|c| c.is_ascii_hexdigit())
            && nonce.bytes().any(|c| c != b'0'),
        "Invalid reader pipe name"
    );
    Ok(wide(format!(r"\\.\pipe\Orbit.v2.Reader.{nonce}")))
}

pub(crate) struct Pipe {
    handle: OwnedHandle,
    server: bool,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if self.server {
            // Discard buffered commands immediately on cancellation or partial reads.
            unsafe {
                DisconnectNamedPipe(self.handle.as_raw_handle());
            }
        }
    }
}

impl Pipe {
    fn create(nonce: &str) -> Result<Self> {
        let name = pipe_name(nonce)?;
        with_user(|sid| {
            let mut descriptor = SECURITY_DESCRIPTOR::default();
            let mut acl = [0u32; 32]; // ACL header + one allow ACE + maximum SID
            let d = (&raw mut descriptor).cast();
            let a = acl.as_mut_ptr().cast();
            // The descriptor references both `sid` and `acl`, valid through creation.
            unsafe {
                success(InitializeSecurityDescriptor(
                    d,
                    SECURITY_DESCRIPTOR_REVISION,
                ))?;
                success(SetSecurityDescriptorOwner(d, sid, 0))?;
                success(InitializeAcl(a, size_of_val(&acl) as u32, ACL_REVISION))?;
                success(AddAccessAllowedAce(a, ACL_REVISION, PIPE_RIGHTS, sid))?;
                success(SetSecurityDescriptorDacl(d, 1, a, 0))?;
                let attributes = SECURITY_ATTRIBUTES {
                    nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: d,
                    bInheritHandle: 0,
                };
                let handle = owned(CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    PIPE_BUFFER,
                    PIPE_BUFFER,
                    0,
                    &attributes,
                ))?;
                Ok(Self {
                    handle,
                    server: true,
                })
            }
        })
    }

    pub(crate) fn connect(nonce: &str, parent: u32) -> Result<Self> {
        let name = pipe_name(nonce)?;
        // The server is always created before launch. Never wait on, or retry,
        // a missing/busy name: a cancelled server may already have gone away.
        let handle = unsafe {
            owned(CreateFileW(
                name.as_ptr(),
                PIPE_RIGHTS,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                null_mut(),
            ))?
        };
        let mut pid = 0;
        unsafe {
            success(GetNamedPipeServerProcessId(
                handle.as_raw_handle(),
                &mut pid,
            ))?;
        }
        ensure!(pid != 0 && pid == parent, "Unexpected reader pipe server");
        check_owner(handle.as_raw_handle())?;
        Ok(Self {
            handle,
            server: false,
        })
    }

    fn accept(&self, process: HANDLE, cancel: &AtomicBool, deadline: Instant) -> Result<()> {
        let pid = unsafe { GetProcessId(process) };
        if pid == 0 {
            let error = io::Error::last_os_error();
            return Err(diagnostic::io(
                "Could not identify the elevated reader process",
            )(error));
        }
        self.io(cancel, deadline, Some(process), |handle, op| unsafe {
            ConnectNamedPipe(handle, op)
        })?;
        self.check_client(pid)
    }

    fn check_client(&self, pid: u32) -> Result<()> {
        let mut peer = 0;
        unsafe {
            success(GetNamedPipeClientProcessId(
                self.handle.as_raw_handle(),
                &mut peer,
            ))?;
        }
        ensure!(pid != 0 && pid == peer, "Unexpected reader pipe client");
        Ok(())
    }

    pub(crate) fn connected(&self) -> bool {
        unsafe {
            PeekNamedPipe(
                self.handle.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
            ) != 0
        }
    }

    // The event and the supplied operation's buffer remain live until completion,
    // including the race between cancellation and a normal completion.
    fn io(
        &self,
        cancel: &AtomicBool,
        deadline: Instant,
        process: Option<HANDLE>,
        submit: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> Result<usize> {
        check_cancel(cancel)?;
        ensure!(Instant::now() < deadline, "NTFS reader timed out");
        let handle = self.handle.as_raw_handle();
        let event = unsafe { owned(CreateEventW(null(), 1, 0, null()))? };
        let mut op = OVERLAPPED {
            hEvent: event.as_raw_handle(),
            ..Default::default()
        };
        let op = &raw mut op;
        if submit(handle, op) == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_PIPE_CONNECTED) if process.is_some() => return Ok(0),
                Some(ERROR_IO_PENDING) => {}
                _ => return Err(error.into()),
            }
            let mut pending = Pending { handle, op };
            loop {
                check_cancel(cancel)?;
                let remaining = deadline.saturating_duration_since(Instant::now());
                ensure!(!remaining.is_zero(), "NTFS reader timed out");
                let ms = remaining.min(POLL).as_millis().max(1) as u32;
                match unsafe { WaitForSingleObject(event.as_raw_handle(), ms) } {
                    WAIT_OBJECT_0 => break,
                    WAIT_TIMEOUT => {
                        if let Some(process) = process {
                            match unsafe { WaitForSingleObject(process, 0) } {
                                WAIT_TIMEOUT => {}
                                WAIT_OBJECT_0 => bail!(
                                    "The reader exited before connecting. Approve elevation with the same Windows account."
                                ),
                                _ => return Err(io::Error::last_os_error().into()),
                            }
                        }
                    }
                    _ => return Err(io::Error::last_os_error().into()),
                }
            }
            pending.op = null_mut();
        }
        let mut count = 0;
        unsafe {
            success(GetOverlappedResult(handle, op, &mut count, 0))?;
        }
        Ok(count as usize)
    }

    pub(crate) fn send(&self, packet: &Packet, cancel: &AtomicBool) -> Result<()> {
        self.send_before(packet, cancel, Instant::now() + IO_TIMEOUT)
    }

    fn send_before(&self, packet: &Packet, cancel: &AtomicBool, deadline: Instant) -> Result<()> {
        let bytes = packet.encode().inspect_err(|_| {
            // Encoding has not written any part of a frame yet. Once a write
            // has started no further error frame is safe on this connection.
            if !self.server && matches!(packet, Packet::Entries(_)) {
                let status = Packet::Failure(crate::protocol::Stage::ValidateEntries, 0);
                if let Ok(bytes) = status.encode() {
                    let _ = self.write_frame(&bytes, cancel, deadline);
                }
            }
        })?;
        self.write_frame(&bytes, cancel, deadline)
    }

    fn write_frame(&self, mut rest: &[u8], cancel: &AtomicBool, deadline: Instant) -> Result<()> {
        while !rest.is_empty() {
            let n = self
                .io(cancel, deadline, None, |h, op| unsafe {
                    WriteFile(h, rest.as_ptr(), rest.len() as u32, null_mut(), op)
                })
                .map_err(diagnostic::transport("Sending NTFS reader packet"))?;
            ensure!(n != 0 && n <= rest.len(), "Incomplete NTFS reader write");
            rest = &rest[n..];
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn send_truncated(&self, packet: &Packet, cancel: &AtomicBool) -> Result<()> {
        let mut frame = packet.encode()?;
        frame.pop();
        self.write_frame(&frame, cancel, Instant::now() + IO_TIMEOUT)
    }

    pub(crate) fn response(&self, cancel: &AtomicBool) -> Result<Packet> {
        self.receive(cancel, Instant::now() + IO_TIMEOUT)
    }

    pub(crate) fn receive(&self, cancel: &AtomicBool, deadline: Instant) -> Result<Packet> {
        Packet::receive(|mut rest| {
            while !rest.is_empty() {
                let n = self
                    .io(cancel, deadline, None, |h, op| unsafe {
                        ReadFile(h, rest.as_mut_ptr(), rest.len() as u32, null_mut(), op)
                    })
                    .map_err(diagnostic::transport("Receiving NTFS reader packet"))?;
                ensure!(n != 0 && n <= rest.len(), "Incomplete NTFS reader read");
                rest = &mut rest[n..];
            }
            Ok(())
        })
    }
}

struct Pending {
    handle: HANDLE,
    op: *mut OVERLAPPED,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.op.is_null() {
            // CancelIoEx only requests cancellation. Drain before releasing op,
            // its event, or the slices passed to ReadFile/WriteFile.
            unsafe {
                CancelIoEx(self.handle, self.op);
                let mut count = 0;
                GetOverlappedResult(self.handle, self.op, &mut count, 1);
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_pair() -> Result<(Pipe, Pipe)> {
    let name = nonce()?;
    let server = Pipe::create(&name)?;
    let worker = Pipe::connect(&name, std::process::id())?;
    server.accept(
        unsafe { GetCurrentProcess() },
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(2),
    )?;
    Ok((server, worker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl,
    };

    #[test]
    fn pipe_dacl_has_only_the_current_user() -> Result<()> {
        let name = nonce()?;
        let server = Pipe::create(&name)?;
        assert!(Pipe::create(&name).is_err());
        let worker = Pipe::connect(&name, std::process::id())?;
        let mut descriptor = [0usize; 64];
        let (mut len, mut present, mut defaulted) = (0, 0, 0);
        let mut acl = null_mut();
        let mut ace = null_mut();
        unsafe {
            success(GetKernelObjectSecurity(
                worker.handle.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(),
                size_of_val(&descriptor) as u32,
                &mut len,
            ))?;
            success(GetSecurityDescriptorDacl(
                descriptor.as_mut_ptr().cast(),
                &mut present,
                &mut acl,
                &mut defaulted,
            ))?;
            assert!(present != 0 && !acl.is_null());
            assert_eq!((*acl).AceCount, 1);
            success(GetAce(acl, 0, &mut ace))?;
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            assert_eq!((*ace).Mask, PIPE_RIGHTS);
            with_user(|sid| {
                assert_ne!(EqualSid((&raw mut (*ace).SidStart).cast(), sid), 0);
                Ok(())
            })?;
        }
        drop(server);
        assert!(!worker.connected());
        Ok(())
    }

    #[test]
    fn both_ends_reject_unexpected_process_ids() -> Result<()> {
        let name = nonce()?;
        let server = Pipe::create(&name)?;
        let other_pid = std::process::id().wrapping_add(1);
        assert!(Pipe::connect(&name, other_pid).is_err());
        drop(server);
        let (server, _worker) = test_pair()?;
        assert!(server.check_client(other_pid).is_err());
        Ok(())
    }

    #[test]
    fn deadline_cancels_only_the_outstanding_read() -> Result<()> {
        let (server, worker) = test_pair()?;
        let cancel = AtomicBool::new(false);
        let timeout = server
            .receive(&cancel, Instant::now() + Duration::from_millis(20))
            .unwrap_err();
        assert!(format!("{timeout:#}").contains("timed out"));
        worker.send(&Packet::Hello(b'X'), &cancel)?;
        assert_eq!(server.response(&cancel)?, Packet::Hello(b'X'));
        Ok(())
    }
}
