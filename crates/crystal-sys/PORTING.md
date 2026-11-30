# Porting crystal-sys to LunaOS

`crystal-sys` is Crystal's only operating-system boundary. Every other crate
reaches the host only through its public modules. `crystal-acceptance`'s
`portability` test fails the build if any other crate names a platform
`std::os` module (other than the portable `raw` C types), declares an
`extern` block, links a native library, or uses inline assembly. To bring
Crystal up on LunaOS, implement `src/luna/` and leave every other crate alone.

## How the backends fit together

```
src/lib.rs       public API: signatures, shared types, docs
src/linux/       real implementation (glibc + Linux UAPI, x86_64)
src/luna/        stub: identical signatures, each body is luna_gap!(...)
```

`lib.rs` picks the backend from `target_os` (`"linux"` or `"luna"`); any other
target is a compile error. The `parity` unit test compiles the stub on Linux
too and checks both backends against one written signature list, so the stub
cannot drift from the real implementation.

`luna_gap!` expands to `unimplemented!` with the facility the item needs.
Replace it with a real implementation, never with a success-returning
placeholder. This matches the libc policy in
`os/userspace/libc/POSIX-PROFILE.toml`: missing functions must fail loudly.

### Assumption: a unix-family Rust `std` for `x86_64-unknown-luna`

Crystal uses portable `std` directly: `std::fs`, `std::thread`,
`std::sync::mpsc`, `std::process::Command`, `std::time::Instant`, and
`std::env`. The stub also re-exports `std::os::fd` and
`std::os::unix::net`. Together these assume LunaOS ships a unix-family Rust
`std` target layered on Luna libc (`os/userspace/libc`). Luna libc is the
C-facing POSIX translation layer over the native ABI in
`os/kernel/luna-abi/src/lib.rs`.

If LunaOS instead gets a Luna-native `std` without `std::os::unix`, `src/luna/`
must define `OwnedFd`/`BorrowedFd`/`UnixStream` etc. as `luna_abi::Handle`
newtypes with the same method surface. No other crate changes in either case.

## API → LunaOS mapping

Native syscall names refer to `LUNA_SYSCALL_*` in
`os/userspace/libc/src/native.h`. Structures and constants refer to
`luna_abi`.

| crystal-sys API | Used by | Linux implementation | LunaOS backing | Status |
|---|---|---|---|---|
| `fd::{OwnedFd, BorrowedFd, RawFd, As*/From*/IntoRawFd}` | wayland, inner, nested, client, shell, comp | `std::os::fd` | `Handle` objects, translated to POSIX descriptor numbers through `DESCRIPTOR_CONTROL` (`RESOLVE`, `DUPLICATE_TO`, `CLOSE`, `SET_FLAGS` with `descriptor_flags::CLOSE_ON_EXEC`), `DESCRIPTOR_INSTALL`, and `HANDLE_CLOSE` | Available in libc |
| `fs::FileExt` (`read_exact_at`, `write_all_at`) | inner (SHM reads), nested (damage copies) | `pread`/`pwrite` | `IO_SUBMIT` with `IoOpcode::Read`/`Write`, an explicit `offset`, and no `io_flags::CURRENT_OFFSET` | Available natively; libc `pread`/`pwrite` not listed in the profile |
| `fs::is_socket` | shell, refract (wpa_supplicant discovery) | `FileTypeExt::is_socket` | `object_kind::SOCKET` in `ObjectMetadata` (`OBJECT_QUERY`, `object_property::BASIC_METADATA`) | Metadata kind exists; filesystem-named sockets do not |
| `fs::is_executable`, `fs::set_executable` | lattice (running programs and AppImages) | `PermissionsExt::mode` (`& 0o111`), `chmod` adding `x` where `r` is set | `ObjectMetadata::mode` (`OBJECT_QUERY`, `object_property::BASIC_METADATA`); no mode update | **Gap:** mode is readable, but no syscall changes it |
| `fs::set_mode`, `fs::chown` | greeter (its socket, and the login screen's config) | `chmod`, `chown` | Mode and owner updates on filesystem objects | **Gap:** no syscall changes mode or owner |
| `fs::symlink` | lattice (copying, and moving across filesystems, trees that hold symbolic links) | `std::os::unix::fs::symlink` (`symlink(2)`) | Filesystem symbolic-link creation | **Gap:** no symbolic-link creation syscall yet |
| `fs::is_root_owned_and_protected` | refract (trusting `sudo`, `pkexec`, and package managers only from root-owned, non-writable paths) | `MetadataExt::uid() == 0` and `mode() & 0o022 == 0` | Owner and mode in `ObjectMetadata` (`OBJECT_QUERY`, `object_property::BASIC_METADATA`) | **Gap:** not reported through `std::fs::Metadata` yet |
| `fs::statvfs` | refract (Storage panel capacity and mounted volumes) | `statvfs(2)` | Filesystem capacity query (total, free, and available bytes for a path) | **Gap:** no filesystem capacity query syscall yet |
| `net::{UnixStream, UnixListener, UnixDatagram}` | wayland, inner, comp, shell, dbus, pulse, refract | `std::os::unix::net` | `SOCKET` syscall: `SocketCreate { domain: address_family::UNIX, socket_type: STREAM / DGRAM }`, `socket_flags::PAIR` for `pair()`, and `SocketControl` `Bind`/`Listen`/`Connect`/`Accept` | **Gap:** family constant exists, but there is no Unix address form or local transport (see below) |
| `net::send` | wayland (all requests/events) | `sendmsg` with no control data | `SocketSend` on a connected UNIX stream | Gap, as above |
| `net::send_with_fd` | wayland → wl_shm pools, keymaps, clipboard/DnD pipes | `sendmsg` + `SCM_RIGHTS` | Transfer a duplicated `Handle` inside the socket message; the receiver installs it with `DESCRIPTOR_INSTALL` | **Gap:** no handle-passing socket messages |
| `net::recv_with_fds` / `MAX_RECV_FDS` (≥ 8) | wayland | `recvmsg` + `SCM_RIGHTS`, reporting `MSG_CTRUNC` | `SocketReceive` returning transferred handles, plus a truncation indicator | **Gap**, as above |
| `net::send_with_credentials` | pulse (PulseAudio native auth) | `sendmsg` + `SCM_CREDENTIALS` (pid/uid/gid) | Kernel-attested sender `TaskCredentials` attached to the message (`object_property::TASK_CREDENTIALS` gives the values) | **Gap:** no peer-credential attachment |
| `shm::memfd` | nested, client, shell (`wl_shm` buffers), inner tests | `memfd_create(MFD_CLOEXEC)` | An anonymous, resizable, handle-addressed memory object. The Wayland peer maps it shared through `MEMORY_MAP` | **Gap:** `MEMORY_MAP` (26) currently gives only private anonymous memory to the malloc arena; there is no shareable memory object |
| `shm::{sealable_memfd, seal, is_sealed}` (and `shm::sealed_memfd`, `shm::read_sealed` on top) | accessibility snapshots between apps, the compositor, and consumers | `memfd_create(MFD_CLOEXEC \| MFD_ALLOW_SEALING)`, `fcntl(F_ADD_SEALS, SHRINK \| GROW \| WRITE \| SEAL)`, `fcntl(F_GET_SEALS)` (`EINVAL` reports unsealed); readers use positioned reads, never a mapping | An anonymous memory object that its creator can make permanently immutable and fixed-size, and whose receiver can verify that state before reading | **Gap:** no shareable memory object (see gap 3) and no seals |
| `pipe::nonblocking_read_pipe` | client (clipboard/DnD transfers) | `pipe2(O_CLOEXEC)` + `fcntl(F_SETFL, O_NONBLOCK)` on the read end | `OBJECT_CREATE(create_kind::PIPE)` → `ObjectCreateResult`, `DESCRIPTOR_INSTALL` with `CLOSE_ON_EXEC`. Nonblocking mode needs a `FILE_STATUS` flag | Pipes available; **gap:** `file_status_flags` defines only `APPEND`, so there is no nonblocking flag |
| `random::fill` | shell (Secret portal application keys) | `getrandom(flags = 0)`, retried on `EINTR` and short reads | A kernel random source seeded at boot (CSPRNG reachable from user mode) | **Gap:** the native ABI has no random source |
| `process::spawn`, `process::spawn_with_fd` | comp (children with unblocked signal mask; shell socket inherited as fd 3) | `Command::pre_exec` + `pthread_sigmask(SIG_SETMASK)` (+ `dup2`) | `TASK_CREATE(task_operation::SPAWN_PROCESS, task_flags::INHERIT_HANDLES)` after `DESCRIPTOR_CONTROL(DUPLICATE_TO)` places the handle at descriptor 3 | Primitives available; CPL3 routing is still Bash-specific (see the profile's `remaining_gaps`) |
| `process::user_id` | dbus (`AUTH EXTERNAL`) | `getuid` | `OBJECT_QUERY(Handle::SELF, object_property::TASK_CREDENTIALS)` → `TaskCredentials` | Available (v1 reports the single root subject) |
| `pty::Pty::{spawn, master, resize, wait, exit_notifier}` + `Drop` | onyx, refract and lattice (password prompts) | `posix_openpt`/`grantpt`/`unlockpt`/`ptsname_r`, `fork`, `setsid`, `TIOCSCTTY`, `dup2`, `execvp`, `TIOCSWINSZ`, `kill(SIGHUP)`, `waitpid(WNOHANG)`, blocking `wait4` for `wait`, `pidfd_open` for `exit_notifier` | A PTY object pair over the kernel line discipline (`luna-kernel/src/term/pty.rs`); `TASK_CREATE` (`FORK_PROCESS` + `REPLACE_IMAGE`, or `SPAWN_PROCESS`); session and controlling-terminal assignment (`TASK_SESSION`, `TERMINAL_FOREGROUND_GROUP`); `OBJECT_QUERY(SET, TERMINAL_WINDOW_SIZE)`; `SIGNAL_CONTROL` to send `SIGHUP`; and a `WAIT_SET` `WAIT_ONE` on the task handle with `wait_flags::NONBLOCK` to reap it | **Gap:** the line discipline exists, but there is no user-visible PTY allocation (`posix_openpt`/`ptsname`) or `TIOCSCTTY` equivalent |
| `watch::DirectoryWatcher::{new, changed}` | config (live `config.json` reload) | `inotify_init1(IN_NONBLOCK \| IN_CLOEXEC)` watching `IN_CLOSE_WRITE \| IN_MOVED_TO \| IN_CREATE` | A directory change-notification object that reports `wait_events::READABLE` in a `WAIT_SET` | **Gap:** no change notification. Interim fallback: poll `OBJECT_TIMESTAMPS`/`BASIC_METADATA` |
| `uevent::UeventSocket::{open, read}`, `uevent::parse` | shell (battery and backlight changes for the taskbar and Quick Settings) | `socket(AF_NETLINK, SOCK_DGRAM \| SOCK_NONBLOCK \| SOCK_CLOEXEC, NETLINK_KOBJECT_UEVENT)` bound to group 1, nonblocking datagram reads | A device event stream (power-supply and backlight changes) that reports `wait_events::READABLE` in a `WAIT_SET` | **Gap:** no device event stream. Interim fallback: the shell samples battery and backlight once a minute on the clock boundary |
| `time::local_time` | shell (panel clock and date) | `time` + `localtime_r` | `OBJECT_QUERY(Handle::SYSTEM_CLOCK, CLOCK_SAMPLE)` with `clock_kind::REALTIME`, then libc `localtime_r` | Available, but libc v1 provides UTC only (no timezone database) |
| `time::monotonic` / `time::MONOTONIC_CLOCK_ID` | inner (`wp_presentation` clock and presentation timestamps) | `clock_gettime(CLOCK_MONOTONIC)` | `OBJECT_QUERY(Handle::SYSTEM_CLOCK, CLOCK_SAMPLE)` with `clock_kind::MONOTONIC` | Available in libc; the stub still needs wiring |
| `poll::wait` / `poll::PollFd` | every event loop (comp, inner, nested, drm, shell, client apps) | `poll(2)` on readability; `EINTR` reports zero ready | `WAIT_SET` `CREATE`/`REGISTER(wait_events::READABLE \| HANGUP)`/`WAIT` with `timeout_ns` (libc already maps `poll` onto wait sets) | **Gap:** wait sets exist natively, but the descriptors Crystal waits on (UNIX sockets, PTYs, change notification) do not |
| `poll::Waker::{new, wake, drain}` | inner (`Bell` wakes client threads and the compositor), shell (D-Bus thread) | nonblocking `eventfd` | A signalable event object registrable in a `WAIT_SET` | **Gap:** no user-visible event object |
| `shm::Mapping` / `shm::pixel_memfd` | nested (`wl_shm` buffers), drm (dumb buffers), client and shell (buffer fill) | `mmap(MAP_SHARED)`/`munmap` | `MEMORY_MAP` of a shareable memory object without `COPY_ON_WRITE` | **Gap:** no shared object mapping (see gap 3) |
| `shm::Mapping::pixels_mut` | crystal-ui (painting straight into its SHM buffers) | The page-aligned mapping viewed as `u32` | Same as `shm::Mapping` | **Gap:** no shared object mapping (see gap 3) |
| `net::take_inherited_stream` | shell, Lattice desktop (the compositor's authenticated socket, passed as a descriptor number in the environment) | `fcntl(F_GETFD)`, a close-on-exec `F_DUPFD_CLOEXEC` duplicate checked to be a socket (`fstat`), then `close` of the inherited original; each descriptor is taken once | Adopting a socket handle a parent task left to the child, without passing it on to the child's children | The stub goes through the unix-family `std` it assumes (`from_raw_fd` + `try_clone`, no socket check); **gap:** native handle inheritance |
| `net::peer_executable` | comp (accessibility `crystal_app`: is the peer one of Crystal's own executables) | `getsockopt(SO_PEERPIDFD)` (Linux 6.5), the pid from `/proc/self/fdinfo/<pidfd>`, `/proc/<pid>/exe` through `process::launch_origin`, then `pidfd_send_signal(pidfd, 0)` so a reused pid never answers; before 6.5 the `SO_PEERCRED` pid | A kernel-attested handle to the peer task taken from the socket, and the executable object that task runs | **Gap:** no peer task handle; the stub reports `None` (never a Crystal app), like `peer_pid` |
| `fs::root_owned_file` | comp (consumers are spawned, and peers count as Crystal apps, only from a root-owned install) | `lstat` (last component not a link), `realpath`, `stat` of the file and of every directory above it on both paths: uid 0, mode without `S_IWGRP`/`S_IWOTH` | Owner and permission attributes on file objects (`BASIC_METADATA`) and link resolution | **Gap:** no POSIX owner or mode bits |
| `net::take_a11y_consumer`, `net::a11y_consumer_env` (built on `take_inherited_stream`) | future accessibility consumers (`crystal-reader`, `crystal-agent`) | Removes `CRYSTAL_A11Y_FD` and `CRYSTAL_A11Y_KIND` from the environment (before any thread starts), then takes descriptor 3 close-on-exec | As `take_inherited_stream` | **Gap:** as `take_inherited_stream` |
| `process::spawn_with_fd` (descriptor already at its target) | comp | `fcntl(F_SETFD, 0)` instead of a no-op `dup2(fd, fd)`, so the descriptor survives `exec` | As `spawn_with_fd` | As `spawn_with_fd` |
| `shm::zero_pixels` | crystal-ui (clearing large transparent areas of its SHM buffers) | `madvise(MADV_REMOVE)` on the page-aligned interior, writing zeros elsewhere or when it fails | Decommitting pages of a shareable memory object so they read back as zero | **Gap:** no shared object mapping (see gap 3) |
| `fs::MappedFile` (`open`, `bytes`) | renderer (system font files under `/usr/share`, `/nix/store` or `/gnu/store`, shared through the page cache across all Crystal processes; user fonts are read) | `open` + `mmap(PROT_READ, MAP_PRIVATE)`/`munmap` | `MEMORY_MAP` of a file object, read-only, backed by the page cache | **Gap:** no file mappings (the stub returns `Unsupported`: the renderer then reads the file instead) |
| `process::return_large_allocations` | comp, shell, apps (startup) | glibc `mallopt(M_MMAP_THRESHOLD, 128 KiB)` | Luna libc `malloc` returning freed large blocks with `MEMORY_UNMAP` | **Gap:** no malloc tunables in Luna libc |
| `process::parent_pid` | comp (a command-line password manager may set the clipboard when it runs under the focused window) | the ppid field of `/proc/<pid>/stat` | A task-parent query (`OBJECT_QUERY` on a task) | **Gap:** no parent query; the stub reports `None`, so only the focused client sets the clipboard |
| `process::signal_process` | quartz (end task, force kill, suspend/resume) | `kill(pid, SIGTERM/SIGKILL/SIGSTOP/SIGCONT)` | `SIGNAL_CONTROL` delivery to a target task | **Gap:** no cross-task signal delivery from Crystal |
| `process::{efficiency_core_count, prefer_efficiency_cores, set_timer_slack}` | comp, ui, quartz, refract (hybrid E-core pinning and wakeup coalescing) | `/sys/devices/cpu_atom/cpus`, `cpu_capacity`, `sched_getaffinity`/`sched_setaffinity` (restored in child `pre_exec`), `prctl(PR_SET_TIMERSLACK)` | Hybrid CPU topology query, task CPU affinity, and timer slack for wait-set coalescing | **Gap:** no CPU affinity or timer-slack ABI yet |
| `power::{platform_profile, set_platform_profile}` | shell, refract (power modes and Power saver) | `/sys/firmware/acpi/platform_profile{,_choices}`, `cpu*/cpufreq/energy_performance_preference` | Power mode query and switch (firmware profile and CPU energy preference) | **Gap:** no ACPI platform-profile interface |
| `system::{cpu_times, per_cpu_times, memory, detailed_memory, processes, detailed_processes, cgroup_usage, gpu_memory_kib, disk_stats, net_stats, gpu_stats, power_stats, system_summary}` | shell (usage applet), quartz (Task Manager) | `/proc/stat`, `/proc/meminfo`, `/proc/PID/{status,stat,cmdline,io,smaps_rollup,cgroup}`, `/sys/fs/cgroup/<group>/{memory.stat,cgroup.procs}` (private memory of a service and its child groups), `/proc/PID/fd` + `fdinfo` of `/dev/dri` descriptors (`drm-client-id`, `drm-resident-*`, `drm-shared-*`: GPU memory per process, shared buffers counted half), `/proc/diskstats`, `/proc/net/dev`, `/sys/class/drm/card*`, `/sys/class/power_supply/*`, `/sys/class/powercap/intel-rapl*`, `/proc/cpuinfo`, `/proc/uptime`, `/proc/loadavg` | System queries for aggregate and per-CPU time, physical/swap/commit memory, task enumeration with I/O counters, block-device, interface, GPU, and power/energy counters, and host summary | **Gap:** no system or task statistics query |
| `process::exit_notifier` | comp (shell supervision) | `pidfd_open` | A task handle registered in a `WAIT_SET` for exit | Wait sets exist; **gap:** task handles are not yet waitable from Crystal's descriptor model |
| `signal::SignalStream::{new, read}` | drm (VT release/acquire, `SIGTERM`/`SIGINT`/`SIGHUP`) | `pthread_sigmask` + `signalfd` | `SIGNAL_CONTROL(SET_DISPOSITION)` with delivery queued to a waitable object, drained with `TAKE_PENDING` | **Gap:** no waitable signal queue |
| `drm::Card` (`outputs`, `create_framebuffer`, `set_crtc`, `page_flip`, `read_flip_events`, `set_master`, `save_crtc`/`restore_crtc`), `drm::Framebuffer` | drm | Legacy KMS ioctls on `/dev/dri/cardN`: `GETRESOURCES`/`GETCONNECTOR`/`GETENCODER`, dumb buffers + `ADDFB`, `SETCRTC`, `PAGE_FLIP` with event, `SET`/`DROP_MASTER` | A display-controller object: mode list, scan-out buffers, mode set and power-down, vblank-synchronized flip completion as `wait_events::READABLE` | **Gap:** LunaOS has no display driver |
| `drm::Card::{create_cursor, destroy_cursor, show_cursor, move_cursor}`, `drm::Cursor` | drm (hardware pointer) | `GET_CAP` (`CURSOR_WIDTH`/`HEIGHT`), an ARGB8888 dumb buffer, and legacy `MODE_CURSOR` (`BO` to set or hide, `MOVE` to position) | A cursor plane on the display object: a small premultiplied ARGB image and a position, updated without a frame | **Gap:** no display driver |
| `drm::Card::{import_framebuffer, device_number}` | drm (GPU scan-out) | `PRIME_FD_TO_HANDLE` + `ADDFB2` with modifiers; `fstat` for the `dev_t` | Registering a shared GPU buffer object as a display framebuffer | **Gap:** no display driver |
| `drm::Card::{gamma_size, gamma, set_gamma, edid, hdr_capable, set_hdr}`, `drm::HdrMetadata` | drm (Night Light, ICC calibration, HDR) | Legacy `GETCRTC` (`gamma_size`), `GETGAMMA`/`SETGAMMA`; connector properties via `OBJ_GETPROPERTIES`/`GETPROPERTY`/`GETPROPBLOB` (`EDID`) and `OBJ_SETPROPERTY` with a `CREATEPROPBLOB` `hdr_output_metadata` blob (`HDR_OUTPUT_METADATA`, `Colorspace` = `BT2020_RGB`, `max bpc` = 10, restored on SDR) | A display pipe's gamma table, the connected display's EDID, and HDR signalling (PQ static metadata, BT.2020 colorimetry, 10-bit link) | **Gap:** no display driver |
| `gpu::{Device, Image, Pipeline, Frame}` (open, `open_hardware`, `release_completed`, modifiers, create/scan-out/import images in 8-bit, 10-bit (`XR30`/`AR30`/`XB30`/`AB30`), and half-float (`AB4H`, HDR composition) formats, pipelines per target format (`create_pipeline_for`), upload, `prepare_sample`, draw, `clear`, `wait`, `submit`, `read_pixels`) | comp (Vulkan composition), crystal-ui (apps rendering into dma-bufs) | `dlopen("libvulkan.so.1")` and hand-written Vulkan 1.3 FFI: dynamic rendering, push descriptors, `vkCmdClearAttachments`, DRM format modifiers, dma-buf export/import, foreign queue ownership, `SYNC_FD` semaphores (uploads go in a setup command buffer submitted ahead of the frame's); `open_hardware` sets `VK_LOADER_DRIVERS_SELECT` to the Vulkan driver of the DRM device's kernel driver (from `/sys/dev/char/M:m/device/driver`) during instance creation, or `VK_LOADER_DRIVERS_DISABLE` for software ICDs when it is unknown, so unused drivers (and LLVM, which lavapipe and RADV link) are never loaded; it only changes the environment while the process has one thread (`/proc/self/task`), otherwise it loads every driver like `open` | A GPU driver interface: command submission, shareable buffer objects with layout descriptions, completion fences as waitable handles | **Gap:** no GPU driver; the compositor falls back to the software renderer |
| `gpu::{read_fence, write_fence}` | comp (waits on client rendering; fences its scan-out buffers so page flips wait for the GPU), crystal-ui (publishes its rendering) | `DMA_BUF_IOCTL_EXPORT_SYNC_FILE` / `IMPORT_SYNC_FILE` | Reading and attaching the completion fence of a shared GPU buffer object | **Gap:** no GPU driver |
| `input::InputSession` (`open`, `configure`, `set_leds`, `suspend`, `resume`, `read`, `device_count`, `device_names`) | drm (primary seat input) | `dlopen("libinput.so.10")` + `libudev.so.1` seat session (`seat0`), clickpad button areas, DWT, keyboard LEDs, gestures ignored by default | A seat-wide keyboard/pointer input service delivering translated `SeatEvent`s | **Gap:** no seat/pointer input service yet |
| `input::InputDevice` (`open`, `name`, `supports`, `has_property`, `abs_range`, `grab`, `set_leds`, `read`) | drm (evdev fallback) | evdev `EVIOCGBIT`/`EVIOCGPROP`/`EVIOCGABS`/`EVIOCGNAME`/`EVIOCGRAB`, `EV_LED` writes, nonblocking `input_event` reads | A keyboard/pointer event-stream object with capability queries | **Gap:** `luna-module-i8042-keyboard` exists without a user device; no pointer driver |
| `xkb::{Keymap, State, ComposeState}` (`from_names`, `from_string`, `to_string`, `num_layouts`, `layout_name`, `new_state`, `new_compose`, `update_key`, `update_mask`, `set_locked_layout`, `modifiers`, `leds`, `mod_active`, `key_sym`, `key_utf8`, `feed`, `reset`) | comp (DRM keymap compilation, modifier/group/LED tracking, lock screen), crystal-ui (client XKB translation, AltGr, dead keys, Compose sequences) | `dlopen("libxkbcommon.so.0")` with RMLVO compilation, V1 text serialization, key/mask state, and locale Compose tables | XKB keymap compilation, multi-layout group state, and Compose tables | **Gap:** no `libxkbcommon` port yet |
| `vt::Console` (`open_controlling`, `enter_graphics`, `acknowledge_release`/`acknowledge_acquire`, `switch_to`, `keep_graphics_on_drop`, `restore`) | drm | `/dev/tty` VT ioctls: `KDSETMODE`, `KDGKBMODE`/`KDSKBMODE`, `VT_SETMODE(VT_PROCESS)` with `SIGUSR1`/`SIGUSR2`, `VT_RELDISP`, `VT_ACTIVATE` | A seat/session-switch service | **Gap:** no session switching |
| `std::time::Instant` (portable `std`, not in crystal-sys) | core, comp, shell, client, onyx, lattice | `clock_gettime(CLOCK_MONOTONIC)` | `CLOCK_SAMPLE` with `clock_kind::MONOTONIC` (HPET-backed) | Available in libc |

### Readiness and event loops

Every Crystal loop sleeps in `poll::wait` on real descriptors. Cross-thread
changes ring a `poll::Waker`. Nothing polls on a timer: energy use while idle
is a design requirement (see `CLAUDE.md`). The inner Wayland server still
runs one blocking thread per client, and each thread waits on its socket and
its own waker. On LunaOS, `poll::wait` maps directly onto a `WAIT_SET`, and
`Waker` needs a signalable event object.

### Direct-session devices

The `drm` backend (delivery step 9) uses `drm`, `input`, `vt`, and `signal`.
Their LunaOS backing needs:

- **Display scan-out:** a framebuffer or display-controller object with mode
  enumeration, CPU-mappable scan-out buffers, mode set and power-down, and
  page flip with vblank completion as a `wait_events::READABLE` source. The
  `LUNA_SYSCALL_MODULE_LOAD` driver model would host it. LunaOS has no
  display driver yet.
- **Input devices:** a keyboard/pointer event-stream object with capability
  queries (key, relative, absolute axes, touchpad properties). The
  `luna-module-i8042-keyboard` driver exists but has no user-space event
  device, and pointer input is absent.
- **Session switching and signals:** `SIGNAL_CONTROL` (`SET_DISPOSITION`,
  `TAKE_PENDING`) delivered to a waitable object, plus a seat or
  session-switch service replacing the Linux VT ioctls.
- **Shared mappings:** `MEMORY_MAP` with a memory-object handle and shared,
  non-copy-on-write semantics. The kernel VM (`mem/vm.rs`) has
  `MapFlags::{READ, WRITE, COPY_ON_WRITE}` but no shared object mapping.

## LunaOS gaps blocking a Crystal port

In rough dependency order:

1. **Local (Unix-domain) sockets.** `address_family::UNIX` validates, but
   `SocketAddress` holds only `SOCKET_ADDRESS_CAPACITY = 28` bytes, too small
   for a filesystem path (`sun_path` is 108). The socket table routes to the
   network service, which has no local transport. There are also no
   filesystem-named socket nodes or `socketpair`-backed connected pairs.
   Wayland, the shell channel, D-Bus, PulseAudio, and wpa_supplicant all need
   this.
2. **Handle passing over sockets (`SCM_RIGHTS`).** Wayland cannot work without
   it: `wl_shm` pools, keymaps, and clipboard/DnD pipes all transfer
   descriptors. The bootstrap kernel IPC queue (`object/ipc.rs`) carries only
   64 bytes of inline data and no handles.
3. **Shareable memory objects.** An anonymous, resizable object that two
   processes can map (`memfd` + `MAP_SHARED`). Today `MEMORY_MAP` serves only
   private anonymous growth.
4. **Positioned I/O in libc.** `pread`/`pwrite` over `IO_SUBMIT` with
   explicit offsets, if the unix-family `std` route is taken.
5. **Nonblocking descriptor status.** `file_status_flags` defines only
   `APPEND`; `O_NONBLOCK` for pipes and sockets needs a bit and wait-set
   integration.
6. **User-visible PTYs.** Allocation (`posix_openpt`, `grantpt`, `unlockpt`,
   `ptsname`), controlling-terminal assignment, and `TIOCSWINSZ`/`TIOCSCTTY`
   ioctl translation over the existing kernel line discipline.
7. **Generic process creation.** The profile records that CPL3 task-create,
   image-replace, process-wait, and job-control routing are still
   Bash-specific. Crystal spawns the shell, apps, and Onyx sessions.
8. **Peer credentials (`SCM_CREDENTIALS`).** Needed only for PulseAudio's
   native protocol. Without it the panel shows audio as unavailable; nothing
   else is affected.
9. **Directory change notification.** Needed for live configuration reload
   (inotify equivalent).
10. **Local time zones.** libc v1 implements UTC-only `localtime`.
11. **A Rust `std` target** for `x86_64-unknown-luna` (see the assumption
    above).

## Host paths outside the syscall boundary

Some Crystal features read Linux-specific *paths*, not syscalls. They already
degrade to explicit "unavailable" labels when a path is absent, so they do not
block a port. They should eventually come from LunaOS services:

- `/sys/class/net`, `/run/wpa_supplicant` (`CRYSTAL_WPA_CTRL`): network
  status in shell and refract. LunaOS: `IFACE_CONTROL` (`iface_operation::
  ENUMERATE`/`GET_INFO`).
- `/sys/class/power_supply`: battery in shell.
- `/proc/sys/kernel/osrelease`, `/proc/cpuinfo`, `/proc/meminfo`: refract's
  About page.
- `$XDG_RUNTIME_DIR`: inner Wayland socket and PulseAudio/D-Bus discovery.

Lattice uses `fs::rename_noreplace` for atomic exclusive-destination moves
(Linux `renameat2(RENAME_NOREPLACE)`). The LunaOS filesystem operation must
leave both paths intact on a destination conflict. `fs::path_from_bytes`
decodes raw filesystem path bytes for freedesktop Trash metadata without a
UTF-8 conversion. `fs::fd_path` resolves an open file descriptor to its path (`/proc/self/fd/<n>`
on Linux; used by `crystal-shell`'s `OpenURI` portal for `OpenFile`/`OpenDirectory`).
`net::listener_from_fd` adopts a listening socket descriptor as a non-blocking
`UnixListener` for `wp_security_context_v1` in `crystal-comp`.

`DirectoryWatcher` (`empty`, `add`, `new`, `changed`) also subscribes to
deletes, moves out, attribute changes, and moves or deletions of watched
directories on one pollable descriptor.

`crash::CrashWatcher::{open, changed, crashes, report_command}` serves the
shell's crash notifications. On Linux it watches systemd-coredump's store
(`/var/lib/systemd/coredump`) with inotify, parses its file names
(`core.<comm>.<uid>.<boot id>.<pid>.<µs>`) for the calling user's crashes in
this boot (`/proc/sys/kernel/random/boot_id`), and builds a
`coredumpctl info` command for the report. LunaOS needs a crash record
store with change notification and a stack-trace tool; until then the
shell reports no crashes.

`power::{battery, brightness, set_brightness, perform}` reads the Linux
`power_supply` and `backlight` classes, writes the first backlight's
brightness, and performs suspend (`/sys/power/state`) / reboot / power-off
transitions. LunaOS needs battery telemetry, a display backlight service, and
power-transition syscalls.

`auth::{current_username, verify_password}` resolves the active user via
`getpwuid_r` and verifies passwords through runtime-loaded `libpam.so.0` for
the compositor's built-in lock screen. LunaOS needs a user credential check.

`session::{Pam, user, spawn, release_tty, free_vt, activate_vt, active_vt}`
serves `crystal-greeter`, the display manager. `Pam` is a whole Linux-PAM
transaction (authenticate, account, expired-password change, credentials,
and the session `pam_systemd` registers with logind) over runtime-loaded
`libpam.so.0`. `user` resolves a user and their supplementary groups through
glibc NSS (`getpwnam_r`, `getgrouplist`) in the parent. `spawn` forks a
session process that only makes direct system calls before `exec`: `setsid`,
the VT as controlling terminal (`TIOCSCTTY`), raw `setgroups`/`setresgid`/
`setresuid` (one thread after fork, so no glibc set*id broadcast is needed),
and `chdir`; the VT is `chown`ed to the user meanwhile. VTs are found and
switched with `VT_OPENQRY`, `VT_ACTIVATE`/`VT_WAITACTIVE`, and `VT_GETSTATE`
on `/dev/tty0`. LunaOS needs a login authority, a user database, task
creation with credentials and a controlling terminal, and VT control; every
stub is a `luna_gap!`. `net::peer_uid` (`SO_PEERCRED`) lets the greeter
daemon check who connects; the stub answers `None`, which refuses the peer.

`route::{Monitor, links, hostname}` provides a pollable Linux rtnetlink
subscription for link and IPv4/IPv6 address changes (`Monitor::links_only`
for link changes alone), a bounded interface snapshot via rtnetlink dumps,
and the host name via `uname`. Wireless-extension events, which carry no
link state, are dropped by a socket filter so they never wake the process.
LunaOS needs equivalent snapshots and a network event stream.

`alsa::{cards, set_playback_volume, set_playback_muted, set_capture_volume, set_capture_muted, ControlMonitor}`
provides a direct kernel ALSA mixer fallback (`/dev/snd/controlC*`) when
neither PipeWire nor PulseAudio is running. LunaOS needs an audio mixer
service.
