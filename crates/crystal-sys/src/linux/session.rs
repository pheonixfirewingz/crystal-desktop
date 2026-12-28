//! Login sessions for the greeter and the screen lock: full Linux-PAM
//! transactions, starting a session process on a virtual terminal with the
//! user's credentials, and VT allocation.
//!
//! `libpam.so.0` is loaded at runtime. User records come from NSS
//! (`crate::users`) in the parent; the forked child only makes direct
//! system calls before `exec`.

use super::ffi;
use crate::session::{Message, User};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::ptr;

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_AUTH_ERR: c_int = 7;
const PAM_CRED_INSUFFICIENT: c_int = 8;
const PAM_USER_UNKNOWN: c_int = 10;
const PAM_CONV_ERR: c_int = 19;
const PAM_NEW_AUTHTOK_REQD: c_int = 12;
const PAM_USER: c_int = 2;
const PAM_TTY: c_int = 3;
const PAM_ESTABLISH_CRED: c_int = 0x0002;
const PAM_DELETE_CRED: c_int = 0x0004;
const PAM_CHANGE_EXPIRED_AUTHTOK: c_int = 0x0020;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;

const VT_OPENQRY: usize = 0x5600;
const VT_GETSTATE: usize = 0x5603;
const VT_ACTIVATE: usize = 0x5606;
const VT_WAITACTIVE: usize = 0x5607;
const TIOCVHANGUP: usize = 0x5437;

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

type Fn1 = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;

struct Api {
    lib: *mut c_void,
    start: unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        *const PamConv,
        *mut *mut c_void,
    ) -> c_int,
    end: Fn1,
    authenticate: Fn1,
    acct_mgmt: Fn1,
    chauthtok: Fn1,
    setcred: Fn1,
    open_session: Fn1,
    close_session: Fn1,
    set_item: unsafe extern "C" fn(*mut c_void, c_int, *const c_void) -> c_int,
    get_item: unsafe extern "C" fn(*mut c_void, c_int, *mut *const c_void) -> c_int,
    putenv: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    getenvlist: unsafe extern "C" fn(*mut c_void) -> *mut *mut c_char,
    strerror: unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char,
}

unsafe fn sym<T>(lib: *mut c_void, name: &CStr) -> io::Result<T> {
    // SAFETY: the caller passes a live `dlopen` handle and a NUL-terminated name.
    let symbol = unsafe { ffi::dlsym(lib, name.as_ptr()) };
    if symbol.is_null() {
        return Err(io::Error::other(format!(
            "missing PAM symbol {}",
            name.to_string_lossy()
        )));
    }
    // SAFETY: `T` is the matching function pointer type from `<security/pam_appl.h>`.
    Ok(unsafe { std::mem::transmute_copy(&symbol) })
}

fn load() -> io::Result<Api> {
    // SAFETY: NUL-terminated soname.
    let lib = unsafe { ffi::dlopen(c"libpam.so.0".as_ptr(), ffi::RTLD_NOW) };
    if lib.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "cannot load libpam.so.0",
        ));
    }
    // SAFETY: the signatures match Linux-PAM's public API.
    let api = unsafe {
        (|| {
            Ok::<_, io::Error>(Api {
                lib,
                start: sym(lib, c"pam_start")?,
                end: sym(lib, c"pam_end")?,
                authenticate: sym(lib, c"pam_authenticate")?,
                acct_mgmt: sym(lib, c"pam_acct_mgmt")?,
                chauthtok: sym(lib, c"pam_chauthtok")?,
                setcred: sym(lib, c"pam_setcred")?,
                open_session: sym(lib, c"pam_open_session")?,
                close_session: sym(lib, c"pam_close_session")?,
                set_item: sym(lib, c"pam_set_item")?,
                get_item: sym(lib, c"pam_get_item")?,
                putenv: sym(lib, c"pam_putenv")?,
                getenvlist: sym(lib, c"pam_getenvlist")?,
                strerror: sym(lib, c"pam_strerror")?,
            })
        })()
    };
    if api.is_err() {
        // SAFETY: `lib` came from `dlopen` and is closed once on this path.
        unsafe { ffi::dlclose(lib) };
    }
    api
}

/// The conversation callback for the PAM call in progress.
type Callback<'a> = dyn FnMut(Message<'_>) -> Option<String> + 'a;

struct Slot {
    callback: Option<*mut Callback<'static>>,
}

unsafe extern "C" fn conversation(
    num_msg: c_int,
    msg: *const *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 || num_msg > 32 || msg.is_null() || resp.is_null() || appdata_ptr.is_null() {
        return PAM_CONV_ERR;
    }
    // SAFETY: `appdata_ptr` is the raw `Slot` owned by the live `Pam`.
    let slot = unsafe { &*appdata_ptr.cast::<Slot>() };
    let count = num_msg as usize;
    // SAFETY: libpam frees the array with `free()`.
    let responses =
        unsafe { ffi::calloc(count, std::mem::size_of::<PamResponse>()) }.cast::<PamResponse>();
    if responses.is_null() {
        return PAM_BUF_ERR;
    }
    let free_all = |filled: usize| {
        for j in 0..filled {
            // SAFETY: entries before `filled` were allocated with `calloc` below.
            unsafe {
                let text = (*responses.add(j)).resp;
                if !text.is_null() {
                    let len = CStr::from_ptr(text).to_bytes().len();
                    ptr::write_bytes(text, 0, len);
                    ffi::free(text.cast());
                }
            }
        }
        // SAFETY: allocated by `calloc` above.
        unsafe { ffi::free(responses.cast()) };
    };
    for i in 0..count {
        // SAFETY: PAM passes `count` message pointers.
        let message = unsafe { *msg.add(i) };
        if message.is_null() {
            continue;
        }
        // SAFETY: `message` points to a PAM message with a NUL-terminated text.
        let (style, text) = unsafe {
            let text = (*message).msg;
            (
                (*message).msg_style,
                if text.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(text).to_string_lossy().into_owned()
                },
            )
        };
        let message = match style {
            PAM_PROMPT_ECHO_OFF => Message::Secret(&text),
            PAM_PROMPT_ECHO_ON => Message::Visible(&text),
            PAM_ERROR_MSG => Message::Error(&text),
            PAM_TEXT_INFO => Message::Info(&text),
            _ => {
                free_all(i);
                return PAM_CONV_ERR;
            }
        };
        let prompt = matches!(message, Message::Secret(_) | Message::Visible(_));
        let answer = match slot.callback {
            // SAFETY: the callback outlives the PAM call that set it.
            Some(callback) => unsafe { (*callback)(message) },
            None => None,
        };
        if prompt {
            let Some(mut answer) = answer else {
                free_all(i);
                return PAM_CONV_ERR;
            };
            let bytes = answer.as_bytes();
            if bytes.contains(&0) {
                free_all(i);
                return PAM_CONV_ERR;
            }
            // SAFETY: libpam frees each response string with `free()`.
            let buffer = unsafe { ffi::calloc(bytes.len() + 1, 1) }.cast::<u8>();
            if buffer.is_null() {
                free_all(i);
                return PAM_BUF_ERR;
            }
            // SAFETY: `buffer` holds `bytes.len() + 1` zeroed bytes.
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
                (*responses.add(i)).resp = buffer.cast();
            }
            // SAFETY: overwriting the bytes of a `String` with zeros keeps it UTF-8.
            unsafe { answer.as_bytes_mut().fill(0) };
        }
    }
    // SAFETY: `resp` is PAM's out-pointer.
    unsafe { *resp = responses };
    PAM_SUCCESS
}

/// One PAM transaction: authenticate, check the account, and hold the
/// session open until dropped.
pub struct Pam {
    api: Api,
    handle: *mut c_void,
    _conv: Box<PamConv>,
    slot: *mut Slot,
    status: c_int,
    session_open: bool,
    credentials: bool,
}

// SAFETY: a PAM handle may move between threads; `&mut self` keeps calls
// on it from overlapping.
unsafe impl Send for Pam {}

impl Pam {
    pub fn start(service: &str, user: &str) -> io::Result<Self> {
        let service = CString::new(service).map_err(|_| io::ErrorKind::InvalidInput)?;
        let user = CString::new(user).map_err(|_| io::ErrorKind::InvalidInput)?;
        let api = load()?;
        let slot = Box::into_raw(Box::new(Slot { callback: None }));
        let conv = Box::new(PamConv {
            conv: conversation,
            appdata_ptr: slot.cast(),
        });
        let mut handle = ptr::null_mut();
        // SAFETY: all pointers are valid; `conv` and `slot` live in `Self`.
        let status = unsafe { (api.start)(service.as_ptr(), user.as_ptr(), &*conv, &mut handle) };
        if status != PAM_SUCCESS || handle.is_null() {
            // SAFETY: `slot` came from `Box::into_raw` and `api.lib` from `dlopen`;
            // `pam_start` did not produce a live handle.
            unsafe {
                drop(Box::from_raw(slot));
                ffi::dlclose(api.lib);
            }
            return Err(io::Error::other(format!("pam_start failed ({status})")));
        }
        Ok(Self {
            api,
            handle,
            _conv: conv,
            slot,
            status,
            session_open: false,
            credentials: false,
        })
    }

    fn error(&self, status: c_int) -> String {
        // SAFETY: `handle` is live; `pam_strerror` returns a static string.
        let text = unsafe { (self.api.strerror)(self.handle, status) };
        if text.is_null() {
            format!("PAM error {status}")
        } else {
            // SAFETY: non-null NUL-terminated string from libpam.
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        }
    }

    fn call(&mut self, f: Fn1, flags: c_int, callback: &mut Callback<'_>) -> c_int {
        // SAFETY: the callback outlives this call; the pointer is cleared after.
        let erased: *mut Callback<'static> = unsafe {
            std::mem::transmute::<&mut Callback<'_>, &'static mut Callback<'static>>(callback)
        };
        // SAFETY: `self.slot` is exclusively owned by `self` and accessed through
        // raw pointers so `appdata_ptr` inside libpam is never invalidated.
        unsafe { (*self.slot).callback = Some(erased) };
        // SAFETY: `handle` is live.
        let status = unsafe { f(self.handle, flags) };
        // SAFETY: `self.slot` is live until `Drop`.
        unsafe { (*self.slot).callback = None };
        self.status = status;
        status
    }

    pub fn authenticate(&mut self, callback: &mut Callback<'_>) -> Result<(), String> {
        match self.call(self.api.authenticate, 0, callback) {
            PAM_SUCCESS => Ok(()),
            status => Err(self.error(status)),
        }
    }

    /// Checks the account; `Ok(true)` means the password expired and must
    /// be changed with [`Self::change_token`].
    pub fn account(&mut self, callback: &mut Callback<'_>) -> Result<bool, String> {
        match self.call(self.api.acct_mgmt, 0, callback) {
            PAM_SUCCESS => Ok(false),
            PAM_NEW_AUTHTOK_REQD => Ok(true),
            status => Err(self.error(status)),
        }
    }

    pub fn change_token(&mut self, callback: &mut Callback<'_>) -> Result<(), String> {
        match self.call(self.api.chauthtok, PAM_CHANGE_EXPIRED_AUTHTOK, callback) {
            PAM_SUCCESS => Ok(()),
            status => Err(self.error(status)),
        }
    }

    /// Whether the last call failed only because the credentials were
    /// wrong (or the user unknown, which PAM reports the same way), rather
    /// than because the account is locked, expired, or the service is
    /// unavailable.
    pub fn wrong_credentials(&self) -> bool {
        matches!(
            self.status,
            PAM_AUTH_ERR | PAM_CRED_INSUFFICIENT | PAM_USER_UNKNOWN
        )
    }

    /// The account PAM settled on (`PAM_USER`). A module may map the name
    /// that was typed to another (LDAP, `pam_mapuser`), so a session is
    /// started for this one, read after authentication.
    pub fn user(&self) -> io::Result<String> {
        let mut item: *const c_void = ptr::null();
        // SAFETY: `handle` is live; libpam stores a pointer it owns in `item`.
        let status = unsafe { (self.api.get_item)(self.handle, PAM_USER, &mut item) };
        if status != PAM_SUCCESS {
            return Err(io::Error::other(self.error(status)));
        }
        if item.is_null() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "PAM has no user"));
        }
        // SAFETY: `PAM_USER` is a NUL-terminated string owned by the live handle.
        let name = unsafe { CStr::from_ptr(item.cast::<c_char>()) };
        name.to_str()
            .map(str::to_owned)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "PAM user is not UTF-8"))
    }

    pub fn set_tty(&mut self, tty: &str) -> io::Result<()> {
        let tty = CString::new(tty).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: libpam copies the item.
        let status = unsafe { (self.api.set_item)(self.handle, PAM_TTY, tty.as_ptr().cast()) };
        (status == PAM_SUCCESS)
            .then_some(())
            .ok_or_else(|| io::Error::other(self.error(status)))
    }

    pub fn set_env(&mut self, name: &str, value: &str) -> io::Result<()> {
        let pair =
            CString::new(format!("{name}={value}")).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: libpam copies the string.
        let status = unsafe { (self.api.putenv)(self.handle, pair.as_ptr()) };
        (status == PAM_SUCCESS)
            .then_some(())
            .ok_or_else(|| io::Error::other(self.error(status)))
    }

    /// Establishes credentials and opens the session (where `pam_systemd`
    /// registers it with logind).
    pub fn open_session(&mut self, callback: &mut Callback<'_>) -> Result<(), String> {
        match self.call(self.api.setcred, PAM_ESTABLISH_CRED, callback) {
            PAM_SUCCESS => self.credentials = true,
            status => return Err(self.error(status)),
        }
        match self.call(self.api.open_session, 0, callback) {
            PAM_SUCCESS => {
                self.session_open = true;
                Ok(())
            }
            status => Err(self.error(status)),
        }
    }

    /// The environment PAM modules set (`XDG_RUNTIME_DIR`, `XDG_SESSION_ID`…).
    pub fn env(&self) -> Vec<(String, String)> {
        // SAFETY: `handle` is live; the list and its strings are ours to free.
        let list = unsafe { (self.api.getenvlist)(self.handle) };
        let mut out = Vec::new();
        if list.is_null() {
            return out;
        }
        let mut i = 0;
        loop {
            // SAFETY: the list is NULL-terminated.
            let entry = unsafe { *list.add(i) };
            if entry.is_null() {
                break;
            }
            // SAFETY: `entry` is a NUL-terminated string allocated by libpam.
            let text = unsafe { CStr::from_ptr(entry) }
                .to_string_lossy()
                .into_owned();
            if let Some((name, value)) = text.split_once('=') {
                out.push((name.to_owned(), value.to_owned()));
            }
            // SAFETY: freed once, as `pam_getenvlist` documents.
            unsafe { ffi::free(entry.cast()) };
            i += 1;
        }
        // SAFETY: the array itself is also ours.
        unsafe { ffi::free(list.cast()) };
        out
    }
}

impl Drop for Pam {
    fn drop(&mut self) {
        let mut quiet = |_: Message<'_>| None;
        if self.session_open {
            let close = self.api.close_session;
            self.call(close, 0, &mut quiet);
        }
        if self.credentials {
            let setcred = self.api.setcred;
            self.call(setcred, PAM_DELETE_CRED, &mut quiet);
        }
        // SAFETY: `handle` is ended once; then `slot` is freed and the library is closed.
        unsafe {
            (self.api.end)(self.handle, self.status);
            drop(Box::from_raw(self.slot));
            ffi::dlclose(self.api.lib);
        }
    }
}

/// Starts `argv` as `user` on the virtual terminal `tty` (`/dev/ttyN`):
/// a new session with the VT as its controlling terminal and standard
/// streams, the user's groups and IDs, `env` only, in their home folder.
/// The VT is handed to the user while the session runs, after anything
/// still holding it from an earlier session is hung up; if the session
/// cannot start, it is given back to root. `inherit`, if any, becomes the
/// session's descriptor 3.
pub fn spawn(
    user: &User,
    tty: &Path,
    env: &[(String, String)],
    argv: &[String],
    inherit: Option<BorrowedFd<'_>>,
) -> io::Result<Child> {
    let inherit = inherit.map(|fd| fd.as_raw_fd());
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty command"))?;
    let tty_path = CString::new(tty.as_os_str().as_encoded_bytes())
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let home = CString::new(user.home.as_os_str().as_encoded_bytes())
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    // A process left from the VT's last session loses its descriptor
    // before the terminal changes hands.
    hang_up(tty)?;
    std::os::unix::fs::chown(tty, Some(user.uid), Some(user.gid))?;
    let (uid, gid, groups) = (user.uid, user.gid, user.groups.clone());
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    // SAFETY: only direct system calls run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            super::process::reset_signal_mask();
            super::process::reset_cpu_affinity();
            super::process::reset_open_file_limit();
            // Placed before the terminal is opened, so that never lands on 3.
            match inherit {
                Some(3) => {
                    ffi::fcntl(3, ffi::F_SETFD, 0)?;
                }
                Some(source) => {
                    ffi::dup2(source, 3)?;
                }
                None => {}
            }
            ffi::setsid()?;
            let fd = ffi::openat(ffi::AT_FDCWD, tty_path.as_ptr(), ffi::O_RDWR, 0)?;
            // SAFETY (inside the `pre_exec` block): `TIOCSCTTY` takes its
            // argument (steal or not) by value.
            ffi::ioctl_int(fd, ffi::TIOCSCTTY, 1)?;
            for target in 0..=2 {
                ffi::dup2(fd, target)?;
            }
            if fd > 2 {
                let _ = ffi::close(fd);
            }
            super::process::inherit_none_from(if inherit.is_some() { 4 } else { 3 });
            ffi::setgroups(&groups)?;
            ffi::setresgid(gid)?;
            ffi::setresuid(uid)?;
            if ffi::chdir(home.as_ptr()).is_err() {
                ffi::chdir(c"/".as_ptr())?;
            }
            Ok(())
        });
    }
    command.spawn().inspect_err(|_| {
        let _ = release_tty(tty);
    })
}

/// Gives a VT back to root after its session ended, and hangs it up
/// (`vhangup`), so no process left from that session keeps a descriptor.
pub fn release_tty(tty: &Path) -> io::Result<()> {
    std::os::unix::fs::chown(tty, Some(0), Some(0))?;
    hang_up(tty)
}

/// `vhangup` for a terminal this process does not control: every open
/// descriptor of it stops working.
fn hang_up(tty: &Path) -> io::Result<()> {
    let terminal = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(ffi::O_CLOEXEC | ffi::O_NOCTTY | ffi::O_NONBLOCK)
        .open(tty)?;
    // SAFETY: `TIOCVHANGUP` takes no argument and touches no memory.
    unsafe { ffi::ioctl_raw(terminal.as_raw_fd(), TIOCVHANGUP, 0) }?;
    Ok(())
}

fn console() -> io::Result<std::fs::File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(ffi::O_CLOEXEC | ffi::O_NOCTTY)
        .open("/dev/tty0")
}

/// The first virtual terminal no process holds open.
pub fn free_vt() -> io::Result<u16> {
    let mut number: c_int = 0;
    // SAFETY: `VT_OPENQRY` writes one `int`.
    unsafe { ffi::ioctl_ptr(console()?.as_raw_fd(), VT_OPENQRY, &mut number) }?;
    u16::try_from(number)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| io::Error::other("no free virtual terminal"))
}

/// Switches to VT `number` and waits until it is shown.
pub fn activate_vt(number: u16) -> io::Result<()> {
    let console = console()?;
    // SAFETY: `VT_ACTIVATE`/`VT_WAITACTIVE` take the VT number by value.
    unsafe {
        ffi::ioctl_raw(console.as_raw_fd(), VT_ACTIVATE, usize::from(number))?;
        ffi::ioctl_raw(console.as_raw_fd(), VT_WAITACTIVE, usize::from(number))?;
    }
    Ok(())
}

#[repr(C)]
#[derive(Default)]
struct VtStat {
    active: u16,
    signal: u16,
    state: u16,
}

/// The VT on screen.
pub fn active_vt() -> io::Result<u16> {
    let mut state = VtStat::default();
    // SAFETY: `VT_GETSTATE` writes one `struct vt_stat`, which holds no pointer.
    unsafe { ffi::ioctl_ptr(console()?.as_raw_fd(), VT_GETSTATE, &mut state) }?;
    Ok(state.active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pam_transactions_start_and_end() {
        // `other` exists on every PAM system; nothing is authenticated.
        let pam = Pam::start("other", "root").unwrap();
        assert!(pam.env().iter().all(|(name, _)| !name.is_empty()));
        // The account comes back as given while no module maps it.
        assert_eq!(pam.user().unwrap(), "root");
        assert!(!pam.wrong_credentials());
    }
}
