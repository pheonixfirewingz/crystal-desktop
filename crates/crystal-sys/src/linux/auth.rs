//! Runtime-loaded PAM authentication (`libpam.so.0`) for the built-in screen lock.
//!
//! `libpam.so.0` is loaded on demand and closed immediately after verification so
//! it does not remain resident while the desktop is unlocked.

use super::ffi;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::path::Path;
use std::ptr;

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_NEW_AUTHTOK_REQD: c_int = 12;
const PAM_CONV_ERR: c_int = 19;

const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type PamConvFn = unsafe extern "C" fn(
    num_msg: c_int,
    msg: *const *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: PamConvFn,
    appdata_ptr: *mut c_void,
}

struct LibHandle(*mut c_void);

impl Drop for LibHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle came from a successful `dlopen` and is closed once.
            unsafe {
                ffi::dlclose(self.0);
            }
        }
    }
}

struct PamApi {
    _lib: LibHandle,
    start: unsafe extern "C" fn(
        service_name: *const c_char,
        user: *const c_char,
        pam_conversation: *const PamConv,
        pamh: *mut *mut c_void,
    ) -> c_int,
    authenticate: unsafe extern "C" fn(pamh: *mut c_void, flags: c_int) -> c_int,
    acct_mgmt: unsafe extern "C" fn(pamh: *mut c_void, flags: c_int) -> c_int,
    end: unsafe extern "C" fn(pamh: *mut c_void, pam_status: c_int) -> c_int,
}

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> io::Result<T> {
    // SAFETY: caller passes a valid `dlopen` handle and NUL-terminated symbol name.
    let sym = unsafe { ffi::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing PAM symbol {}", name.to_string_lossy()),
        ));
    }
    // SAFETY: `T` is a C function pointer matching Linux-PAM's `<security/pam_appl.h>`.
    Ok(unsafe { std::mem::transmute_copy(&sym) })
}

fn load_pam() -> io::Result<PamApi> {
    // SAFETY: NUL-terminated library soname.
    let raw = unsafe { ffi::dlopen(c"libpam.so.0".as_ptr(), ffi::RTLD_NOW) };
    if raw.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "cannot load libpam.so.0",
        ));
    }
    let lib = LibHandle(raw);
    // SAFETY: symbol signatures match Linux-PAM `<security/pam_appl.h>`.
    unsafe {
        Ok(PamApi {
            start: load_sym(lib.0, c"pam_start")?,
            authenticate: load_sym(lib.0, c"pam_authenticate")?,
            acct_mgmt: load_sym(lib.0, c"pam_acct_mgmt")?,
            end: load_sym(lib.0, c"pam_end")?,
            _lib: lib,
        })
    }
}

unsafe extern "C" fn pam_conversation(
    num_msg: c_int,
    msg: *const *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 || msg.is_null() || resp.is_null() || appdata_ptr.is_null() {
        return PAM_CONV_ERR;
    }
    let count = num_msg as usize;
    // SAFETY: PAM frees the response array with libc `free()`.
    let responses =
        unsafe { ffi::calloc(count, std::mem::size_of::<PamResponse>()) }.cast::<PamResponse>();
    if responses.is_null() {
        return PAM_BUF_ERR;
    }
    // SAFETY: `appdata_ptr` points to the live `&[u8]` password slice for the duration of the call.
    let secret = unsafe { &*appdata_ptr.cast::<&[u8]>() };
    for i in 0..count {
        // SAFETY: `msg` has `count` elements per the PAM conversation contract.
        let message = unsafe { *msg.add(i) };
        if message.is_null() {
            continue;
        }
        // SAFETY: `message` is non-null.
        let style = unsafe { (*message).msg_style };
        if style == PAM_PROMPT_ECHO_OFF || style == PAM_PROMPT_ECHO_ON {
            // SAFETY: PAM frees each `resp[i].resp` string with libc `free()`.
            let buf = unsafe { ffi::calloc(secret.len() + 1, 1) }.cast::<u8>();
            if buf.is_null() {
                for j in 0..i {
                    // SAFETY: previously allocated by `calloc` in this loop.
                    unsafe {
                        let ptr = (*responses.add(j)).resp;
                        if !ptr.is_null() {
                            ffi::free(ptr.cast());
                        }
                    }
                }
                // SAFETY: allocated by `calloc` above.
                unsafe { ffi::free(responses.cast()) };
                return PAM_BUF_ERR;
            }
            // SAFETY: `buf` has `secret.len() + 1` zeroed bytes; `secret` has `secret.len()` bytes.
            unsafe {
                ptr::copy_nonoverlapping(secret.as_ptr(), buf, secret.len());
                (*responses.add(i)).resp = buf.cast::<c_char>();
                (*responses.add(i)).resp_retcode = 0;
            }
        }
    }
    // SAFETY: `resp` is a valid out-pointer from PAM.
    unsafe {
        *resp = responses;
    }
    PAM_SUCCESS
}

/// Returns the current login user's name from the system user database.
pub fn current_username() -> io::Result<String> {
    // SAFETY: `getuid` is always safe.
    let uid = unsafe { ffi::getuid() };
    let mut pwd = std::mem::MaybeUninit::<ffi::Passwd>::zeroed();
    let mut buf = vec![0u8; 4096];
    let mut result: *mut ffi::Passwd = ptr::null_mut();
    // SAFETY: `pwd`, `buf`, and `result` are valid writable pointers for `getpwuid_r`.
    let rc = unsafe {
        ffi::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
            &mut result,
        )
    };
    if rc == 0 && !result.is_null() {
        // SAFETY: `result` points to the initialized `Passwd` whose `pw_name` lies in `buf`.
        let name = unsafe { CStr::from_ptr((*result).pw_name) };
        if let Ok(text) = name.to_str()
            && !text.is_empty()
        {
            return Ok(text.to_owned());
        }
    }
    if let Ok(user) = std::env::var("USER")
        && !user.is_empty()
    {
        return Ok(user);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "cannot determine current username",
    ))
}

/// Verifies `password` for `username` through Linux-PAM (`libpam.so.0`).
///
/// May block for ~1–2 seconds on an incorrect password due to PAM's fail delay;
/// callers should run it off the UI/compositor event loop.
pub fn verify_password(username: &str, password: &str) -> io::Result<bool> {
    let api = load_pam()?;
    let service = if Path::new("/etc/pam.d/system-auth").exists() {
        c"system-auth"
    } else {
        c"login"
    };
    let user = CString::new(username)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid username"))?;
    let mut secret_bytes = password.as_bytes().to_vec();
    // Reject embedded NUL bytes rather than silently truncating at NUL.
    if secret_bytes.contains(&0) {
        zeroize(&mut secret_bytes);
        return Ok(false);
    }
    let secret_slice: &[u8] = &secret_bytes;
    let conv = PamConv {
        conv: pam_conversation,
        appdata_ptr: ptr::from_ref(&secret_slice).cast_mut().cast::<c_void>(),
    };
    let mut pamh: *mut c_void = ptr::null_mut();
    // SAFETY: all pointers are valid for the duration of `pam_start`.
    let start_rc = unsafe { (api.start)(service.as_ptr(), user.as_ptr(), &conv, &mut pamh) };
    if start_rc != PAM_SUCCESS || pamh.is_null() {
        zeroize(&mut secret_bytes);
        return Err(io::Error::other(format!("pam_start failed ({start_rc})")));
    }
    // SAFETY: `pamh` was initialized by `pam_start` and `conv.appdata_ptr` remains valid.
    let auth_rc = unsafe { (api.authenticate)(pamh, 0) };
    let final_rc = if auth_rc == PAM_SUCCESS {
        // SAFETY: `pamh` is valid.
        let acct_rc = unsafe { (api.acct_mgmt)(pamh, 0) };
        if acct_rc == PAM_SUCCESS || acct_rc == PAM_NEW_AUTHTOK_REQD {
            PAM_SUCCESS
        } else {
            acct_rc
        }
    } else {
        auth_rc
    };
    // SAFETY: `pamh` is ended exactly once.
    unsafe {
        (api.end)(pamh, final_rc);
    }
    zeroize(&mut secret_bytes);
    Ok(final_rc == PAM_SUCCESS)
}

fn zeroize(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid mutable reference.
        unsafe {
            ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_username_returns_non_empty_name() {
        let user = current_username().expect("current username");
        assert!(!user.is_empty());
    }

    #[test]
    fn libpam_loads_on_linux() {
        let _api = load_pam().expect("libpam.so.0 should load on Linux");
    }
}
