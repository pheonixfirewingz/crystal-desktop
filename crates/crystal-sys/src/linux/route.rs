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

/// `RTMGRP_LINK`, `RTMGRP_IPV4_IFADDR`, and `RTMGRP_IPV6_IFADDR`.
const LINK_GROUP: u32 = 0x1;
const ADDRESS_GROUPS: u32 = 0x10 | 0x100;

impl Monitor {
    /// Link and IPv4/IPv6 address changes.
    pub fn open() -> io::Result<Self> {
        Self::subscribe(LINK_GROUP | ADDRESS_GROUPS)
    }

    /// Link changes only: no wakeups for address events such as IPv6
    /// lifetime refreshes, which arrive every few dozen seconds.
    pub fn links_only() -> io::Result<Self> {
        Self::subscribe(LINK_GROUP)
    }

    fn subscribe(groups: u32) -> io::Result<Self> {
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
            groups,
        };
        // SAFETY: address is live and matches the specified length.
        unsafe { ffi::bind(fd, &address, std::mem::size_of_val(&address) as u32) }?;
        // Wireless-extension events (a scan finishing) arrive as RTM_NEWLINK
        // and carry nothing a link snapshot shows: dropped in the kernel,
        // they never wake the process. Without the filter they only cost a
        // wakeup, so a failure to attach it is ignored.
        let program = wireless_event_filter();
        let filter = ffi::SockFprog {
            len: program.len() as u16,
            filter: program.as_ptr(),
        };
        // SAFETY: `filter` points at `program`, which outlives the call (the
        // kernel copies it).
        let _ = unsafe {
            ffi::setsockopt(
                fd,
                ffi::SOL_SOCKET,
                ffi::SO_ATTACH_FILTER,
                (&raw const filter).cast(),
                std::mem::size_of_val(&filter) as u32,
            )
        };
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
                // The socket buffer overflowed: events were lost, so assume a change.
                Err(e) if e.raw_os_error() == Some(ffi::ENOBUFS) => changed = true,
                Err(e) => return Err(e),
            }
        }
        Ok(changed)
    }
}

/// A classic BPF socket filter that drops `RTM_NEWLINK` messages whose
/// attributes are `IFLA_IFNAME` then `IFLA_WIRELESS` (how the kernel sends
/// wireless-extension events) and accepts everything else. Netlink is
/// host-endian; Crystal's Linux target is little-endian x86_64. Every load
/// is bounds-checked first, since an out-of-range load drops the message.
fn wireless_event_filter() -> Vec<ffi::SockFilter> {
    const LD_B_ABS: u16 = 0x30;
    const LD_B_IND: u16 = 0x50;
    const LD_W_LEN: u16 = 0x80;
    const LDX_W_LEN: u16 = 0x81;
    const LDX_MEM: u16 = 0x61;
    const ST: u16 = 0x02;
    const TAX: u16 = 0x07;
    const ADD_K: u16 = 0x04;
    const ADD_X: u16 = 0x0c;
    const AND_K: u16 = 0x54;
    const LSH_K: u16 = 0x64;
    const JEQ_K: u16 = 0x15;
    const JGE_K: u16 = 0x35;
    const JGT_X: u16 = 0x2d;
    const RET_K: u16 = 0x06;
    const ACCEPT: usize = 27;
    const DROP: usize = 26;
    const IFINFO_END: u32 = 16 + 16; // nlmsghdr + ifinfomsg
    // (code, k, jump-if-true target, jump-if-false target); targets are
    // instruction indices, `None` means the next instruction.
    let steps: [(u16, u32, Option<usize>, Option<usize>); 28] = [
        (LD_B_ABS, 4, None, None), // nlmsg_type, low byte
        (JEQ_K, 16, None, Some(ACCEPT)),
        (LD_B_ABS, 5, None, None),
        (JEQ_K, 0, None, Some(ACCEPT)),
        (LD_W_LEN, 0, None, None),
        (JGE_K, IFINFO_END + 8, None, Some(ACCEPT)),
        (LD_B_ABS, IFINFO_END + 2, None, None), // first attribute type
        (JEQ_K, 3, None, Some(ACCEPT)),         // IFLA_IFNAME
        (LD_B_ABS, IFINFO_END + 1, None, None), // its length
        (LSH_K, 8, None, None),
        (TAX, 0, None, None),
        (LD_B_ABS, IFINFO_END, None, None),
        (ADD_X, 0, None, None),
        (ADD_K, 3, None, None),
        (AND_K, 0xfffc, None, None),
        (ADD_K, IFINFO_END, None, None), // offset of the second attribute
        (ST, 0, None, None),
        (ADD_K, 4, None, None),
        (LDX_W_LEN, 0, None, None),
        (JGT_X, 0, Some(ACCEPT), None),
        (LDX_MEM, 0, None, None),
        (LD_B_IND, 2, None, None),       // second attribute type
        (JEQ_K, 11, None, Some(ACCEPT)), // IFLA_WIRELESS
        (LD_B_IND, 3, None, None),
        (AND_K, 0x3f, None, None), // without the nested/byte-order flags
        (JEQ_K, 0, Some(DROP), Some(ACCEPT)),
        (RET_K, 0, None, None),
        (RET_K, u32::MAX, None, None),
    ];
    steps
        .iter()
        .enumerate()
        .map(|(index, &(code, k, jt, jf))| {
            let offset = |target: Option<usize>| target.map_or(0, |t| (t - index - 1) as u8);
            ffi::SockFilter {
                code,
                jt: offset(jt),
                jf: offset(jf),
                k,
            }
        })
        .collect()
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
        let received = &buf[..n];
        while let (Some(nlmsg_len), Some(nlmsg_type)) = (
            super::bytes::u32_at(received, offset),
            super::bytes::u16_at(received, offset + 4),
        ) {
            let nlmsg_len = nlmsg_len as usize;
            let Some(payload) = received
                .get(offset..)
                .and_then(|rest| rest.get(..nlmsg_len))
                .and_then(|message| message.get(16..))
            else {
                break;
            };
            match nlmsg_type {
                NLMSG_DONE => return Ok(()),
                NLMSG_ERROR => {
                    if let Some(code) = super::bytes::i32_at(payload, 0)
                        && code < 0
                    {
                        return Err(io::Error::from_raw_os_error(-code));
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
    while let (Some(rta_len), Some(rta_type)) =
        (super::bytes::u16_at(data, 0), super::bytes::u16_at(data, 2))
    {
        let rta_len = usize::from(rta_len);
        let Some(value) = data.get(4..rta_len) else {
            break;
        };
        on_attr(rta_type & 0x3fff, value);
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
        let (Some(ifindex), Some(flags)) = (
            super::bytes::i32_at(payload, 4),
            super::bytes::u32_at(payload, 8),
        ) else {
            return;
        };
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
        let Some(ifindex) = super::bytes::i32_at(payload, 4) else {
            return;
        };
        let Some((_, link)) = entries.iter_mut().find(|(idx, _)| *idx == ifindex) else {
            return;
        };
        if link.addresses.len() >= 16 {
            return;
        }
        let mut local: Option<IpAddr> = None;
        let mut address: Option<IpAddr> = None;
        parse_rtattrs(&payload[8..], |attr_type, attr_val| {
            let parsed = match family {
                AF_INET => <[u8; 4]>::try_from(attr_val)
                    .ok()
                    .map(|octets| IpAddr::V4(Ipv4Addr::from(octets))),
                AF_INET6 => <[u8; 16]>::try_from(attr_val)
                    .ok()
                    .map(|octets| IpAddr::V6(Ipv6Addr::from(octets))),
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

    /// Runs the classic BPF subset the filter uses; `None` is an
    /// out-of-range load (the kernel drops the message).
    fn run(program: &[ffi::SockFilter], packet: &[u8]) -> Option<u32> {
        let (mut a, mut x, mut memory, mut pc) = (0u32, 0u32, [0u32; 16], 0usize);
        loop {
            let step = program[pc];
            pc += 1;
            let jump = |taken: bool| usize::from(if taken { step.jt } else { step.jf });
            match step.code {
                0x30 => a = u32::from(*packet.get(step.k as usize)?),
                0x50 => a = u32::from(*packet.get((x + step.k) as usize)?),
                0x80 => a = packet.len() as u32,
                0x81 => x = packet.len() as u32,
                0x61 => x = memory[step.k as usize],
                0x02 => memory[step.k as usize] = a,
                0x07 => x = a,
                0x04 => a = a.wrapping_add(step.k),
                0x0c => a = a.wrapping_add(x),
                0x54 => a &= step.k,
                0x64 => a <<= step.k,
                0x15 => pc += jump(a == step.k),
                0x35 => pc += jump(a >= step.k),
                0x2d => pc += jump(a > x),
                0x06 => return Some(step.k),
                code => panic!("unexpected opcode {code:#x}"),
            }
        }
    }

    fn message(kind: u16, header: usize, attributes: &[(u16, &[u8])]) -> Vec<u8> {
        let mut bytes = vec![0; 16 + header];
        bytes[4..6].copy_from_slice(&kind.to_ne_bytes());
        for (attribute, payload) in attributes {
            bytes.extend(((4 + payload.len()) as u16).to_ne_bytes());
            bytes.extend(attribute.to_ne_bytes());
            bytes.extend(*payload);
            bytes.resize(align4(bytes.len()), 0);
        }
        let length = bytes.len() as u32;
        bytes[0..4].copy_from_slice(&length.to_ne_bytes());
        bytes
    }

    #[test]
    fn filter_drops_only_wireless_extension_events() {
        let program = wireless_event_filter();
        assert!(program.len() <= u16::MAX as usize);
        // The kernel's wireless event: IFLA_IFNAME then IFLA_WIRELESS.
        let wireless = message(16, 16, &[(3, b"wlp1s0\0"), (11, &[0; 16])]);
        assert_eq!(wireless.len(), 64);
        assert_eq!(run(&program, &wireless), Some(0));
        // A real link change, an address change, and odd shapes pass.
        let link = message(16, 16, &[(3, b"wlp1s0\0"), (13, &[0; 4]), (16, &[6])]);
        let address = message(20, 8, &[(1, &[192, 168, 1, 2]), (3, b"wlp1s0\0")]);
        let deleted = message(17, 16, &[(3, b"eth0\0"), (11, &[0; 4])]);
        let truncated = message(16, 16, &[]);
        let mut short_name = message(16, 16, &[(3, b"x\0")]);
        short_name[32..34].copy_from_slice(&200u16.to_ne_bytes());
        for packet in [&link, &address, &deleted, &truncated, &short_name] {
            assert_eq!(run(&program, packet), Some(u32::MAX), "{packet:?}");
        }
    }

    #[test]
    fn hostname_and_links_succeed_via_direct_syscalls() {
        let host = hostname().expect("uname hostname");
        assert!(!host.is_empty());
        let _links = links().expect("rtnetlink links");
    }
}
