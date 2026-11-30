//! Deterministic nested-frame acceptance and golden comparison runner.
mod runtime;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const SIZES: &[(u32, u32)] = &[(1280, 720), (1920, 1080), (390, 844)];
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
        name: "desktop-tiling",
        arguments: &["--debug-app", "@crystal-beryl"],
    },
    Case {
        name: "desktop-floating",
        arguments: &["--floating", "--debug-app", "@crystal-beryl"],
    },
    Case {
        name: "start",
        arguments: &["--open", "start"],
    },
    Case {
        name: "quick-settings",
        arguments: &["--open", "quick-settings"],
    },
    Case {
        name: "usage",
        arguments: &["--open", "usage"],
    },
    Case {
        name: "centre",
        arguments: &[
            "--open",
            "centre",
            "--notification",
            "Crystal update complete",
        ],
    },
    Case {
        name: "banner",
        arguments: &["--notification", "Crystal update complete"],
    },
    Case {
        name: "context-menu",
        arguments: &["--open-desktop-menu"],
    },
    Case {
        name: "action-sheet",
        arguments: &[
            "--debug-app",
            "@crystal-lattice",
            "--debug-app-arg",
            "--open-context-menu",
        ],
    },
    Case {
        name: "lattice",
        arguments: &["--debug-app", "@crystal-lattice"],
    },
    Case {
        name: "refract-appearance",
        arguments: &[
            "--debug-app",
            "@crystal-refract",
            "--debug-app-arg",
            "--page",
            "--debug-app-arg",
            "appearance",
        ],
    },
    Case {
        name: "refract-wifi",
        arguments: &[
            "--debug-app",
            "@crystal-refract",
            "--debug-app-arg",
            "--page",
            "--debug-app-arg",
            "wifi",
        ],
    },
    Case {
        name: "refract-about",
        arguments: &[
            "--debug-app",
            "@crystal-refract",
            "--debug-app-arg",
            "--page",
            "--debug-app-arg",
            "about",
        ],
    },
    Case {
        name: "onyx",
        arguments: &[
            "--debug-app",
            "@crystal-onyx",
            "--debug-app-arg",
            "--no-animations",
            "--debug-app-arg",
            "--command",
            "--debug-app-arg",
            "printf 'Crystal acceptance\\n'",
        ],
    },
    Case {
        name: "beryl",
        arguments: &["--debug-app", "@crystal-beryl"],
    },
    Case {
        name: "phone-switcher",
        arguments: &["--open", "switcher", "--debug-app", "@crystal-beryl"],
    },
    Case {
        name: "overview",
        arguments: &["--open", "overview", "--debug-app", "@crystal-beryl"],
    },
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut update = false;
    let mut no_build = false;
    let mut golden_dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/goldens"));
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
                ["idle", "damage"]
                    .iter()
                    .for_each(|name| println!("{name}"));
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
                "-p",
                "crystal-beryl",
            ])
            .status()?;
        if !status.success() {
            return Err("acceptance build failed".into());
        }
    }
    // `idle` and `damage` name the runtime checks; every other case is a scene.
    let everything = requested.is_empty();
    let run_idle = everything && !update || requested.iter().any(|name| name == "idle");
    let run_damage = everything && !update || requested.iter().any(|name| name == "damage");
    requested.retain(|name| name != "idle" && name != "damage");
    let run_scenes = everything || !requested.is_empty();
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
    let result = (|| {
        let home = temporary.join("home");
        fs::create_dir(&home)?;
        fs::write(
            home.join("notes.txt"),
            "Crystal acceptance\n\nA note in Beryl.\n",
        )?;
        create_lattice_fixture(&home)?;
        let mut results = Vec::new();
        if run_idle {
            results.push(runtime::idle_and_memory(&temporary));
        }
        if run_damage {
            results.push(runtime::damage(&temporary));
        }
        if run_scenes {
            results.push(run_cases(&selected, &golden_dir, &temporary, update));
        }
        let failures: Vec<_> = results
            .into_iter()
            .filter_map(Result::err)
            .map(|error| error.to_string())
            .collect();
        if !failures.is_empty() {
            return Err(failures.join("\n").into());
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&temporary);
    result
}

/// Workspace binaries live beside this runner wherever the target directory
/// is configured (LunaOS builds into its own top-level `target/`).
fn binary(name: &str) -> PathBuf {
    std::env::current_exe()
        .expect("locate acceptance runner")
        .with_file_name(name)
}

fn session(temporary: &Path, size: (u32, u32), wallpaper: &str) -> io::Result<Command> {
    let config_home = temporary.join("config");
    let crystal_config = config_home.join("crystal");
    fs::create_dir_all(&crystal_config)?;
    fs::write(
        crystal_config.join("config.json"),
        format!(
            r#"{{"schema_version":1,"accent":"system","wallpaper":"{wallpaper}","blur":28,"animations":false,"keyboard_layout":"gb"}}"#
        ),
    )?;
    // XDG user directories inside the Lattice fixture, so its grid shows
    // folder emblems and Places lists them. Templates points at home
    // (unset), and Videos does not exist: neither is shown.
    fs::write(
        config_home.join("user-dirs.dirs"),
        concat!(
            "XDG_DOCUMENTS_DIR=\"$HOME/lattice-fixture/Documents\"\n",
            "XDG_MUSIC_DIR=\"$HOME/lattice-fixture/Music\"\n",
            "XDG_VIDEOS_DIR=\"$HOME/Videos\"\n",
            "XDG_TEMPLATES_DIR=\"$HOME/\"\n",
        ),
    )?;
    let font = |name: &str| {
        ["/usr/share/fonts/truetype/dejavu", "/usr/share/fonts/TTF"]
            .into_iter()
            .map(|directory| Path::new(directory).join(name))
            .find(|file| file.is_file())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("acceptance requires {name}"),
                )
            })
    };
    let mut command = Command::new(binary("crystal-comp"));
    command
        .args([
            "--backend",
            "nested",
            "--fixed-size",
            &format!("{}x{}", size.0, size.1),
            "--no-animations",
        ])
        .env("HOME", temporary.join("home"))
        .env("XDG_CONFIG_HOME", config_home)
        .env("XDG_DATA_HOME", temporary.join("data"))
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        // Account names are shown (Refract's account row): pin them so the
        // goldens do not depend on who renders them.
        .env("USER", "crystal")
        .env("LOGNAME", "crystal")
        .env("CRYSTAL_FONT", font("DejaVuSans.ttf")?)
        .env("CRYSTAL_MONO_FONT", font("DejaVuSansMono.ttf")?)
        .env("XDG_DATA_DIRS", temporary.join("data"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/crystal-acceptance",
        )
        .env("PULSE_SERVER", "unix:/nonexistent/crystal-acceptance")
        .env_remove("CRYSTAL_SHELL_EXECUTABLE");
    Ok(command)
}

fn run_cases(
    cases: &[&Case],
    golden_dir: &Path,
    temporary: &Path,
    update: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut failures = Vec::new();
    for wallpaper in ["aurora", "midnight"] {
        for &(width, height) in SIZES {
            for case in cases {
                let phone = width < 640;
                if (case.name == "phone-switcher" || case.name == "action-sheet") && !phone
                    || phone && case.name == "usage"
                    || phone && matches!(case.name, "desktop-floating" | "overview")
                {
                    continue;
                }
                let name = format!("{wallpaper}-{width}x{height}-{}", case.name);
                let capture = temporary.join("frame.ppm");
                let mut command = session(temporary, (width, height), wallpaper)?;
                command
                    .arg("--capture")
                    .arg(&capture)
                    .args([
                        "--capture-delay-ms",
                        "500",
                        "--exit-after-capture",
                        "--deterministic",
                    ])
                    .args(case.arguments.iter().map(|argument| {
                        argument
                            .strip_prefix('@')
                            .map_or_else(|| PathBuf::from(argument), binary)
                    }));
                if matches!(case.name, "lattice" | "action-sheet") {
                    command
                        .arg("--debug-app-arg")
                        .arg(temporary.join("home/lattice-fixture"));
                }
                let log = temporary.join("contrast.log");
                command
                    .env("CRYSTAL_TEST_CONTRAST", "1")
                    .args(["--exit-delay-ms", "25000"])
                    .stderr(fs::File::create(&log)?);
                let status = wait_with_timeout(&mut command.spawn()?, Duration::from_secs(30))?;
                let diagnostics = fs::read_to_string(log)?;
                if !status.success() || !capture.is_file() {
                    return Err(format!("{name}: capture failed ({status})\n{diagnostics}").into());
                }
                check_contrast(&name, case, &diagnostics, &mut failures)?;
                let bytes = fs::read(&capture)?;
                fs::remove_file(&capture)?;
                validate_ppm(&bytes, width, height).map_err(|error| format!("{name}: {error}"))?;
                let pixels = &bytes[format!("P6\n{width} {height}\n255\n").len()..];
                let golden = golden_dir.join(format!("{name}.png"));
                if update {
                    let mut encoder = png::Encoder::new(fs::File::create(&golden)?, width, height);
                    encoder.set_color(png::ColorType::Rgb);
                    encoder.write_header()?.write_image_data(pixels)?;
                } else {
                    let file = fs::File::open(&golden).map_err(|error| {
                        io::Error::new(error.kind(), format!("{}: {error}", golden.display()))
                    })?;
                    let mut reader = png::Decoder::new(io::BufReader::new(file)).read_info()?;
                    let mut expected = vec![0; pixels.len()];
                    let info = reader.next_frame(&mut expected)?;
                    if (info.width, info.height, info.color_type, info.bit_depth)
                        != (width, height, png::ColorType::Rgb, png::BitDepth::Eight)
                        || pixels != expected
                    {
                        failures.push(format!(
                            "{name}: golden mismatch, expected {:016x}, got {:016x}",
                            hash(&expected),
                            hash(pixels)
                        ));
                        continue;
                    }
                }
                println!("{name} {:016x}", hash(pixels));
            }
        }
    }
    if !failures.is_empty() {
        return Err(failures.join("\n").into());
    }
    Ok(())
}

fn check_contrast(
    scene: &str,
    case: &Case,
    diagnostics: &str,
    failures: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut reported = HashSet::new();
    for record in diagnostics
        .lines()
        .filter_map(|line| line.strip_prefix("crystal-contrast "))
    {
        let mut fields = record.rsplitn(5, ' ');
        let _background = fields.next();
        let _foreground = fields.next();
        let bg: f32 = fields.next().ok_or("missing background luma")?.parse()?;
        let fg: f32 = fields.next().ok_or("missing foreground luma")?.parse()?;
        let program = fields.next().ok_or("missing program name")?;
        reported.insert(
            Path::new(program)
                .file_name()
                .ok_or("invalid program path")?,
        );
        if (fg - 0.5) * (bg - 0.5) >= 0.0 || !fg.is_finite() || !bg.is_finite() {
            failures.push(format!("{scene}: text contrast violation: {record}"));
        }
    }
    let expected = std::iter::once("crystal-shell").chain(
        case.arguments
            .iter()
            .filter_map(|arg| arg.strip_prefix('@')),
    );
    for program in expected {
        if !reported.contains(std::ffi::OsStr::new(program)) {
            failures.push(format!("{scene}: {program} produced no contrast records"));
        }
    }
    Ok(())
}

fn create_lattice_fixture(temporary: &Path) -> io::Result<PathBuf> {
    let root = temporary.join("lattice-fixture");
    fs::create_dir_all(root.join("Applications"))?;
    fs::create_dir_all(root.join("Documents"))?;
    fs::create_dir_all(root.join("Music"))?;
    fs::write(root.join("Crystal Notes.txt"), vec![b'N'; 1_536])?;
    fs::write(root.join("Wallpaper.png"), vec![b'P'; 4_096])?;
    for entry in fs::read_dir(&root)? {
        fs::File::open(entry?.path())?
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))?;
    }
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
