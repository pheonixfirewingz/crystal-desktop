//! Linux rtnetlink route/interface monitor and direct-syscall snapshots.

use super::ffi;
use crate::route::Link;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsFd, BorrowedFd, FromRawFd};

const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const IFLA_IFNAME: u16 = 3;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;
const IFF_LOOPBACK: u32 = 8;
const IFF_UP_RUNNING: u32 = 0x41;

pub struct Monitor(File);

impl AsFd for Monitor {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Monitor {
    pub fn open() -> io::Result<Self> {
        // SAFETY: socket takes no pointers and returns a new descriptor on success.
        let fd = unsafe {
            ffi::socket(
                ffi::AF_NETLINK,
                ffi::SOCK_DGRAM | ffi::SOCK_NONBLOCK | ffi::SOCK_CLOEXEC,
                ffi::NETLINK_ROUTE,
            )
        }?;
        // SAFETY: fd was just allocated and ownership is unique.
        let file = unsafe { File::from_raw_fd(fd) };
        let address = ffi::SockaddrNl {
            family: ffi::AF_NETLINK as u16,
            pad: 0,
            pid: 0,
            groups: 1 | 0x10 | 0x100,
        }; // LINK, IPV4_IFADDR, IPV6_IFADDR
        // SAFETY: address is live and matches the specified length.
        unsafe { ffi::bind(fd, &address, std::mem::size_of_val(&address) as u32) }?;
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

fn align4(len: usize) -> usize {
    (len + 3) & !3
}

fn open_dump_socket() -> io::Result<File> {
    // SAFETY: socket takes no pointers and returns a new descriptor on success.
    let fd = unsafe {
        ffi::socket(
            ffi::AF_NETLINK,
            ffi::SOCK_DGRAM | ffi::SOCK_CLOEXEC,
            ffi::NETLINK_ROUTE,
        )
    }?;
    // SAFETY: fd was just allocated and ownership is unique.
    let file = unsafe { File::from_raw_fd(fd) };
    let address = ffi::SockaddrNl {
        family: ffi::AF_NETLINK as u16,
        pad: 0,
        pid: 0,
        groups: 0,
    };
    // SAFETY: address is live and matches the specified length.
    unsafe { ffi::bind(fd, &address, std::mem::size_of_val(&address) as u32) }?;
    Ok(file)
}

fn send_dump_request(
    sock: &mut File,
    msg_type: u16,
    seq: u32,
    payload_len: usize,
) -> io::Result<()> {
    let total_len = (16 + payload_len) as u32;
    let mut req = [0u8; 32];
    req[0..4].copy_from_slice(&total_len.to_ne_bytes());
    req[4..6].copy_from_slice(&msg_type.to_ne_bytes());
    req[6..8].copy_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    req[8..12].copy_from_slice(&seq.to_ne_bytes());
    sock.write_all(&req[..total_len as usize])
}

fn read_dump(sock: &mut File, mut on_msg: impl FnMut(u16, &[u8])) -> io::Result<()> {
    let mut buf = [0u8; 16384];
    loop {
        let n = match sock.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let mut offset = 0usize;
        while offset + 16 <= n {
            let nlmsg_len =
                u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap()) as usize;
            let nlmsg_type = u16::from_ne_bytes(buf[offset + 4..offset + 6].try_into().unwrap());
            if nlmsg_len < 16 || offset + nlmsg_len > n {
                break;
            }
            let payload = &buf[offset + 16..offset + nlmsg_len];
            match nlmsg_type {
                NLMSG_DONE => return Ok(()),
                NLMSG_ERROR => {
                    if payload.len() >= 4 {
                        let code = i32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        if code < 0 {
                            return Err(io::Error::from_raw_os_error(-code));
                        }
                    }
                    return Ok(());
                }
                _ => on_msg(nlmsg_type, payload),
            }
            offset += align4(nlmsg_len);
        }
    }
}

fn parse_rtattrs(mut data: &[u8], mut on_attr: impl FnMut(u16, &[u8])) {
    while data.len() >= 4 {
        let rta_len = u16::from_ne_bytes(data[0..2].try_into().unwrap()) as usize;
        let rta_type = u16::from_ne_bytes(data[2..4].try_into().unwrap()) & 0x3fff;
        if rta_len < 4 || rta_len > data.len() {
            break;
        }
        on_attr(rta_type, &data[4..rta_len]);
        let step = align4(rta_len);
        if step >= data.len() {
            break;
        }
        data = &data[step..];
    }
}

/// Direct rtnetlink interface and address snapshot (`RTM_GETLINK` + `RTM_GETADDR`).
pub fn links() -> io::Result<Vec<Link>> {
    let mut sock = open_dump_socket()?;
    let mut entries: Vec<(i32, Link)> = Vec::new();

    // `struct ifinfomsg` is 16 bytes; all-zero requests `AF_UNSPEC`.
    send_dump_request(&mut sock, RTM_GETLINK, 1, 16)?;
    read_dump(&mut sock, |kind, payload| {
        if kind != RTM_NEWLINK || payload.len() < 16 || entries.len() >= 64 {
            return;
        }
        let ifindex = i32::from_ne_bytes(payload[4..8].try_into().unwrap());
        let flags = u32::from_ne_bytes(payload[8..12].try_into().unwrap());
        if flags & IFF_LOOPBACK != 0 {
            return;
        }
        let mut name: Option<String> = None;
        parse_rtattrs(&payload[16..], |attr_type, attr_val| {
            if attr_type == IFLA_IFNAME {
                let end = attr_val
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(attr_val.len());
                name = Some(String::from_utf8_lossy(&attr_val[..end]).into_owned());
            }
        });
        let Some(name) = name else {
            return;
        };
        let sysfs = std::path::Path::new("/sys/class/net").join(&name);
        entries.push((
            ifindex,
            Link {
                name,
                up: flags & IFF_UP_RUNNING == IFF_UP_RUNNING,
                ethernet: std::fs::read_to_string(sysfs.join("type"))
                    .is_ok_and(|kind| kind.trim() == "1")
                    && !sysfs.join("wireless").exists(),
                addresses: Vec::new(),
            },
        ));
    })?;

    // `struct ifaddrmsg` is 8 bytes; all-zero requests `AF_UNSPEC`.
    send_dump_request(&mut sock, RTM_GETADDR, 2, 8)?;
    read_dump(&mut sock, |kind, payload| {
        if kind != RTM_NEWADDR || payload.len() < 8 {
            return;
        }
        let family = payload[0];
        let ifindex = i32::from_ne_bytes(payload[4..8].try_into().unwrap());
        let Some((_, link)) = entries.iter_mut().find(|(idx, _)| *idx == ifindex) else {
            return;
        };
        if link.addresses.len() >= 16 {
            return;
        }
        let mut local: Option<IpAddr> = None;
        let mut address: Option<IpAddr> = None;
        parse_rtattrs(&payload[8..], |attr_type, attr_val| {
            let parsed = match (family, attr_val.len()) {
                (AF_INET, 4) => Some(IpAddr::V4(Ipv4Addr::from(
                    <[u8; 4]>::try_from(attr_val).unwrap(),
                ))),
                (AF_INET6, 16) => Some(IpAddr::V6(Ipv6Addr::from(
                    <[u8; 16]>::try_from(attr_val).unwrap(),
                ))),
                _ => None,
            };
            if let Some(ip) = parsed {
                if attr_type == IFA_LOCAL {
                    local = Some(ip);
                } else if attr_type == IFA_ADDRESS {
                    address = Some(ip);
                }
            }
        });
        if let Some(ip) = local.or(address) {
            link.addresses.push(ip);
        }
    })?;

    Ok(entries.into_iter().map(|(_, link)| link).collect())
}

pub fn hostname() -> io::Result<String> {
    let mut uts = std::mem::MaybeUninit::<ffi::UtsName>::zeroed();
    // SAFETY: `uts` is writable storage for kernel `struct new_utsname`.
    unsafe { ffi::uname(uts.as_mut_ptr()) }?;
    // SAFETY: `uname` initialized `uts`.
    let uts = unsafe { uts.assume_init() };
    let end = uts
        .nodename
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(uts.nodename.len());
    Ok(String::from_utf8_lossy(&uts.nodename[..end]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_and_links_succeed_via_direct_syscalls() {
        let host = hostname().expect("uname hostname");
        assert!(!host.is_empty());
        let _links = links().expect("rtnetlink links");
    }
}
