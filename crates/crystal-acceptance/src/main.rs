//! Deterministic nested-frame acceptance and golden comparison runner.
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const WIDTH: u32 = 800;
const HEIGHT: u32 = 450;
const SIZES: &[(u32, u32)] = &[(WIDTH, HEIGHT), (1280, 720), (1920, 1080)];
const ALLOWED_REGISTRY_PACKAGES: &[(&str, &str)] = &[
    ("adler2", "2.0.1"),
    ("bitflags", "2.13.1"),
    ("cfg-if", "1.0.4"),
    ("crc32fast", "1.5.0"),
    ("fdeflate", "0.3.7"),
    ("flate2", "1.1.9"),
    ("itoa", "1.0.18"),
    ("memchr", "2.8.3"),
    ("miniz_oxide", "0.8.9"),
    ("png", "0.18.1"),
    ("proc-macro2", "1.0.107"),
    ("quote", "1.0.47"),
    ("serde", "1.0.229"),
    ("serde_core", "1.0.229"),
    ("serde_derive", "1.0.229"),
    ("serde_json", "1.0.151"),
    ("simd-adler32", "0.3.10"),
    ("syn", "3.0.2"),
    ("ttf-parser", "0.25.1"),
    ("unicode-ident", "1.0.24"),
    ("zmij", "1.0.23"),
];

struct Case {
    name: &'static str,
    arguments: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        name: "desktop",
        arguments: &[],
    },
    Case {
        name: "start",
        arguments: &["--open", "start"],
    },
    Case {
        name: "notifications",
        arguments: &[
            "--notification",
            "Crystal update complete",
            "--notification",
            "Network connected",
        ],
    },
    Case {
        name: "centre",
        arguments: &[
            "--open",
            "centre",
            "--notification",
            "Crystal update complete",
            "--notification",
            "Network connected",
        ],
    },
    Case {
        name: "empty-centre",
        arguments: &["--open", "centre"],
    },
    Case {
        name: "debug-overlay",
        arguments: &["--debug-overlay"],
    },
    Case {
        name: "desktop-menu",
        arguments: &["--open-desktop-menu"],
    },
    Case {
        name: "quick-settings",
        arguments: &["--open", "quick-settings"],
    },
    Case {
        name: "snow-desktop",
        arguments: &[],
    },
    Case {
        name: "midnight-desktop",
        arguments: &[],
    },
    Case {
        name: "midnight-start",
        arguments: &["--open", "start"],
    },
    Case {
        name: "midnight-quick-settings",
        arguments: &["--open", "quick-settings"],
    },
    Case {
        name: "midnight-refract",
        arguments: &["--debug-app", "target/debug/crystal-refract"],
    },
    Case {
        name: "no-blur",
        arguments: &["--no-blur"],
    },
    Case {
        name: "refract",
        arguments: &["--debug-app", "target/debug/crystal-refract"],
    },
    Case {
        name: "window-maximized",
        arguments: &[
            "--debug-app",
            "target/debug/crystal-refract",
            "--maximize-debug-app",
        ],
    },
    Case {
        name: "window-unfocused",
        arguments: &[
            "--debug-app",
            "target/debug/crystal-refract",
            "--unfocus-debug-app",
        ],
    },
    Case {
        name: "hover-minimize",
        arguments: &[
            "--debug-app",
            "target/debug/crystal-refract",
            "--decoration-hover",
            "minimize",
        ],
    },
    Case {
        name: "hover-maximize",
        arguments: &[
            "--debug-app",
            "target/debug/crystal-refract",
            "--decoration-hover",
            "maximize",
        ],
    },
    Case {
        name: "hover-close",
        arguments: &[
            "--debug-app",
            "target/debug/crystal-refract",
            "--decoration-hover",
            "close",
        ],
    },
    Case {
        name: "lattice-menu",
        arguments: &[
            "--debug-app",
            "target/debug/crystal-lattice",
            "--debug-app-arg",
            "--open-context-menu",
        ],
    },
    Case {
        name: "onyx-tabs",
        arguments: &[
            "--debug-app",
            "target/debug/crystal-onyx",
            "--debug-app-arg",
            "--tabs",
            "--debug-app-arg",
            "3",
            "--debug-app-arg",
            "--command",
            "--debug-app-arg",
            "printf 'Crystal acceptance\\n'",
        ],
    },
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut update = false;
    let mut no_build = false;
    let mut golden_dir = PathBuf::from("tests/goldens");
    let mut requested = Vec::new();
    let mut audit_lock = false;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--update" => update = true,
            "--audit-lock" => audit_lock = true,
            "--no-build" => no_build = true,
            "--golden-dir" => {
                golden_dir = PathBuf::from(arguments.next().ok_or("--golden-dir needs a path")?)
            }
            "--case" => requested.push(arguments.next().ok_or("--case needs a name")?),
            "--list" => {
                CASES.iter().for_each(|case| println!("{}", case.name));
                return Ok(());
            }
            "--help" | "-h" => {
                println!(
                    "crystal-acceptance [--audit-lock] [--update] [--no-build] [--golden-dir DIR] [--case NAME]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {argument}").into()),
        }
    }
    if audit_lock {
        audit_cargo_lock(Path::new("Cargo.lock"))?;
        println!("Cargo.lock registry package allowlist verified");
        return Ok(());
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err("nested acceptance requires WAYLAND_DISPLAY".into());
    }
    if !no_build {
        let status = Command::new("cargo")
            .args([
                "build",
                "-p",
                "crystal-comp",
                "-p",
                "crystal-shell",
                "-p",
                "crystal-refract",
                "-p",
                "crystal-lattice",
                "-p",
                "crystal-onyx",
            ])
            .status()?;
        if !status.success() {
            return Err("acceptance build failed".into());
        }
    }
    let selected = CASES
        .iter()
        .filter(|case| requested.is_empty() || requested.iter().any(|name| name == case.name))
        .collect::<Vec<_>>();
    if selected.len() != requested.len().max(selected.len()) {
        return Err("one or more requested cases do not exist".into());
    }
    if update {
        fs::create_dir_all(&golden_dir)?;
    }
    let temporary = std::env::temp_dir().join(format!(
        "crystal-acceptance-{}-{}",
        std::process::id(),
        monotonic_suffix()
    ));
    fs::create_dir_all(&temporary)?;
    let result = run_cases(&selected, &golden_dir, &temporary, update);
    let _ = fs::remove_dir_all(&temporary);
    result
}

/// Workspace binaries live beside this runner wherever the target directory
/// is configured (LunaOS builds into its own top-level `target/`).
fn binary(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|runner| runner.parent().map(|directory| directory.join(name)))
        .unwrap_or_else(|| Path::new("target/debug").join(name))
}

fn run_cases(
    cases: &[&Case],
    golden_dir: &Path,
    temporary: &Path,
    update: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    for case in cases {
        for &(width, height) in SIZES {
            let suffix = if (width, height) == (WIDTH, HEIGHT) {
                String::new()
            } else {
                format!(".{width}x{height}")
            };
            let capture = temporary.join(format!("{}{suffix}.ppm", case.name));
            let config_home = temporary.join(format!("config-{}", case.name));
            fs::create_dir_all(&config_home)?;
            if case.name.starts_with("snow-") {
                let crystal_config = config_home.join("crystal");
                fs::create_dir_all(&crystal_config)?;
                fs::write(
                    crystal_config.join("config.json"),
                    b"{\"schema_version\":1,\"accent\":\"system\",\"wallpaper\":\"snow\",\"blur\":28,\"animations\":false,\"keyboard_layout\":\"gb\"}\n",
                )?;
            } else if case.name.starts_with("midnight-") {
                let crystal_config = config_home.join("crystal");
                fs::create_dir_all(&crystal_config)?;
                fs::write(
                    crystal_config.join("config.json"),
                    b"{\"schema_version\":1,\"accent\":\"system\",\"wallpaper\":\"midnight\",\"blur\":28,\"animations\":false,\"keyboard_layout\":\"gb\"}\n",
                )?;
            }
            let lattice_fixture = (case.name == "lattice-menu")
                .then(|| create_lattice_fixture(temporary))
                .transpose()?;
            let mut command = Command::new(binary("crystal-comp"));
            let fixed_size = format!("{width}x{height}");
            command
                .args([
                    "--backend",
                    "nested",
                    "--fixed-size",
                    &fixed_size,
                    "--capture",
                ])
                .arg(&capture)
                .args([
                    "--capture-delay-ms",
                    "1200",
                    "--exit-after-capture",
                    "--deterministic",
                    "--no-animations",
                ])
                .args(case.arguments.iter().map(|argument| {
                    argument
                        .strip_prefix("target/debug/")
                        .map_or_else(|| PathBuf::from(argument), binary)
                }))
                .env("XDG_CONFIG_HOME", &config_home)
                .env("LC_ALL", "en_GB.UTF-8");
            if let Some(path) = lattice_fixture.as_deref() {
                command.args(["--debug-app-arg", path.to_string_lossy().as_ref()]);
            }
            let mut attempt = 0;
            loop {
                attempt += 1;
                let mut child = command.spawn()?;
                match wait_with_timeout(&mut child, Duration::from_secs(15)) {
                    Ok(status) if status.success() => break,
                    Ok(status) if attempt == 3 => {
                        return Err(format!(
                            "acceptance case {} exited with {status} after {attempt} attempts",
                            case.name
                        )
                        .into());
                    }
                    Err(error) if attempt == 3 => {
                        return Err(format!(
                            "acceptance case {} failed after {attempt} attempts: {error}",
                            case.name
                        )
                        .into());
                    }
                    Ok(status) => eprintln!(
                        "retrying acceptance case {} after transient exit {status}",
                        case.name
                    ),
                    Err(error) => eprintln!(
                        "retrying acceptance case {} after transient error: {error}",
                        case.name
                    ),
                }
            }
            let bytes = fs::read(&capture)?;
            validate_ppm(&bytes, width, height)?;
            let golden = golden_dir.join(format!("{}{suffix}.ppm", case.name));
            if update {
                fs::copy(&capture, &golden)?;
                println!("updated {} {:016x}", golden.display(), hash(&bytes));
            } else {
                let expected = fs::read(&golden).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("missing golden {}: run with --update", golden.display()),
                    )
                })?;
                if bytes != expected {
                    return Err(format!(
                        "golden mismatch for {}: expected {:016x}, got {:016x}; capture {}",
                        case.name,
                        hash(&expected),
                        hash(&bytes),
                        capture.display()
                    )
                    .into());
                }
                println!("verified {} {:016x}", case.name, hash(&bytes));
            }
        }
    }
    Ok(())
}

fn create_lattice_fixture(temporary: &Path) -> io::Result<PathBuf> {
    let root = temporary.join("lattice-fixture");
    fs::create_dir_all(root.join("Applications"))?;
    fs::create_dir_all(root.join("Documents"))?;
    fs::write(root.join("Crystal Notes.txt"), vec![b'N'; 1_536])?;
    fs::write(root.join("Wallpaper.png"), vec![b'P'; 4_096])?;
    Ok(root)
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> io::Result<ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= timeout {
            child.kill()?;
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "acceptance case timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn validate_ppm(bytes: &[u8], width: u32, height: u32) -> io::Result<()> {
    let header = format!("P6\n{width} {height}\n255\n");
    let pixels = bytes
        .strip_prefix(header.as_bytes())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid PPM header"))?;
    let expected = width as usize * height as usize * 3;
    if pixels.len() != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid PPM payload size",
        ));
    }
    let colors = pixels
        .as_chunks::<3>()
        .0
        .iter()
        .copied()
        .take(100_000)
        .collect::<HashSet<_>>();
    if colors.len() < 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "capture is a single flat color",
        ));
    }
    Ok(())
}

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
    })
}

fn audit_cargo_lock(path: &Path) -> io::Result<()> {
    use std::collections::BTreeSet;
    let lock = fs::read_to_string(path)?;
    let mut actual = BTreeSet::new();
    for package in lock.split("[[package]]").skip(1) {
        let mut name = None;
        let mut version = None;
        let mut registry = false;
        for line in package.lines() {
            if let Some(value) = lock_value(line, "name") {
                name = Some(value);
            } else if let Some(value) = lock_value(line, "version") {
                version = Some(value);
            } else if let Some(value) = lock_value(line, "source") {
                registry = value.starts_with("registry+");
            }
        }
        if registry {
            actual.insert((
                name.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "package has no name")
                })?,
                version.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "package has no version")
                })?,
            ));
        }
    }
    let expected = ALLOWED_REGISTRY_PACKAGES
        .iter()
        .map(|(name, version)| ((*name).to_owned(), (*version).to_owned()))
        .collect::<BTreeSet<_>>();
    if actual != expected {
        let added = actual.difference(&expected).cloned().collect::<Vec<_>>();
        let removed = expected.difference(&actual).cloned().collect::<Vec<_>>();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Cargo.lock allowlist mismatch; added={added:?} removed={removed:?}"),
        ));
    }
    Ok(())
}

fn lock_value(line: &str, key: &str) -> Option<String> {
    line.strip_prefix(&format!("{key} = \""))
        .and_then(|value| value.strip_suffix('"'))
        .map(str::to_owned)
}

fn monotonic_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_exact_ppm_dimensions_and_color_content() {
        let mut ppm = b"P6\n4 4\n255\n".to_vec();
        for value in 0..16u8 {
            ppm.extend_from_slice(&[value, value.wrapping_mul(3), value.wrapping_mul(7)]);
        }
        validate_ppm(&ppm, 4, 4).unwrap();
        assert!(validate_ppm(&ppm, 8, 2).is_err());
        ppm.pop();
        assert!(validate_ppm(&ppm, 4, 4).is_err());
    }

    #[test]
    fn frame_hash_is_stable_and_content_sensitive() {
        assert_eq!(hash(b"Crystal"), hash(b"Crystal"));
        assert_ne!(hash(b"Crystal"), hash(b"crystal"));
    }

    #[test]
    fn committed_lockfile_matches_exact_dependency_allowlist() {
        let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
        audit_cargo_lock(&lock).unwrap();
    }
}
