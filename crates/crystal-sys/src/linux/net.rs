//! `sendmsg`/`recvmsg` with `SCM_RIGHTS` and `SCM_CREDENTIALS`.

use super::ffi::{self, Cmsghdr, Iovec, Msghdr, cmsg_align};
use crate::net::Received;
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

pub use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};

/// Control buffer capacity in `usize` words; holds one `SCM_RIGHTS` header
/// plus [`MAX_RECV_FDS`] descriptors.
const RECV_CONTROL_WORDS: usize = 10;
pub const MAX_RECV_FDS: usize =
    (RECV_CONTROL_WORDS * size_of::<usize>() - cmsg_align(size_of::<Cmsghdr>())) / size_of::<i32>();

// Wayland requests carry at most eight descriptors per message.
const _: () = assert!(MAX_RECV_FDS >= 8);

pub fn take_inherited_stream(fd: i32) -> io::Result<UnixStream> {
    use std::os::unix::fs::FileTypeExt;
    const F_GETFD: i32 = 1;
    // SAFETY: F_GETFD only reads descriptor flags; it fails on a closed one.
    if unsafe { ffi::fcntl(fd, F_GETFD) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is open (checked above) and stays open while borrowed;
    // only a close-on-exec duplicate is made from it here.
    let duplicate = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?;
    let file = std::fs::File::from(duplicate);
    if !file.metadata()?.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "inherited descriptor is not a socket",
        ));
    }
    // SAFETY: the parent handed this process the descriptor; the caller
    // (`crate::net::take_inherited_stream`) takes each one once, and nothing
    // else in Crystal owns it. Dropping it closes the inheritable original.
    drop(unsafe { OwnedFd::from_raw_fd(fd) });
    Ok(UnixStream::from(OwnedFd::from(file)))
}

pub fn send(stream: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
    // SAFETY: a null control pointer with zero length is a plain message.
    unsafe { send_message(stream, bytes, std::ptr::null_mut(), 0) }
}

pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut cred = ffi::Ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<ffi::Ucred>() as u32;
    // SAFETY: cred is writable and len holds its byte size.
    let status = unsafe {
        ffi::getsockopt(
            stream.as_raw_fd(),
            ffi::SOL_SOCKET,
            ffi::SO_PEERCRED,
            (&mut cred as *mut ffi::Ucred).cast(),
            &mut len,
        )
    };
    (status == 0 && len as usize == size_of::<ffi::Ucred>() && cred.pid > 0)
        .then_some(cred.pid as u32)
}

pub fn send_with_fd(stream: &UnixStream, bytes: &[u8], fd: BorrowedFd<'_>) -> io::Result<usize> {
    let header_len = size_of::<Cmsghdr>();
    let data_offset = cmsg_align(header_len);
    let control_len = data_offset + cmsg_align(size_of::<i32>());
    let mut control = [0usize; 3];
    debug_assert!(control_len <= size_of::<[usize; 3]>());
    let control_ptr = control.as_mut_ptr().cast::<u8>();
    // SAFETY: control is sized and aligned for cmsghdr plus one descriptor.
    unsafe {
        control_ptr.cast::<Cmsghdr>().write(Cmsghdr {
            len: header_len + size_of::<i32>(),
            level: ffi::SOL_SOCKET,
            kind: ffi::SCM_RIGHTS,
        });
        control_ptr
            .add(data_offset)
            .cast::<i32>()
            .write(fd.as_raw_fd());
    }
    // SAFETY: control holds one complete SCM_RIGHTS message of control_len bytes.
    unsafe { send_message(stream, bytes, control_ptr, control_len) }
}

pub fn send_with_credentials(stream: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
    let header_len = size_of::<Cmsghdr>();
    let data_offset = cmsg_align(header_len);
    let data_len = size_of::<ffi::Ucred>();
    let control_len = data_offset + cmsg_align(data_len);
    let mut control = [0usize; 4];
    if control_len > size_of::<[usize; 4]>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "credential control buffer is too small",
        ));
    }
    let control_ptr = control.as_mut_ptr().cast::<u8>();
    // SAFETY: the aligned control buffer has room for cmsghdr and ucred; the
    // identity calls take no arguments and cannot fail.
    unsafe {
        control_ptr.cast::<Cmsghdr>().write(Cmsghdr {
            len: header_len + data_len,
            level: ffi::SOL_SOCKET,
            kind: ffi::SCM_CREDENTIALS,
        });
        control_ptr
            .add(data_offset)
            .cast::<ffi::Ucred>()
            .write(ffi::Ucred {
                pid: ffi::getpid(),
                uid: ffi::getuid(),
                gid: ffi::getgid(),
            });
    }
    // SAFETY: control holds one complete SCM_CREDENTIALS message.
    unsafe { send_message(stream, bytes, control_ptr, control_len) }
}

/// # Safety
/// `control` must be null with `control_len == 0`, or point to
/// `control_len` readable bytes of well-formed, aligned control messages.
unsafe fn send_message(
    stream: &UnixStream,
    bytes: &[u8],
    control: *mut u8,
    control_len: usize,
) -> io::Result<usize> {
    let mut iov = Iovec {
        base: bytes.as_ptr().cast_mut(),
        len: bytes.len(),
    };
    let message = Msghdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &mut iov,
        iovlen: 1,
        control,
        controllen: control_len,
        flags: 0,
    };
    // SAFETY: every pointer in message stays valid for this blocking call and
    // sendmsg never writes through the payload iovec.
    let sent = unsafe { ffi::sendmsg(stream.as_raw_fd(), &message, 0) };
    if sent < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(sent as usize)
    }
}

pub fn recv_with_fds(
    stream: &UnixStream,
    buffer: &mut [u8],
    fds: &mut Vec<OwnedFd>,
) -> io::Result<Received> {
    let mut iov = Iovec {
        base: buffer.as_mut_ptr(),
        len: buffer.len(),
    };
    let mut control = [0usize; RECV_CONTROL_WORDS];
    let mut message = Msghdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: size_of::<[usize; RECV_CONTROL_WORDS]>(),
        flags: 0,
    };
    // SAFETY: message points to valid writable byte and ancillary buffers.
    let read = unsafe { ffi::recvmsg(stream.as_raw_fd(), &mut message, ffi::MSG_CMSG_CLOEXEC) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    let header_len = size_of::<Cmsghdr>();
    let data_offset = cmsg_align(header_len);
    let base = control.as_ptr().cast::<u8>();
    let mut offset = 0usize;
    while offset + header_len <= message.controllen {
        // SAFETY: offset is cmsg-aligned and within the received control length.
        let header = unsafe { &*base.add(offset).cast::<Cmsghdr>() };
        if header.len < header_len || offset + header.len > message.controllen {
            break;
        }
        if header.level == ffi::SOL_SOCKET && header.kind == ffi::SCM_RIGHTS {
            let count = (header.len - data_offset) / size_of::<i32>();
            for index in 0..count {
                // SAFETY: the descriptor array lies within this cmsghdr's length.
                let raw = unsafe {
                    base.add(offset + data_offset + index * size_of::<i32>())
                        .cast::<i32>()
                        .read()
                };
                if raw >= 0 {
                    // SAFETY: SCM_RIGHTS installed a fresh descriptor owned by us.
                    fds.push(unsafe { OwnedFd::from_raw_fd(raw) });
                }
            }
        }
        offset += cmsg_align(header.len);
    }
    Ok(Received {
        bytes: read as usize,
        control_truncated: message.flags & ffi::MSG_CTRUNC != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsFd;

    #[test]
    fn send_with_fd_writes_one_scm_rights_header() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let file = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(send_with_fd(&sender, b"frame", file.as_fd()).unwrap(), 5);
        let mut bytes = [0u8; 8];
        let mut iov = Iovec {
            base: bytes.as_mut_ptr(),
            len: bytes.len(),
        };
        let mut control = [0usize; 3];
        let mut message = Msghdr {
            name: std::ptr::null_mut(),
            namelen: 0,
            iov: &mut iov,
            iovlen: 1,
            control: control.as_mut_ptr().cast(),
            controllen: 24,
            flags: 0,
        };
        // SAFETY: all message pointers refer to writable storage for this call.
        assert_eq!(
            unsafe { ffi::recvmsg(receiver.as_raw_fd(), &mut message, 0) },
            5
        );
        let header = control.as_ptr().cast::<Cmsghdr>();
        // SAFETY: recvmsg produced a cmsghdr in the aligned control buffer.
        let (level, kind, received) = unsafe {
            (
                (*header).level,
                (*header).kind,
                control.as_ptr().cast::<u8>().add(16).cast::<i32>().read(),
            )
        };
        assert_eq!((level, kind), (1, 1));
        assert!(received >= 0);
        // SAFETY: the received descriptor is uniquely owned by this test.
        drop(unsafe { OwnedFd::from_raw_fd(received) });
    }

    #[test]
    fn descriptors_round_trip_and_share_contents() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let mut file = super::super::shm::memfd("crystal-sys-net").unwrap();
        file.write_all(b"shared").unwrap();
        send_with_fd(&sender, b"one", file.as_fd()).unwrap();
        let mut buffer = [0u8; 16];
        let mut fds = Vec::new();
        let received = recv_with_fds(&receiver, &mut buffer, &mut fds).unwrap();
        assert_eq!(
            received,
            Received {
                bytes: 3,
                control_truncated: false
            }
        );
        assert_eq!(&buffer[..3], b"one");
        let received_fd = fds.pop().unwrap();
        // SAFETY: F_GETFD (= 1) reads descriptor flags without side effects.
        let fd_flags = unsafe { ffi::fcntl(received_fd.as_raw_fd(), 1) };
        assert_ne!(
            fd_flags & 1,
            0,
            "received SCM_RIGHTS fd must be close-on-exec"
        );
        let mut copy = std::fs::File::from(received_fd);
        copy.rewind().unwrap();
        let mut contents = String::new();
        copy.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "shared");
    }

    #[test]
    fn peer_pid_reports_local_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(peer_pid(&a), Some(std::process::id()));
    }

    #[test]
    fn plain_and_credential_messages_arrive_without_descriptors() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        assert_eq!(send(&sender, b"plain").unwrap(), 5);
        assert_eq!(send_with_credentials(&sender, b"cred").unwrap(), 4);
        drop(sender);
        let mut buffer = [0u8; 16];
        let mut fds = Vec::new();
        let mut stream_bytes = Vec::new();
        loop {
            let received = recv_with_fds(&receiver, &mut buffer, &mut fds).unwrap();
            if received.bytes == 0 {
                break;
            }
            stream_bytes.extend_from_slice(&buffer[..received.bytes]);
        }
        assert_eq!(stream_bytes, b"plaincred");
        assert!(fds.is_empty());
    }
}
