//! API keys in Windows Credential Manager (encrypted per user by DPAPI).

use super::util::{pcw, wide};
use windows::Win32::Security::Credentials::*;

fn target(name: &str) -> Vec<u16> {
    wide(&format!("Glide by Yune/{name}"))
}

pub fn read(name: &str) -> Option<String> {
    unsafe {
        let t = target(name);
        let mut p: *mut CREDENTIALW = std::ptr::null_mut();
        CredReadW(pcw(&t), CRED_TYPE_GENERIC, None, &mut p).ok()?;
        let c = &*p;
        let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let s = String::from_utf8(blob.to_vec()).ok();
        CredFree(p as *const core::ffi::c_void);
        s.filter(|s| !s.is_empty())
    }
}

pub fn write(name: &str, secret: &str) -> Result<(), String> {
    unsafe {
        if secret.is_empty() {
            let t = target(name);
            let _ = CredDeleteW(pcw(&t), CRED_TYPE_GENERIC, None);
            return Ok(());
        }
        let mut t = target(name);
        let mut user = wide("glide");
        let mut blob = secret.as_bytes().to_vec();
        let c = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: windows::core::PWSTR(t.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: windows::core::PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        CredWriteW(&c, 0).map_err(|e| e.to_string())
    }
}
