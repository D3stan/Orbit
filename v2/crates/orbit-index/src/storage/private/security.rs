//! Read security descriptors by handle. The only operation supplying a new
//! descriptor is CreateDirectoryW, which fails atomically if the name exists.

use super::Kind;
use anyhow::{Result, ensure};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GENERIC_ALL, GENERIC_WRITE, HLOCAL, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        Authorization::{
            ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorA,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation, INHERIT_ONLY_ACE, IsValidAcl,
        IsValidSid, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES,
        SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        CreateDirectoryW, DELETE, FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

const SYSTEM: &str = "S-1-5-18";
const ADMINS: &str = "S-1-5-32-544";
// Windows may assign ownership of a system ancestor to TrustedInstaller.
const INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

struct Local(HLOCAL);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: each successful allocating Win32 call transfers one buffer.
        unsafe { LocalFree(self.0) };
    }
}

fn success(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// SAFETY: sid points into a live Windows token or security descriptor.
unsafe fn sid_string(sid: PSID) -> Result<String> {
    let mut text = null_mut();
    unsafe {
        ensure!(
            !sid.is_null() && IsValidSid(sid) != 0,
            "Invalid security identifier"
        );
        success(ConvertSidToStringSidA(sid, &mut text))?;
        let _buffer = Local(text.cast());
        Ok(CStr::from_ptr(text.cast()).to_str()?.to_owned())
    }
}

pub(super) fn current_user() -> Result<String> {
    let mut token = null_mut();
    // TOKEN_USER and its variable-length SID share an aligned output buffer.
    #[repr(C)]
    struct User {
        info: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut user = User {
        info: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut size = 0;
    // SAFETY: take ownership on success; copy the SID before `user` expires.
    unsafe {
        success(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        success(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of::<User>() as u32,
            &mut size,
        ))?;
        sid_string(user.info.User.Sid)
    }
}

pub(super) fn create_if_missing(path: &Path, user: &str) -> Result<()> {
    let sddl = format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    create(path, &sddl)
}

fn create(path: &Path, descriptor_text: &str) -> Result<()> {
    let sddl = CString::new(descriptor_text)?;
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: both strings are terminated. Keep the self-relative descriptor
    // alive through creation; the caller always verifies the resulting object.
    unsafe {
        success(ConvertStringSecurityDescriptorToSecurityDescriptorA(
            sddl.as_ptr().cast(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))?;
        let _buffer = Local(descriptor);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        if let Err(error) = success(CreateDirectoryW(path.as_ptr(), &attributes))
            && error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32)
        {
            return Err(error.into());
        }
    }
    Ok(())
}

pub(super) fn check(file: &File, kind: Kind, user: &str) -> Result<()> {
    let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    // SAFETY: owner and acl are interior pointers into this one allocation.
    unsafe {
        let error = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32).into());
        }
        let _buffer = Local(descriptor);
        let owner = sid_string(owner)?;
        ensure!(
            owner == user
                || (kind == Kind::Parent && matches!(owner.as_str(), SYSTEM | ADMINS | INSTALLER)),
            "Unexpected owner of index path"
        );
        check_acl(acl, kind, user)
    }
}

// SAFETY: acl is null or points into a live security descriptor from Windows.
unsafe fn check_acl(acl: *const ACL, kind: Kind, user: &str) -> Result<()> {
    ensure!(
        !acl.is_null() && unsafe { IsValidAcl(acl) } != 0,
        "Missing or invalid index ACL"
    );
    let mut writable = false;
    let mut inherited = false;
    for index in 0..unsafe { (*acl).AceCount } {
        let mut ptr = null_mut();
        // SAFETY: the system-provided ACL was validated above. Inspect the
        // common header first; only simple allow ACEs have this SID layout.
        let (flags, mask, sid) = unsafe {
            success(GetAce(acl, index.into(), &mut ptr))?;
            let header = *ptr.cast::<ACE_HEADER>();
            if u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE {
                continue;
            }
            ensure!(
                u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE
                    && header.AceSize as usize >= size_of::<ACCESS_ALLOWED_ACE>(),
                "Unsupported index permission"
            );
            let ace = ptr.cast::<ACCESS_ALLOWED_ACE>();
            (
                u32::from(header.AceFlags),
                (*ace).Mask,
                sid_string((&raw mut (*ace).SidStart).cast())?,
            )
        };
        let direct = flags & INHERIT_ONLY_ACE == 0;
        if kind == Kind::Parent {
            // Public traversal and adding directories are normal at a drive root.
            // An outsider must not be able to replace or redirect this path.
            const REPLACE: u32 = DELETE
                | FILE_DELETE_CHILD
                | WRITE_DAC
                | WRITE_OWNER
                | FILE_WRITE_DATA
                | FILE_WRITE_ATTRIBUTES
                | FILE_WRITE_EA
                | GENERIC_WRITE
                | GENERIC_ALL;
            ensure!(
                !direct
                    || mask & REPLACE == 0
                    || sid == user
                    || matches!(sid.as_str(), SYSTEM | ADMINS | INSTALLER),
                "An index ancestor can be replaced by another user"
            );
            continue;
        }
        // Check inherit-only ACEs too: SQLite creates and recreates sidecars.
        ensure!(
            sid == user || matches!(sid.as_str(), SYSTEM | ADMINS),
            "Index permissions grant access to another account"
        );
        if sid == user && mask & (FILE_WRITE_DATA | GENERIC_WRITE | GENERIC_ALL) != 0 {
            writable |= direct;
            inherited |= flags & OBJECT_INHERIT_ACE != 0;
        }
    }
    ensure!(
        kind == Kind::Parent || writable,
        "Missing index owner permissions"
    );
    ensure!(
        kind != Kind::Directory || inherited,
        "New index files must inherit private permissions"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_broad_permissions_and_missing_inheritance_without_repairing() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let user = current_user()?;
        for (i, acl) in [
            format!("(A;OICI;FA;;;{user})(A;;FR;;;WD)"),
            format!("(A;OICI;FA;;;{user})(A;OIIO;FR;;;WD)"),
            format!("(A;;FA;;;{user})"),
        ]
        .into_iter()
        .enumerate()
        {
            let path = temp.path().join(i.to_string());
            create(&path, &format!("O:{user}D:P{acl}"))?;
            create_if_missing(&path, &user)?;
            assert!(
                super::super::check(&path, Kind::Directory, &user).is_err(),
                "{i}"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_replaceable_ancestor_and_shared_sidecar() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let user = current_user()?;
        let path = temp.path().join("shared");
        create(
            &path,
            &format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;0x40;;;WD)(A;OIIO;FR;;;WD)"),
        )?;
        assert!(super::super::check(&path, Kind::Parent, &user).is_err());
        let file = path.join("sidecar");
        std::fs::write(&file, [])?;
        assert!(super::super::check(&file, Kind::File, &user).is_err());
        Ok(())
    }
}
