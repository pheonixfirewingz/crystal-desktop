use super::{binary, session, wait_with_timeout};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SIZE: (u32, u32) = (1280, 720);
const MIB: u64 = 1024 * 1024;
const MB: u64 = 1_000_000;

fn create_idle_fixtures(
    root: &Path,
) -> io::Result<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)> {
    let folder = root.join("thousand-files");
    fs::create_dir(&folder)?;
    for index in 0..1000 {
        fs::write(folder.join(format!("note-{index:04}.txt")), [])?;
    }
    let note = root.join("memory-note.txt");
    let line = "Crystal acceptance memory fixture.\n";
    let mut content = line.repeat(MIB as usize / line.len());
    content.push_str(&line[..MIB as usize % line.len()]);
    fs::write(&note, content)?;

    // A full-HD picture for Opal: 8 MB decoded.
    let picture = root.join("picture.bmp");
    fs::write(&picture, gradient_bmp(1920, 1080))?;
    Ok((folder, note, picture))
}

fn check_memory_budgets(after: &BTreeMap<u32, Process>, failures: &mut Vec<String>) -> Result<()> {
    let rss = |name: &str| {
        after
            .values()
            .filter(|process| process.name == name)
            .map(|process| process.rss)
            .sum::<u64>()
    };
    let desktop = rss("crystal-comp") + rss("crystal-shell");
    let ceiling = 64 * MB + 64 * MB * u64::from(SIZE.0) * u64::from(SIZE.1) / (1920 * 1080);
    if desktop > ceiling {
        failures.push(format!(
            "compositor and shell RSS {desktop} exceeds {ceiling} bytes"
        ));
    }
    // The app budgets are for release builds (spec, "Memory"): a debug
    // build carries several MB more of its own code, so in debug they are
    // only reported.
    let enforce_app_budgets = !cfg!(debug_assertions);
    for (name, budget) in [
        ("crystal-onyx", 12),
        ("crystal-lattice", 16),
        ("crystal-refract", 12),
        ("crystal-beryl", 10),
        // 8.3 MB of it is the picture (15.8 MB measured, release).
        ("crystal-opal", 20),
    ] {
        let mut found = false;
        for (pid, process) in after.iter().filter(|(_, process)| process.name == name) {
            found = true;
            let rss = process.rss.saturating_sub(window_rss(*pid)?);
            if rss > budget * MB && !enforce_app_budgets {
                println!(
                    "{name} [{pid}] RSS excluding shared window buffers {rss} is over the \
                     release budget of {} bytes (debug build, not enforced)",
                    budget * MB
                );
            } else if rss > budget * MB {
                failures.push(format!(
                    "{name} [{pid}] RSS excluding shared window buffers {rss} exceeds {} bytes",
                    budget * MB
                ));
            }
        }
        if !found {
            failures.push(format!("{name} is missing from idle session"));
        }
    }
    if rss("crystal-shell") == 0 {
        failures.push("shell is missing from idle session".into());
    }
    Ok(())
}

/// Kills and reaps a spawned session child if the runner unwinds before waiting.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn id(&self) -> u32 {
        self.0.as_ref().expect("child still owned").id()
    }

    fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.0.as_mut().and_then(|child| child.stdout.take())
    }

    fn wait_with_timeout(mut self, timeout: Duration) -> io::Result<std::process::ExitStatus> {
        let mut child = self.0.take().expect("child still owned");
        wait_with_timeout(&mut child, timeout)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn idle_and_memory(root: &Path) -> Result<()> {
    let (folder, note, picture) = create_idle_fixtures(root)?;

    let mut command = session(root, SIZE, "aurora")?;
    let capture = root.join("idle-ready.ppm");
    command
        .arg("--capture").arg(&capture)
        .args(["--capture-delay-ms", "1000", "--exit-delay-ms", "40000"])
        .arg("--debug-app").arg(binary("crystal-lattice"))
        .arg("--debug-app-arg").arg(folder)
        .arg("--debug-app").arg(binary("crystal-refract"))
        .arg("--debug-app").arg(binary("crystal-beryl"))
        .arg("--debug-app-arg").arg(note)
        .arg("--debug-app").arg(binary("crystal-opal"))
        .arg("--debug-app-arg").arg(picture)
        .arg("--debug-app").arg(binary("crystal-onyx"))
        .args(["--debug-app-arg", "--no-animations", "--debug-app-arg", "--command",
            "--debug-app-arg", "i=0; while [ \"$i\" -lt 10060 ]; do printf 'Crystal acceptance line %s\\n' \"$i\"; i=$((i+1)); done"])
        .stdout(Stdio::piped());
    // Pick a window with room for startup and the full sample before the clock tick.
    let second = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() % 60;
    if second > 40 {
        std::thread::sleep(Duration::from_secs(61 - second));
    }
    // The host's audio server and system bus carry the host's own activity:
    // a sound playing anywhere (a client, a stream, its ports and links,
    // the sink suspending 5 s later) or a Wi-Fi roam wakes the shell, which
    // the sample would blame on Crystal. Like the session bus, they are cut
    // off; the shell falls back to ALSA control events, which host playback
    // does not raise.
    command
        .env("PIPEWIRE_REMOTE", "/nonexistent/crystal-acceptance")
        .env("PULSE_SERVER", "unix:/nonexistent/crystal-acceptance")
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            "unix:path=/nonexistent/crystal-acceptance",
        );
    command.arg("--log-host-pings");
    let mut child = ChildGuard(Some(command.spawn()?));
    let stdout = child.take_stdout().ok_or("missing session output")?;
    // Hyprland and other hosts ping the nested window (xdg_wm_base.ping)
    // every few seconds. Each ping wakes the compositor's main thread once;
    // that is the host's work, so the sample allows exactly those wakeups.
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let pings = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Instant>::new()));
    let reader_pings = std::sync::Arc::clone(&pings);
    // Not joined: a process that outlives the session may hold the pipe open.
    std::thread::spawn(move || {
        let mut ready = Some(ready_tx);
        for line in BufReader::new(stdout).lines().map_while(io::Result::ok) {
            if line == "host-ping" {
                reader_pings
                    .lock()
                    .expect("host ping mutex poisoned")
                    .push(Instant::now());
            } else if line.starts_with("captured ")
                && let Some(ready) = ready.take()
            {
                let _ = ready.send(());
            }
        }
    });
    let pings_between = |from: Instant, to: Instant| {
        pings
            .lock()
            .expect("host ping mutex poisoned")
            .iter()
            .filter(|at| **at >= from && **at <= to)
            .count() as u64
    };
    let measured: Result<()> = (|| {
        ready_rx
            .recv_timeout(Duration::from_secs(25))
            .map_err(|_| "idle session exited before all apps were mapped")?;
        // Let startup settle: frame releases, configure round trips, and the
        // terminal's finite output. Wait for one quiet second, up to 15 s.
        let settle_deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let start = Instant::now();
            let before = snapshot(child.id())?;
            std::thread::sleep(Duration::from_secs(1));
            let after = snapshot(child.id())?;
            let host = pings_between(
                start.checked_sub(PING_SLACK).unwrap_or(start),
                Instant::now() + PING_SLACK,
            );
            let failures = wakeup_failures(&before, &after, host, false)?;
            if failures.is_empty() {
                break;
            }
            if Instant::now() >= settle_deadline {
                return Err(format!(
                    "the session never went quiet after startup:\n{}",
                    failures.join("\n")
                )
                .into());
            }
        }
        let start = Instant::now();
        // The shell's clock timer may fire a moment either side of the
        // minute, so a boundary within a second of the window counts.
        let before_minute = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .saturating_sub(1)
            / 60;
        let before = snapshot(child.id())?;
        std::thread::sleep(Duration::from_secs(10));
        let after_minute = (SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 1) / 60;
        let after = snapshot(child.id())?;
        let host = pings_between(
            start.checked_sub(PING_SLACK).unwrap_or(start),
            Instant::now() + PING_SLACK,
        );
        let mut failures = wakeup_failures(&before, &after, host, before_minute != after_minute)?;
        for (pid, process) in &after {
            println!("{} [{pid}]: {} KiB RSS", process.name, process.rss / 1024);
        }
        println!("host pings during the idle sample: {host}");
        check_memory_budgets(&after, &mut failures)?;
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("\n").into())
        }
    })();
    // Startup, settling, and the sample fit inside `--exit-delay-ms` (40 s).
    let status = child.wait_with_timeout(Duration::from_secs(45))?;
    measured?;
    if !status.success() {
        return Err(format!("idle session exited with {status}").into());
    }
    Ok(())
}

/// A ping logged just outside the window may still have woken the thread
/// inside it (stdout and /proc are read at slightly different moments).
const PING_SLACK: Duration = Duration::from_millis(100);

/// Lists threads that woke between two snapshots. The compositor's main
/// thread may wake once per `host_pings`; the shell's main thread once when
/// the minute turned.
fn wakeup_failures(
    before: &BTreeMap<u32, Process>,
    after: &BTreeMap<u32, Process>,
    host_pings: u64,
    minute_turned: bool,
) -> Result<Vec<String>> {
    if before.keys().ne(after.keys()) {
        return Ok(vec!["a process joined or left the idle session".into()]);
    }
    let mut failures = Vec::new();
    for (pid, process) in after {
        let previous = &before[pid];
        if previous.threads.keys().ne(process.threads.keys()) {
            failures.push(format!(
                "{} [{pid}] changed threads during the idle sample",
                process.name
            ));
            continue;
        }
        for (tid, switches) in &process.threads {
            let wakeups = switches
                .checked_sub(previous.threads[tid])
                .ok_or("thread context switch counter went backwards")?;
            let main = tid == pid;
            let allowance = match process.name.as_str() {
                "crystal-comp" if main => host_pings,
                "crystal-shell" if main => u64::from(minute_turned),
                _ => 0,
            };
            if wakeups > allowance {
                failures.push(format!(
                    "{} [{pid}/{tid}] woke {wakeups} times (allowance {allowance})",
                    process.name
                ));
            }
        }
    }
    Ok(failures)
}

struct Process {
    name: String,
    rss: u64,
    threads: BTreeMap<u32, u64>,
}

fn snapshot(pid: u32) -> Result<BTreeMap<u32, Process>> {
    let mut children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))?
        .split_whitespace()
        .map(str::parse)
        .collect::<std::result::Result<Vec<u32>, _>>()?;
    children.push(pid);
    let mut processes = BTreeMap::new();
    for pid in children {
        let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
        let name = field(&status, "Name:")?.to_owned();
        let rss = field(&status, "VmRSS:")?
            .split_whitespace()
            .next()
            .ok_or("empty VmRSS")?
            .parse::<u64>()?
            * 1024;
        let mut threads = BTreeMap::new();
        for task in fs::read_dir(format!("/proc/{pid}/task"))? {
            let task = task?;
            let tid: u32 = task.file_name().to_string_lossy().parse()?;
            let status = fs::read_to_string(task.path().join("status"))?;
            threads.insert(tid, field(&status, "voluntary_ctxt_switches:")?.parse()?);
        }
        processes.insert(pid, Process { name, rss, threads });
    }
    Ok(processes)
}

fn field<'a>(status: &'a str, key: &str) -> Result<&'a str> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
        .ok_or_else(|| format!("/proc status is missing {key}").into())
}

/// Exclude only resident pages actually mapped as app window buffers.
fn window_rss(pid: u32) -> Result<u64> {
    let mut window = false;
    let mut bytes = 0;
    for line in BufReader::new(fs::File::open(format!("/proc/{pid}/smaps"))?).lines() {
        let line = line?;
        if let Some(kib) = line.strip_prefix("Rss:") {
            if window {
                bytes += kib
                    .split_whitespace()
                    .next()
                    .ok_or("empty smaps Rss")?
                    .parse::<u64>()?
                    * 1024;
            }
        } else if line
            .split_whitespace()
            .next()
            .is_some_and(|word| word.contains('-') && !word.ends_with(':'))
        {
            window = line.contains("/memfd:crystal-ui-slot ")
                || line.contains("/memfd:crystal-ui-ephemeral ")
                || line.contains("/memfd:crystal-ui-buffer ")
                || line.contains("/memfd:crystal-client-buffer ");
        }
    }
    Ok(bytes)
}

pub fn damage(root: &Path) -> Result<()> {
    let log = root.join("damage.log");
    let mut child = session(root, (1920, 1080), "aurora")?
        .args([
            "--deterministic",
            "--floating",
            "--damage-overlay",
            "--acceptance-drag",
            "--capture-delay-ms",
            "750",
            // The session exits after frame 60. A host that does not show the
            // nested window (another workspace) throttles frame callbacks to
            // about 1 Hz, so allow 60 throttled frames.
            "--exit-delay-ms",
            "80000",
            "--capture",
        ])
        .arg(root.join("drag-ready.ppm"))
        .arg("--debug-app")
        .arg(binary("crystal-beryl"))
        .stdout(fs::File::create(&log)?)
        .spawn()?;
    if !wait_with_timeout(&mut child, Duration::from_secs(85))?.success() {
        return Err("damage session failed".into());
    }
    let mut frame = 0;
    let mut expected = None;
    let mut observed = false;
    for line in BufReader::new(fs::File::open(log)?).lines() {
        let line = line?;
        if let Some(rects) = line.strip_prefix("drag ") {
            if frame > 0 && !observed {
                return Err(format!("drag frame {frame} submitted no damage").into());
            }
            let [old, new] = rectangles::<2>(rects)?;
            if old[1] != new[1]
                || old[2..] != new[2..]
                || new[0] <= old[0]
                || new[0] - old[0] >= old[2]
            {
                return Err(format!("invalid horizontal drag geometry: {line}").into());
            }
            expected = Some([old[0], old[1], new[0] + new[2], new[1] + new[3]]);
            frame += 1;
            observed = false;
        } else if let Some(rect) = line.strip_prefix("damage ")
            && let Some([left, top, right, bottom]) = expected
        {
            let [[x, y, w, h]] = rectangles::<1>(rect)?;
            if x < left || y < top || x + w > right || y + h > bottom {
                return Err(format!(
                    "drag frame {frame}: {line} exceeds old and new window bounds {expected:?}"
                )
                .into());
            }
            observed = true;
        }
    }
    if frame != 60 || !observed {
        return Err(format!("expected 60 damaged drag frames, saw {frame}").into());
    }
    println!("verified damage for 60 drag frames");
    Ok(())
}

fn rectangles<const N: usize>(line: &str) -> Result<[[i32; 4]; N]> {
    let fields = line
        .split_whitespace()
        .map(str::parse)
        .collect::<std::result::Result<Vec<i32>, _>>()?;
    let (rects, remainder) = fields.as_chunks::<4>();
    if !remainder.is_empty()
        || rects.len() != N
        || rects.iter().any(|rect| rect[2] <= 0 || rect[3] <= 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid damage geometry: {line}"),
        )
        .into());
    }
    Ok(rects.try_into()?)
}

/// An uncompressed 24-bit bottom-up BMP with a diagonal colour gradient.
fn gradient_bmp(width: u32, height: u32) -> Vec<u8> {
    let stride = (width * 3).div_ceil(4) * 4;
    let size = 54 + stride * height;
    let mut data = Vec::with_capacity(size as usize);
    data.extend_from_slice(b"BM");
    data.extend_from_slice(&size.to_le_bytes());
    data.extend_from_slice(&[0; 4]);
    data.extend_from_slice(&54u32.to_le_bytes());
    data.extend_from_slice(&40u32.to_le_bytes());
    data.extend_from_slice(&width.to_le_bytes());
    data.extend_from_slice(&height.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&24u16.to_le_bytes());
    data.extend_from_slice(&[0; 24]);
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&[
                (x * 255 / width) as u8,
                (y * 255 / height) as u8,
                ((x + y) * 255 / (width + height)) as u8,
            ]);
        }
        data.resize(54 + ((y + 1) * stride) as usize, 0);
    }
    data
}
