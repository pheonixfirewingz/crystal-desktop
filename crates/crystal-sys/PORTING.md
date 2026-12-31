# Porting `crystal-sys` to another OS

`crystal-sys` is Crystal's only operating-system boundary. Every other crate
talks to the host strictly through its public modules. `crystal-acceptance`'s
`portability` test enforces this by failing the build if any other crate
imports a platform `std::os` module (other than portable `raw` C types),
declares an `extern` block, links a native library, or uses inline assembly.

To bring Crystal up on a new operating system, implement a backend in
`crystal-sys` and leave every other crate untouched.

## Backend layout

```
src/lib.rs       public API: signatures, shared types, docs
src/linux/       reference implementation (Linux)
src/linux/arch/  its system call ABI, one file per CPU architecture
src/simd/        pixel vectors, one file per CPU family (every OS)
src/luna/        in-tree stub backend (template checked by `parity`)
```

`src/lib.rs` selects a backend from `target_os`. To add a new target:

1. Create `src/<os>/` mirroring the modules in `src/linux/`.
2. Wire `#[cfg(target_os = "<os>")]` into `src/lib.rs`.
3. Register the backend in the `parity` unit test so its signatures are
   checked against the reference backend automatically.
4. For capabilities that are not implemented yet, fail loudly (panic with
   `unimplemented!` or return `io::ErrorKind::Unsupported` where callers handle
   graceful degradation) rather than returning fake success.

### Another CPU architecture

Two parts of `crystal-sys` know the CPU. Only x86-64 has both today; aarch64
(Raspberry Pi 5, phones) is planned (`plan/roadmap_1_0.md`).

**System calls** (`src/linux/arch/<cpu>.rs`, Linux only, required). Copy
`x86_64.rs` and select the new file at the top of `src/linux/ffi.rs`. For
aarch64:

- Numbers come from `asm-generic/unistd.h`; the call is `svc 0` with the
  number in `x8`, arguments in `x0`–`x5`, and the result in `x0`.
- `poll` and `dup2` do not exist: use `ppoll` (a null signal mask, the
  timeout as a `timespec`) and `dup3`. `dup3` onto the same descriptor is an
  error where `dup2` succeeds, and callers rely on `dup2`.
- `O_NOFOLLOW` is `0o100000`; the x86-64 value means something else there.
- `c_char` is unsigned, so casts to `i8` pointers do not compile.
- Check every `#[repr(C)]` layout against the kernel headers; the layout
  tests name x86-64 but the sizes are the generic 64-bit ones.
- Kernels with 16 KiB pages exist (Raspberry Pi 5): never assume 4096.

**Pixel vectors** (`src/simd/<cpu>.rs`, every OS, optional). Without a file
the renderer uses plain loops, which the compiler vectorizes for any CPU.
With one it draws the same pixels faster. Implement the operations of
`portable.rs`, select the file in `src/simd.rs`, and run the test there,
which compares every operation. For NEON, which every aarch64 CPU has:
`vmulq_u16`, `vaddq_u16`, `vqaddq_u8` (`add_channels`), `vrhaddq_u8`
(`average`), and `vmull_u8` + `vmlal_u8` + `vrshrn_n_u16` (`mix`).

### Unix-family vs. native `std`

Crystal uses portable `std` directly (`std::fs`, `std::thread`,
`std::sync::mpsc`, `std::process::Command`, `std::time::Instant`, `std::env`).
On Unix-family targets, `crystal-sys` can re-export `std::os::fd` and
`std::os::unix::net` directly.

On a non-Unix target without `std::os::unix`, the backend defines `OwnedFd`,
`BorrowedFd`, `RawFd`, `UnixStream`, `UnixListener`, and `UnixDatagram` as
wrappers around the OS's native handle type with the same method surface. No
other crate needs to change either way.

## API surface and OS requirements

| `crystal-sys` API | Used by | Linux reference | What a target OS needs |
|---|---|---|---|
| `fd::{OwnedFd, BorrowedFd, RawFd, As*/From*/IntoRawFd}` | wayland, inner, nested, client, shell, comp | `std::os::fd` | Owned/borrowed descriptor or handle types with close-on-exec semantics |
| `fs::FileExt` (`read_exact_at`, `write_all_at`) | inner (SHM reads), nested (damage copies) | `pread` / `pwrite` | Positioned reads and writes at an explicit byte offset without moving the file cursor |
| `fs::is_socket` | shell, refract | `FileTypeExt::is_socket` | Query whether a path is a local socket node |
| `fs::is_block_device` | admin (disk encryption) | `FileTypeExt::is_block_device` | Query whether a path is a block device node |
| `fs::{is_executable, set_executable, set_mode, chown, symlink}` | lattice, greeter | `chmod`, `chown`, `symlink(2)` | Read/update file permissions and ownership; create symbolic links |
| `fs::{device_id, owner_id, mode_bits}` | lattice (per-disk trash, thumbnailer trust) | `stat` (`st_dev`, `st_uid`, `st_mode`) | Tell which filesystem a file is on, who owns it, and its sticky bit |
| `fs::{create_private_dir, create_private_file, sync_filesystem}` | lattice (copying and moving) | `mkdir`/`open` with a mode, `syncfs` | Create files and directories that were never open to others, and flush one filesystem to its disk, reporting errors |
| `fs::open_regular` | opal (decoding) | `open(O_RDONLY \| O_NONBLOCK \| O_NOCTTY)`, `fstat` | Open a file for reading only when it is a regular file, without blocking on a FIFO or device |
| `fs::{read_as_user, StuckReads}` | greeter | root-owned `cat` run with the user's `setgroups`/`setresgid`/`setresuid`, `poll` with a deadline, `kill`; readers that survive `SIGKILL` are kept in `StuckReads` and reaped through their pidfds | Root reads a user-controlled path with only that user's access and groups; a stalled read is killed instead of blocking the caller, and too many stuck readers refuse new reads |
| `fs::{is_root_owned_and_protected, root_owned_file}` | comp, refract | `lstat`, `realpath`, `stat` (uid 0, no group/other write) | Verify that a file and its parent directories are owned by the system administrator and not writable by unprivileged users |
| `fs::{rename_noreplace, path_from_bytes, fd_path, statvfs}` | lattice, shell, refract | `renameat2(RENAME_NOREPLACE)` (else `link` + `unlink`, or a check and `rename`), raw path bytes, `/proc/self/fd/<n>`, `statvfs(2)` | Atomic non-overwriting rename (checked rename on filesystems without one), lossless raw-byte path decoding, fd-to-path lookup, and filesystem capacity queries |
| `fs::open_untrusted_file` | ui (notification `image-path`) | `open(O_NONBLOCK \| O_NOFOLLOW)`, `fstat` | Open a path another process names only if it is a regular file under a size cap, without following a final symbolic link or blocking on a FIFO |
| `fs::write_atomic` | admin, beryl, config | Portable (`std::fs`: a hidden sibling, `sync_all`, `rename`, directory `sync_all`; `set_mode` for an explicit mode) | Atomic whole-file replacement that refuses to follow or replace a symbolic link |
| `fs::MappedFile` (`open`, `bytes`) | renderer (shared system fonts) | `open` + `mmap(PROT_READ, MAP_PRIVATE)` | Read-only file mapping backed by the page cache (returning `Unsupported` falls back to reading the file) |
| `net::{UnixStream, UnixListener, UnixDatagram, listener_from_fd}` | wayland, inner, comp, shell, dbus, pulse, refract | `std::os::unix::net` | Local stream/datagram sockets (named and anonymous pairs) plus adopting an existing listening descriptor |
| `net::{send, send_with_fd, recv_with_fds}` (`MAX_RECV_FDS >= 8`) | wayland (SHM pools, keymaps, clipboard/DnD pipes) | `sendmsg` / `recvmsg` + `SCM_RIGHTS`, `MSG_CTRUNC` | Passing descriptors/handles over local sockets, with truncation detection |
| `net::{send_with_credentials, peer_pid, peer_uid, peer_executable}` | pulse, greeter, comp (a11y trust, inner client identity) | `SCM_CREDENTIALS`, `SO_PEERCRED`, `SO_PEERPIDFD` + executable lookup | Kernel-attested peer identity (uid/pid and executable path); `None` safely denies privileged access |
| `net::{take_inherited_stream, take_a11y_consumer, a11y_consumer_env}` | shell, lattice desktop, a11y consumers | `F_DUPFD_CLOEXEC` + `fstat` socket check + `close` | Adopt a pre-opened socket descriptor inherited from a parent process, close-on-exec, once |
| `shm::{memfd, pixel_memfd, Mapping, zero_pixels}` | nested, drm, client, shell, ui | `memfd_create`, `mmap(MAP_SHARED)`, `madvise(MADV_REMOVE)` | Anonymous, resizable, shareable memory objects mappable by multiple processes, plus optional page decommit |
| `shm::read_pixel_rows` | comp | `preadv` | Positioned scatter read from a shareable memory object, reading client buffers without mapping them |
| `shm::{sealable_memfd, seal, is_sealed, sealed_memfd, read_sealed}` | accessibility snapshots | `MFD_ALLOW_SEALING`, `F_ADD_SEALS`, `F_GET_SEALS` | Permanently seal a shared memory object against resize/writes and let receivers verify the seal before reading |
| `pipe::nonblocking_read_pipe` | client (clipboard/DnD) | `pipe2(O_CLOEXEC)` + `O_NONBLOCK` on read end | Anonymous pipe with a nonblocking read end |
| `pipe::set_capacity` | capture (frames into GStreamer) | `fcntl(F_SETPIPE_SZ)` | A larger pipe buffer, so a frame takes few wakeups; optional (callers go on without it) |
| `pipe::PeerWriter` (`new`, `write`) | comp (pastes the compositor serves) | reopening `/proc/self/fd/<n>` with `O_NONBLOCK`, `sendmsg(MSG_DONTWAIT)` | Writing to another process's pipe or socket without ever blocking, even if that process clears the nonblocking flag |
| `random::fill` | shell (Secret portal keys) | `getrandom(2)` | Kernel CSPRNG |
| `secret_session::{KeyPair, SessionKey, ALGORITHM, Encrypted}` | portal (Secret portal keys) | Portable computation on RustCrypto crates (`crypto-bigint` modular power in the RFC 2409 1024-bit group, `hkdf`/`sha2`, `aes`/`cbc` with PKCS#7), key and IV bytes from `random::fill`; the only third-party crates outside Opal (`SYS_ONLY_PACKAGES`) | The Secret Service's `dh-ietf1024-sha256-aes128-cbc-pkcs7` session. Pure computation, a LunaOS gap for now: a port builds the same crates (they need only `core`) and forwards to them, with keys and IVs from its `random::fill` |
| `secret::{zeroize, SecretString}` | comp (lock), shell (Polkit), refract, admin, portal (keyring) | Portable (volatile writes), no port work | Typed passwords wiped from memory when dropped, including every buffer they outgrow |
| `dirs::{home, config_home, data_home, state_home, cache_home, runtime_dir, data_dirs, config_dirs}` | every app, comp, config | Portable (`std::env`), no port work | The XDG base directories; an empty or relative value counts as unset |
| `packages::valid_name` | admin, refract | Portable, no port work | The root helper's check on package names |
| `process::{spawn, spawn_with_fd, user_id, parent_pid, name, signal_process, signal_process_started, exit_notifier}` | every crate that starts a child, quartz | `pre_exec`, `dup2`/`F_SETFD`, `close_range(CLOSE_RANGE_CLOEXEC)`, `getuid`, `/proc/<pid>/stat` (start time), `/proc/<pid>/comm`, `pidfd_open` + `pidfd_send_signal` | Spawn children with clean signal masks, full CPU affinity, the child environment, and inherited descriptors, query uid/ppid/name, send signals, and wait on child exit via a pollable handle |
| `process::spawn_confined` | lattice (thumbnailers) | `pre_exec`, `setsid`, `prlimit64`, `PR_SET_NO_NEW_PRIVS`, `unshare(CLONE_NEWUSER \| CLONE_NEWNET)`, `/proc/self/{uid_map,setgroups,gid_map}` | Start a parser of untrusted input in its own session with resource limits, no core dumps, and optionally no new privileges and no network |
| `process::launch_origin` | capture (portal), shell (app identity) | `/proc/<pid>/environ` (`APPIMAGE`, `APPDIR`, `FLATPAK_ID`), `/proc/<pid>/exe` | How another process was launched (AppImage, Flatpak, or its executable path); an empty origin when unknown |
| `process::{set_child_environment, apply_child_environment}` | shell (system proxy) | Portable (`std::process::Command::env`), no port work | Variables every later child gets or loses, without touching the running process's own environment |
| `process::{return_large_allocations, trim_heap, efficiency_core_count, prefer_efficiency_cores, set_timer_slack}` | comp, ui, shell, quartz, refract | `mallopt`, `malloc_trim`, `sched_setaffinity`, `PR_SET_TIMERSLACK` | Optional allocator trimming, hybrid E-core affinity, and timer coalescing (all may safely no-op) |
| `process::raise_open_file_limit` | comp | `prlimit64(RLIMIT_NOFILE)`, restored in spawned children | Soft descriptor limit raised to the hard limit at compositor start; returns the limit in force (may report a fixed per-task limit) |
| `pty::Pty` (`spawn`, `master`, `resize`, `wait`, `exit_notifier`, `hang_up`, `Drop`), `pty::PtyChild` (`AsFd`, `reap`) | onyx, refract, lattice | `openat("/dev/ptmx")` + `TIOCSPTLCK`/`TIOCGPTN`, `setsid`, `TIOCSCTTY`, `TIOCSWINSZ`, `pidfd_open`, `pidfd_send_signal(SIGHUP)`, `wait4(WNOHANG)` | Pseudoterminal allocation, controlling-terminal setup, window resize, hangup, and a pollable handle for a hung-up child so its owner reaps it from its own poll set (no thread per session) |
| `poll::{wait, PollFd, Waker, MAX_FDS}` | every event loop | `poll(2)` (`POLLPRI` for `PollFd::attribute_changed`, `MAX_FDS = 512`) + nonblocking `eventfd` | Block on descriptor readiness (readable, writable while output is queued, or both, or a changed kernel attribute) with an optional timeout, plus a cross-thread wakeable handle |
| `watch::DirectoryWatcher` (`empty`, `add`, `new`, `changed`, `changed_named`) | config, lattice | `inotify_init1(IN_NONBLOCK \| IN_CLOEXEC)` | Pollable directory change notifications (create, write-close, move, delete, attribute change); `changed_named` reports only events for one file name, the directory itself, or an overflow |
| `uevent::{UeventSocket, parse, parse_udev}` | shell (battery, backlight), lattice (USB), drm backend (display hotplug) | `AF_NETLINK` (`NETLINK_KOBJECT_UEVENT`, optional BPF subsystem filter on group 2) | Pollable hotplug/power/backlight device event stream, including subsystem-filtered subscriptions (shell falls back to minute sampling if absent) |
| `time::{local_time, monotonic, MONOTONIC_CLOCK_ID, now_unix_secs}` | shell, inner (`wp_presentation`), Beryl, Refract | `localtime_r`, `clock_gettime(CLOCK_MONOTONIC)`; `now_unix_secs` is portable `std::time::SystemTime` and needs no backend | Local wall-clock time with timezone, monotonic clock timestamps, and Unix time in seconds |
| `speech::{dispatcher_socket, connect_dispatcher, start_dispatcher, start_synthesizer}` | reader (screen reader) | speech-dispatcher SSIP socket under `XDG_RUNTIME_DIR`, `speech-dispatcher --spawn`, `espeak-ng` reading stdin | A per-user speech service to connect to (started on demand), or a synthesizer process that speaks text from its standard input and stops when killed |
| `signal::SignalStream` (`new`, `read`) | drm (VT switch, `SIGTERM`/`SIGINT`/`SIGHUP`) | `rt_sigprocmask` + `signalfd4` | Pollable queued signal delivery |
| `drm::{Card, Framebuffer, Cursor, HdrMetadata, Flip}` | drm backend, inner (`wp_presentation`) | Linux KMS/DRM ioctls, PRIME dma-buf, EDID/gamma/CTM/HDR/`IN_FORMATS`/`MODE_ID` properties, page-flip events | Every connected display with its connector name and physical size, a CRTC for each (`outputs` matches them so as many as possible light), scan-out buffers (`bytes_mut`, `pixels_mut`) and the layouts they may have, vblank and immediate page flips with pollable completion (`read_flip_events` gives each CRTC's last flip: its monotonic vblank time and sequence), seamless refresh changes, hardware cursor plane, gamma/colour matrix/EDID/HDR |
| `drm::{SyncobjDevice, SyncobjTimeline}` | inner (`wp_linux_drm_syncobj_v1`) | DRM timeline syncobj ioctls on the display's card descriptor (`Card::syncobj_device`) or, without one, a render node (`SyncobjDevice::open_device`) | Import a client's timeline, export a point as a sync file, signal and wait on points, sharing a descriptor already open |
| `gpu::{Device, Image, Pipeline, Frame, read_fence, write_fence}` | comp (Vulkan), crystal-ui | `libvulkan.so.1` + `DMA_BUF_IOCTL_*_SYNC_FILE` | GPU command submission, shareable tiled/linear buffers, pollable completion fences, and blocking read-back into a caller's reusable buffer (`Device::read_pixels_into`, for captures, also of an imported client buffer: `Device::import_dmabuf_readable`) (compositor falls back to software rendering if absent) |
| `input::{InputSession, InputDevice, SeatEvent, ScrollSource, Gesture, TabletEvent}` | drm backend | `libinput.so.10` + `libudev.so.1`, evdev fallback | Seat event stream with capability queries (`has_touch`) and LED control: keys, pointer motion and buttons, scrolling with its source (wheel clicks in 120ths, finger, continuous) and stops, touchpad swipe/pinch/hold gestures, touchscreen contacts as fractions of the screen, lid and tablet-mode switch events, and drawing tablets coming and going with their tools' proximity, tip, buttons, and axes (pressure, distance, tilt, rotation, slider, wheel). A port without gestures, touch, switches, or tablets sends none of those events |
| `xkb::{Keymap, State, ComposeState}` | comp, crystal-ui | `libxkbcommon.so.0` | XKB keymap compilation, layout/modifier/LED state, per-layout key levels (layout-independent shortcuts), and Compose tables |
| `vt::Console` | drm backend | `/dev/tty` VT ioctls | Graphics mode entry/exit and session/VT switching |
| `vt::ActiveVtWatch` (`open`, `active`) | greeter worker (input broker) | `/sys/class/tty/tty0/active`, notified on every switch (`POLLPRI`) | Which session is on screen, with a pollable notification when that changes |
| `input::{open_seat_device, revoke_device, use_device_broker, take_inherited_device_broker, BrokerReader, reply_broker_open}` | greeter worker, drm backend | `open(O_NOFOLLOW)` of `/dev/input/eventN` checked to be an input character device, `EVIOCREVOKE`, `SCM_RIGHTS` over the session's inherited socket (`CRYSTAL_INPUT_FD`) | A root broker opens a session's input devices only while it is on screen and revokes every handle it gave out when it leaves; the compositor opens devices (libinput's and the evdev fallback's) through it, so the user needs no access to the device nodes |
| `power::{battery, brightness, set_brightness, platform_profile, set_platform_profile, perform}` | shell, refract, greeter | `/sys/class/{power_supply,backlight}`, ACPI `platform_profile`, `/sys/power/state`, `zzz`/`loginctl`/`reboot`/`poweroff`/`systemctl` | Battery telemetry, display backlight control, power profiles, and suspend/reboot/power-off |
| `system::*` | shell (usage), quartz (Task Manager) | `/proc/*`, `/sys/fs/cgroup/*`, `/sys/devices/system/cpu/*/cpufreq`, DRM `fdinfo`, `/sys/class/*` | CPU (with frequency scaling), memory, process, cgroup, GPU memory, disk, network, and power statistics |
| `route::{Monitor, links, hostname}` | shell, refract | Linux rtnetlink + `uname` | Pollable network link/address change monitor, interface list, and hostname |
| `crash::CrashWatcher` | shell | inotify on `/var/lib/systemd/coredump` + `coredumpctl` | Pollable user crash notifications and stack-trace command (optional; degrades to no crashes) |
| `users::{by_name, by_uid, current, group, people, admin_groups, people_uids}` | admin, greeter, refract, shell (Polkit, Start), comp (lock), portal | NSS: `getpwnam_r`, `getpwuid_r`, `getpwent_r`, `getgrnam_r`, `getgrouplist`; `/etc/login.defs` for the people UID range | User and group lookups by name and ID with every group a user is in, and a listing of accounts, covering network and systemd-homed accounts as well as local ones |
| `session::{Pam, spawn, release_tty, free_vt, activate_vt, active_vt}` | greeter, comp (lock screen) | `libpam.so.0` (`PAM_USER` read back after authentication, wrong credentials told apart from locked or unavailable accounts), `setsid`/`TIOCSCTTY`/`setresuid`, `TIOCVHANGUP`, VT ioctls | Login authentication, session spawning with credentials, controlling terminal, and one inherited descriptor (3), hanging up a VT before it changes hands and after its session, and VT allocation |
| `rfkill::Rfkill` (`open`, `read`, `radios`, `set_blocked`) | shell (radios), refract, greeter | `/dev/rfkill` events and block requests | Radio kill switch state (Wi-Fi, Bluetooth) as a pollable event stream, and blocking or unblocking radios (optional; degrades to no radios) |
| `alsa::{cards, set_playback_*, set_capture_*, ControlMonitor}` | shell, refract | `/dev/snd/controlC*` | Direct kernel audio mixer fallback when PipeWire/PulseAudio are not running (optional) |

### Linux only

`process::spawn_with_fds` and `x11::X11Sockets` exist only on Linux. They
serve X11 apps (XWayland through `xwayland-satellite`), a Linux legacy
LunaOS does not carry: the LunaOS backend has no stub for them and
`crystal-comp` builds no XWayland code there. The `linux_only_signatures`
test pins them instead of the parity test.

## Key architectural constraints

### Event loops and zero-wakeup idle

Every Crystal event loop blocks in `poll::wait` on real handles and wakes from
other threads through `poll::Waker`. Crystal never polls on a short timer: an
idle desktop must make zero wakeups. Any target OS backend should expose
readiness for sockets, PTYs, file/device watches, display vblanks, and signals
through the same wait primitive.

### Direct kernel vs. privileged / multi-session boundaries

Crystal handles everything that does not require root privilege or multi-session
coordination directly via `crystal-sys` and kernel/filesystem interfaces. See
[plan/linux_distro.md](../../plan/linux_distro.md#base-kernel-direct-paths--privilege-boundaries)
for the complete matrix of what is handled directly versus where privilege or
session coordination is required and why.

### Minimum set for a nested bring-up

You do not need every module at once to boot Crystal on a new OS. A minimal
nested or offscreen bring-up only needs:

1. Local sockets with descriptor/handle passing (`net`)
2. Anonymous shareable memory objects (`shm`)
3. Positioned file I/O (`fs::FileExt`) and nonblocking pipes (`pipe`)
4. Blocking readiness waits and cross-thread wakers (`poll`)
5. Process spawning (`process`) and monotonic/local time (`time`)

Direct-session graphics (`drm`, `gpu`, `input`, `xkb`, `vt`, `signal`),
terminal sessions (`pty`), live config reload (`watch`), and system telemetry
(`power`, `system`, `route`, `crash`, `users`, `session`, `rfkill`, `alsa`) can be filled
in incrementally; callers already degrade cleanly when optional hardware or
telemetry sources report unavailable.
