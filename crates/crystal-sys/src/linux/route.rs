use super::ffi;
use crate::route::Link;
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::fs::File;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsFd, BorrowedFd, FromRawFd};

pub struct Monitor(File);

impl AsFd for Monitor {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Monitor {
    pub fn open() -> io::Result<Self> {
        // SAFETY: socket takes no pointers and returns a new descriptor on success.
        let fd = ffi::cvt(unsafe {
            ffi::socket(
                ffi::AF_NETLINK,
                ffi::SOCK_DGRAM | ffi::SOCK_NONBLOCK | ffi::SOCK_CLOEXEC,
                0,
            )
        })?;
        // SAFETY: fd was just allocated and ownership is unique.
        let file = unsafe { File::from_raw_fd(fd) };
        let address = ffi::SockaddrNl {
            family: ffi::AF_NETLINK as u16,
            pad: 0,
            pid: 0,
            groups: 1 | 0x10 | 0x100,
        }; // LINK, IPV4_IFADDR, IPV6_IFADDR
        // SAFETY: address is live and matches the specified length.
        ffi::cvt(unsafe { ffi::bind(fd, &address, std::mem::size_of_val(&address) as u32) })?;
        Ok(Self(file))
    }

    /// A notification or receive-queue overflow means the snapshot must be replaced.
    pub fn changed(&mut self) -> io::Result<bool> {
        let mut buf = [0; 8192];
        let mut changed = false;
        for _ in 0..64 {
            match self.0.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => changed = true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.raw_os_error() == Some(105) => changed = true,
                Err(e) => return Err(e),
            }
        }
        Ok(changed)
    }
}

#[repr(C)]
struct IfAddrs {
    next: *mut Self,
    name: *const c_char,
    flags: c_uint,
    address: *const u16,
    netmask: *const c_void,
    destination: *const c_void,
    data: *mut c_void,
}

unsafe extern "C" {
    fn getifaddrs(result: *mut *mut IfAddrs) -> c_int;
    fn freeifaddrs(result: *mut IfAddrs);
    fn gethostname(name: *mut c_char, len: usize) -> c_int;
}

/// libc's Linux interface snapshot uses rtnetlink dumps internally.
pub fn links() -> io::Result<Vec<Link>> {
    let mut head = std::ptr::null_mut();
    // SAFETY: head is writable and libc returns a linked list on success.
    ffi::cvt(unsafe { getifaddrs(&mut head) })?;
    let mut links: Vec<Link> = Vec::new();
    let mut cursor = head;
    // SAFETY: each non-null pointer and interface name in the list belongs to
    // libc's allocation. Address fields match the family at sockaddr offset 0.
    unsafe {
        while let Some(entry) = cursor.as_ref() {
            cursor = entry.next;
            if entry.flags & 8 != 0 {
                continue;
            } // IFF_LOOPBACK
            let name = CStr::from_ptr(entry.name).to_string_lossy();
            let index = match links.iter().position(|link| link.name == name) {
                Some(index) => index,
                None if links.len() < 64 => {
                    let sysfs = std::path::Path::new("/sys/class/net").join(name.as_ref());
                    links.push(Link {
                        name: name.into_owned(),
                        up: entry.flags & 0x41 == 0x41, // IFF_UP | IFF_RUNNING
                        ethernet: std::fs::read_to_string(sysfs.join("type"))
                            .is_ok_and(|kind| kind.trim() == "1")
                            && !sysfs.join("wireless").exists(),
                        addresses: Vec::new(),
                    });
                    links.len() - 1
                }
                None => continue,
            };
            let Some(family) = entry.address.as_ref() else {
                continue;
            };
            let bytes = entry.address.cast::<u8>();
            let ip = match *family {
                2 => IpAddr::V4(Ipv4Addr::from(bytes.add(4).cast::<[u8; 4]>().read())),
                10 => IpAddr::V6(Ipv6Addr::from(bytes.add(8).cast::<[u8; 16]>().read())),
                _ => continue,
            };
            if links[index].addresses.len() < 16 {
                links[index].addresses.push(ip);
            }
        }
        freeifaddrs(head);
    }
    Ok(links)
}

pub fn hostname() -> io::Result<String> {
    let mut name = [0_u8; 256];
    // SAFETY: name is a writable array of the length passed to libc.
    ffi::cvt(unsafe { gethostname(name.as_mut_ptr().cast(), name.len()) })?;
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    Ok(String::from_utf8_lossy(&name[..end]).into_owned())
}
