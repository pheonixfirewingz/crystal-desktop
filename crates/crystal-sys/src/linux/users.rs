//! User and group records through NSS (glibc `getpwnam_r`, `getpwuid_r`,
//! `getpwent_r`, `getgrnam_r`, `getgrouplist`), so accounts from
//! systemd-homed, LDAP or SSSD resolve like those in `/etc/passwd`.
//!
//! Each lookup grows its record buffer while NSS answers `ERANGE`, up to
//! [`MAX_BUFFER`], so a long GECOS field or a large group is not taken for
//! a missing one.

use crate::users::{Group, User};
use std::ffi::{CStr, CString, c_char, c_int};
use std::io;
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;

/// Largest record buffer tried before a lookup gives up.
const MAX_BUFFER: usize = 1 << 20;
/// Most supplementary groups read for one user (Linux `NGROUPS_MAX`).
const MAX_GROUPS: usize = 65_536;
const ERANGE: c_int = 34;
const ENOENT: c_int = 2;

unsafe extern "C" {
    fn getpwnam_r(
        name: *const c_char,
        pwd: *mut Passwd,
        buf: *mut c_char,
        buflen: usize,
        result: *mut *mut Passwd,
    ) -> c_int;
    fn getpwuid_r(
        uid: u32,
        pwd: *mut Passwd,
        buf: *mut c_char,
        buflen: usize,
        result: *mut *mut Passwd,
    ) -> c_int;
    fn setpwent();
    fn endpwent();
    fn getpwent_r(
        pwd: *mut Passwd,
        buf: *mut c_char,
        buflen: usize,
        result: *mut *mut Passwd,
    ) -> c_int;
    fn getgrnam_r(
        name: *const c_char,
        grp: *mut GroupRecord,
        buf: *mut c_char,
        buflen: usize,
        result: *mut *mut GroupRecord,
    ) -> c_int;
    fn getgrouplist(
        user: *const c_char,
        group: u32,
        groups: *mut u32,
        ngroups: *mut c_int,
    ) -> c_int;
}

#[repr(C)]
struct Passwd {
    name: *mut c_char,
    passwd: *mut c_char,
    uid: u32,
    gid: u32,
    gecos: *mut c_char,
    dir: *mut c_char,
    shell: *mut c_char,
}

#[repr(C)]
struct GroupRecord {
    name: *mut c_char,
    passwd: *mut c_char,
    gid: u32,
    members: *mut *mut c_char,
}

/// `setpwent`/`getpwent_r`/`endpwent` share one cursor per process.
static ENUMERATION: Mutex<()> = Mutex::new(());

/// Runs one reentrant NSS call, growing the buffer on `ERANGE`, and
/// converts the record while its strings are still in the buffer.
/// `Ok(None)` means no such entry (or the end of an enumeration).
fn reentrant<R, T>(
    mut call: impl FnMut(*mut R, *mut c_char, usize, *mut *mut R) -> c_int,
    convert: impl FnOnce(&R) -> T,
) -> io::Result<Option<T>> {
    let mut size = 4096;
    loop {
        let mut buffer = vec![0u8; size];
        let mut record = MaybeUninit::<R>::zeroed();
        let mut result: *mut R = ptr::null_mut();
        let status = call(
            record.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        );
        match status {
            ERANGE if size < MAX_BUFFER => size *= 4,
            0 | ENOENT if result.is_null() => return Ok(None),
            0 => {
                // SAFETY: on success NSS filled `record`, whose pointers
                // point into `buffer`, alive until the end of this scope.
                return Ok(Some(convert(unsafe { record.assume_init_ref() })));
            }
            code => return Err(io::Error::from_raw_os_error(code)),
        }
    }
}

fn text(pointer: *const c_char) -> String {
    if pointer.is_null() {
        String::new()
    } else {
        // SAFETY: NSS fills NUL-terminated strings into the lookup buffer.
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned()
    }
}

/// A record without its supplementary groups.
fn record(passwd: &Passwd) -> User {
    let shell = text(passwd.shell);
    User {
        name: text(passwd.name),
        uid: passwd.uid,
        gid: passwd.gid,
        gecos: text(passwd.gecos),
        home: PathBuf::from(text(passwd.dir)),
        shell: PathBuf::from(if shell.is_empty() {
            "/bin/sh".into()
        } else {
            shell
        }),
        groups: Vec::new(),
    }
}

/// Every group `name` is in, the primary group `gid` included.
fn group_list(name: &str, gid: u32) -> Vec<u32> {
    let Ok(cname) = CString::new(name) else {
        return vec![gid];
    };
    let mut groups = vec![0u32; 64];
    loop {
        let mut count = groups.len() as c_int;
        // SAFETY: `groups` holds `count` entries.
        let status = unsafe { getgrouplist(cname.as_ptr(), gid, groups.as_mut_ptr(), &mut count) };
        let count = count.max(0) as usize;
        if status >= 0 {
            groups.truncate(count.min(groups.len()));
            break;
        }
        // -1: `count` now says how many there are.
        if count <= groups.len() || count > MAX_GROUPS {
            groups.clear();
            break;
        }
        groups.resize(count, 0);
    }
    if !groups.contains(&gid) {
        groups.push(gid);
    }
    groups
}

fn complete(mut user: User) -> User {
    user.groups = group_list(&user.name, user.gid);
    user
}

fn not_found(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, what)
}

pub fn by_name(name: &str) -> io::Result<User> {
    let cname = CString::new(name).map_err(|_| io::ErrorKind::InvalidInput)?;
    reentrant(
        // SAFETY: every pointer is valid for the sizes given.
        |pwd, buf, len, result| unsafe { getpwnam_r(cname.as_ptr(), pwd, buf, len, result) },
        record,
    )?
    .map(complete)
    .ok_or_else(|| not_found(format!("no user {name}")))
}

pub fn by_uid(uid: u32) -> io::Result<User> {
    reentrant(
        // SAFETY: every pointer is valid for the sizes given.
        |pwd, buf, len, result| unsafe { getpwuid_r(uid, pwd, buf, len, result) },
        record,
    )?
    .map(complete)
    .ok_or_else(|| not_found(format!("no user with uid {uid}")))
}

pub fn list(keep: &mut dyn FnMut(&User) -> bool, limit: usize) -> Vec<User> {
    let mut kept: Vec<User> = Vec::new();
    {
        let _cursor = ENUMERATION.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the lock keeps other threads off the shared cursor.
        unsafe { setpwent() };
        while kept.len() < limit {
            let entry = reentrant(
                // SAFETY: every pointer is valid for the sizes given.
                |pwd, buf, len, result| unsafe { getpwent_r(pwd, buf, len, result) },
                record,
            );
            let Ok(Some(user)) = entry else {
                break;
            };
            if keep(&user) && !kept.iter().any(|seen| seen.name == user.name) {
                kept.push(user);
            }
        }
        // SAFETY: closes the cursor opened above.
        unsafe { endpwent() };
    }
    kept.into_iter().map(complete).collect()
}

pub fn group(name: &str) -> io::Result<Group> {
    let cname = CString::new(name).map_err(|_| io::ErrorKind::InvalidInput)?;
    reentrant(
        // SAFETY: every pointer is valid for the sizes given.
        |grp, buf, len, result| unsafe { getgrnam_r(cname.as_ptr(), grp, buf, len, result) },
        |record: &GroupRecord| {
            let mut members = Vec::new();
            let mut cursor = record.members;
            // SAFETY: `gr_mem` is a NULL-terminated array in the buffer.
            while !cursor.is_null() && !unsafe { *cursor }.is_null() {
                members.push(text(unsafe { *cursor }));
                cursor = unsafe { cursor.add(1) };
            }
            Group {
                name: text(record.name),
                gid: record.gid,
                members,
            }
        },
    )?
    .ok_or_else(|| not_found(format!("no group {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_users_through_nss() {
        let root = by_name("root").unwrap();
        assert_eq!((root.uid, root.gid), (0, 0));
        assert!(root.groups.contains(&0));
        assert_eq!(by_uid(0).unwrap().name, "root");
        assert_eq!(
            by_name("no-such-user-crystal").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(by_name("a\0b").is_err());
    }

    #[test]
    fn enumerates_and_filters_users() {
        let roots = list(&mut |user| user.uid == 0, 8);
        assert_eq!(roots.len(), 1);
        assert!(roots[0].groups.contains(&0));
        assert!(list(&mut |_| true, 0).is_empty());
        assert!(list(&mut |_| true, 2).len() <= 2);
    }

    #[test]
    fn looks_up_groups() {
        let root = group("root").unwrap();
        assert_eq!(root.gid, 0);
        assert_eq!(
            group("no-such-group-crystal").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
