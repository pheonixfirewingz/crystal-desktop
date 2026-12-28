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

/// Registry packages only Opal (`crystal-opal`) may use, for the picture
/// formats not reasonable to write in-house: WebP (`image-webp`), JPEG XL
/// (`jxl-oxide`), and SVG (`resvg`). The audit checks that no other crate
/// reaches them.
const OPAL_ONLY_PACKAGES: &[(&str, &str)] = &[
    ("alloc-no-stdlib", "2.0.4"),
    ("alloc-stdlib", "0.2.4"),
    ("arrayref", "0.3.9"),
    ("arrayvec", "0.7.9"),
    ("autocfg", "1.5.1"),
    ("base64", "0.23.1"),
    ("brotli-decompressor", "5.0.3"),
    ("bytemuck", "1.25.2"),
    ("bytemuck_derive", "1.12.1"),
    ("byteorder-lite", "0.1.0"),
    ("data-url", "0.3.2"),
    ("euclid", "0.22.14"),
    ("float-cmp", "0.9.0"),
    ("foldhash", "0.2.0"),
    ("font-types", "0.12.7"),
    ("fontconfig-parser", "0.5.8"),
    ("fontdb", "0.24.0"),
    ("harfrust", "0.15.0"),
    ("image-webp", "0.2.4"),
    ("imagesize", "0.15.0"),
    ("jxl-bitstream", "1.1.0"),
    ("jxl-coding", "1.0.1"),
    ("jxl-color", "0.11.0"),
    ("jxl-frame", "0.13.3"),
    ("jxl-grid", "0.6.2"),
    ("jxl-image", "0.13.0"),
    ("jxl-jbr", "0.2.1"),
    ("jxl-modular", "0.11.3"),
    ("jxl-oxide", "0.12.6"),
    ("jxl-oxide-common", "1.0.0"),
    ("jxl-render", "0.12.4"),
    ("jxl-threadpool", "1.0.0"),
    ("jxl-vardct", "0.11.1"),
    ("kurbo", "0.13.1"),
    ("libc", "0.2.191"),
    ("log", "0.4.35"),
    ("memmap2", "0.9.12"),
    ("num-traits", "0.2.19"),
    ("once_cell", "1.21.4"),
    ("pico-args", "0.5.0"),
    ("pin-project-lite", "0.2.18"),
    ("polycool", "0.4.0"),
    ("quick-error", "2.0.1"),
    ("read-fonts", "0.46.0"),
    ("resvg", "0.50.0"),
    ("rgb", "0.8.53"),
    ("roxmltree", "0.20.0"),
    ("roxmltree", "0.21.2"),
    ("simplecss", "0.2.2"),
    ("siphasher", "1.0.4"),
    ("skrifa", "0.49.0"),
    ("slotmap", "1.1.1"),
    ("smallvec", "1.16.6"),
    ("stable_deref_trait", "1.2.1"),
    ("strict-num", "0.1.1"),
    ("svgtypes", "0.16.2"),
    ("synstructure", "0.14.0"),
    ("tiny-skia", "0.12.0"),
    ("tiny-skia-path", "0.12.0"),
    ("tinyvec", "1.13.3"),
    ("tracing", "0.1.44"),
    ("tracing-core", "0.1.36"),
    ("unicode-bidi", "0.3.18"),
    ("unicode-script", "0.5.9"),
    ("unicode-vo", "0.1.0"),
    ("usvg", "0.50.0"),
    ("version_check", "0.9.5"),
    ("xmlwriter", "0.1.0"),
    ("yoke", "0.8.4"),
    ("yoke-derive", "0.8.4"),
    ("zerofrom", "0.1.8"),
    ("zerofrom-derive", "0.1.8"),
];
/// The one workspace crate allowed [`OPAL_ONLY_PACKAGES`].
const OPAL_CRATE: &str = "crystal-opal";

/// Registry packages only `crystal-sys`, Crystal's boundary to external
/// code, may depend on: the RustCrypto crates behind the keyring's
/// encrypted transfer session (`crystal_sys::secret_session`), with every
/// package they pull in. Other crates reach them only through crystal-sys's
/// own API, so the audit checks dependency edges: no package but crystal-sys
/// and these may depend on one. `libc` and `version_check` are Opal's too;
/// Opal's packages may depend on those two.
const SYS_ONLY_PACKAGES: &[(&str, &str)] = &[
    ("aes", "0.8.4"),
    ("block-buffer", "0.10.4"),
    ("block-padding", "0.3.3"),
    ("cbc", "0.1.2"),
    ("cipher", "0.4.4"),
    ("cpufeatures", "0.2.17"),
    ("crypto-bigint", "0.5.5"),
    ("crypto-common", "0.1.7"),
    ("digest", "0.10.7"),
    ("generic-array", "0.14.7"),
    ("hkdf", "0.12.4"),
    ("hmac", "0.12.1"),
    ("inout", "0.1.4"),
    ("libc", "0.2.191"),
    ("sha2", "0.10.9"),
    ("subtle", "2.6.1"),
    ("typenum", "1.20.1"),
    ("version_check", "0.9.5"),
];
/// The one workspace crate allowed [`SYS_ONLY_PACKAGES`].
const SYS_CRATE: &str = "crystal-sys";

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
    // Beryl with a file opened by path, unlike the desktop cases' default
    // note: the explicit-file title and a longer, wrapped note.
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

struct Options {
    update: bool,
    no_build: bool,
    audit_lock: bool,
    list: bool,
    help: bool,
    golden_dir: PathBuf,
    requested: Vec<String>,
}

impl Options {
    fn parse(
        mut arguments: impl Iterator<Item = String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut options = Self {
            update: false,
            no_build: false,
            audit_lock: false,
            list: false,
            help: false,
            golden_dir: PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/goldens")),
            requested: Vec::new(),
        };
        while let Some(argument) = arguments.next() {
            match argument.as_str() {
                "--update" => options.update = true,
                "--audit-lock" => options.audit_lock = true,
                "--no-build" => options.no_build = true,
                "--golden-dir" => {
                    options.golden_dir =
                        PathBuf::from(arguments.next().ok_or("--golden-dir needs a path")?);
                }
                "--case" => options
                    .requested
                    .push(arguments.next().ok_or("--case needs a name")?),
                "--list" => options.list = true,
                "--help" | "-h" => options.help = true,
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        Ok(options)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut options = Options::parse(std::env::args().skip(1))?;
    if options.list {
        for name in ["idle", "damage"] {
            println!("{name}");
        }
        for case in CASES {
            println!("{}", case.name);
        }
        return Ok(());
    }
    if options.help {
        println!(
            "crystal-acceptance [--audit-lock] [--update] [--no-build] [--golden-dir DIR] [--case NAME]"
        );
        return Ok(());
    }
    if options.audit_lock {
        let members = workspace_members(Path::new("."))?;
        audit_cargo_lock(&fs::read_to_string("Cargo.lock")?, &members)?;
        println!("Cargo.lock registry package allowlist verified");
        return Ok(());
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err("nested acceptance requires WAYLAND_DISPLAY".into());
    }
    if !options.no_build {
        // Build the profile this runner was built in: `binary()` takes the
        // programs from beside it, so a release run must build release.
        let profile = std::env::current_exe()?
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .map(|name| if name == "debug" { "dev" } else { name }.to_owned())
            .ok_or("cannot tell the acceptance runner's build profile")?;
        let status = Command::new("cargo")
            .args([
                "build",
                "--profile",
                &profile,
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
                "-p",
                "crystal-opal",
            ])
            .status()?;
        if !status.success() {
            return Err("acceptance build failed".into());
        }
    }
    // `idle` and `damage` name the runtime checks; every other case is a scene.
    let everything = options.requested.is_empty();
    let run_idle =
        everything && !options.update || options.requested.iter().any(|name| name == "idle");
    let run_damage =
        everything && !options.update || options.requested.iter().any(|name| name == "damage");
    options
        .requested
        .retain(|name| name != "idle" && name != "damage");
    let run_scenes = everything || !options.requested.is_empty();
    if let Some(unknown) = options
        .requested
        .iter()
        .find(|name| !CASES.iter().any(|case| case.name == name.as_str()))
    {
        return Err(format!("unknown acceptance case: {unknown}").into());
    }
    let selected = CASES
        .iter()
        .filter(|case| {
            options.requested.is_empty() || options.requested.iter().any(|name| name == case.name)
        })
        .collect::<Vec<_>>();
    if options.update {
        fs::create_dir_all(&options.golden_dir)?;
    }
    let temporary = TempDir::create(std::env::temp_dir().join(format!(
        "crystal-acceptance-{}-{}",
        std::process::id(),
        monotonic_suffix()
    )))?;
    let home = temporary.path().join("home");
    fs::create_dir(&home)?;
    fs::write(
        home.join("notes.txt"),
        "Crystal acceptance\n\nA note in Beryl.\n",
    )?;
    fs::write(home.join(BERYL_FIXTURE), BERYL_FIXTURE_TEXT)?;
    create_lattice_fixture(&home)?;
    let mut results = Vec::new();
    if run_idle {
        results.push(runtime::idle_and_memory(temporary.path()));
    }
    if run_damage {
        results.push(runtime::damage(temporary.path()));
    }
    if run_scenes {
        results.push(run_cases(
            &selected,
            &options.golden_dir,
            temporary.path(),
            options.update,
        ));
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
}

struct TempDir(PathBuf);

impl TempDir {
    fn create(path: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
        // The host's login programs are not under test and outlive the session.
        .env("CRYSTAL_NO_AUTOSTART", "1")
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
                if case.name == "beryl" {
                    command
                        .arg("--debug-app-arg")
                        .arg(temporary.join("home").join(BERYL_FIXTURE));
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
                    // A missing golden is one more failure, not the end of the run.
                    let file = match fs::File::open(&golden) {
                        Ok(file) => file,
                        Err(error) => {
                            failures.push(format!("{name}: {}: {error}", golden.display()));
                            continue;
                        }
                    };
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

/// The file the `beryl` case opens, in the session's home.
const BERYL_FIXTURE: &str = "Packing list.txt";
const BERYL_FIXTURE_TEXT: &str = "Packing list\n\n\
- Passport and tickets\n\
- Charger, cable and adapter\n\
- A book for the train, and something warm for the evening by the sea\n\n\
Check the forecast the night before.\n";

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
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PPM dimensions overflow"))?;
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

struct LockPackage {
    name: String,
    version: String,
    registry: bool,
    dependencies: Vec<String>,
}

/// The one package source allowed besides the workspace: crates.io.
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// The package names of the workspace rooted at `root`: each `members`
/// entry of its `Cargo.toml` (globs are refused), read from that member's
/// own manifest.
fn workspace_members(root: &Path) -> io::Result<std::collections::BTreeSet<String>> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
    let list = manifest
        .split_once("\nmembers = [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list)
        .ok_or_else(|| invalid("Cargo.toml has no workspace members list".into()))?;
    let mut members = std::collections::BTreeSet::new();
    for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let dir = entry
            .strip_prefix('"')
            .and_then(|e| e.strip_suffix('"'))
            .filter(|dir| !dir.contains(['*', '?', '[']))
            .ok_or_else(|| invalid(format!("unsupported workspace member {entry}")))?;
        let member = fs::read_to_string(root.join(dir).join("Cargo.toml"))?;
        let name = member
            .split_once("[package]")
            .and_then(|(_, package)| package.lines().find_map(|line| lock_value(line, "name")))
            .ok_or_else(|| invalid(format!("{dir}/Cargo.toml names no package")))?;
        members.insert(name);
    }
    Ok(members)
}

/// Checks `lock` (a `Cargo.lock`): every package is a workspace member
/// (no source) or comes from crates.io, the crates.io set is exactly the
/// allowlist, only Opal reaches the Opal-only packages, and only
/// crystal-sys depends on the crystal-sys-only ones. A git source,
/// another registry, or a path package that is not a workspace member (a
/// vendored crate) fails.
fn audit_cargo_lock(lock: &str, members: &std::collections::BTreeSet<String>) -> io::Result<()> {
    use std::collections::{BTreeMap, BTreeSet};
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    // Every package: its version, whether it comes from the registry, and
    // its dependencies as written ("name" or "name version").
    let mut packages: Vec<LockPackage> = Vec::new();
    let mut local: BTreeSet<String> = BTreeSet::new();
    for package in lock.split("[[package]]").skip(1) {
        let mut name = None;
        let mut version = None;
        let mut source = None;
        let mut registry = false;
        let mut dependencies = Vec::new();
        let mut in_dependencies = false;
        for line in package.lines() {
            if in_dependencies {
                if line.trim() == "]" {
                    in_dependencies = false;
                } else if let Some(dependency) = line.trim().strip_prefix('"') {
                    dependencies.push(
                        dependency
                            .trim_end_matches(',')
                            .trim_end_matches('"')
                            .to_owned(),
                    );
                }
            } else if let Some(value) = lock_value(line, "name") {
                name = Some(value);
            } else if let Some(value) = lock_value(line, "version") {
                version = Some(value);
            } else if let Some(value) = lock_value(line, "source") {
                registry = value == CRATES_IO;
                source = Some(value);
            } else if line.starts_with("dependencies = [") {
                in_dependencies = true;
            }
        }
        let name = name.ok_or_else(|| invalid("package has no name".into()))?;
        match source {
            Some(source) if source != CRATES_IO => {
                return Err(invalid(format!(
                    "Cargo.lock package {name} comes from {source}, not crates.io"
                )));
            }
            Some(_) => {}
            None if !members.contains(&name) => {
                return Err(invalid(format!(
                    "Cargo.lock path package {name} is not a workspace member"
                )));
            }
            None if !local.insert(name.clone()) => {
                return Err(invalid(format!(
                    "Cargo.lock has two path packages named {name}"
                )));
            }
            None => {}
        }
        packages.push(LockPackage {
            name,
            version: version.ok_or_else(|| invalid("package has no version".into()))?,
            registry,
            dependencies,
        });
    }
    let actual: BTreeSet<(&str, &str)> = packages
        .iter()
        .filter(|pkg| pkg.registry)
        .map(|pkg| (pkg.name.as_str(), pkg.version.as_str()))
        .collect();
    let shared: BTreeSet<(&str, &str)> = ALLOWED_REGISTRY_PACKAGES.iter().copied().collect();
    let opal_only: BTreeSet<(&str, &str)> = OPAL_ONLY_PACKAGES.iter().copied().collect();
    let sys_only: BTreeSet<(&str, &str)> = SYS_ONLY_PACKAGES.iter().copied().collect();
    let expected: BTreeSet<(&str, &str)> = shared
        .iter()
        .chain(&opal_only)
        .chain(&sys_only)
        .copied()
        .collect();
    if actual != expected {
        let added = actual.difference(&expected).copied().collect::<Vec<_>>();
        let removed = expected.difference(&actual).copied().collect::<Vec<_>>();
        return Err(invalid(format!(
            "Cargo.lock allowlist mismatch; added={added:?} removed={removed:?}"
        )));
    }
    // Walk the dependency graph from every workspace crate but Opal: it
    // may reach only the shared allowlist.
    let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, pkg) in packages.iter().enumerate() {
        by_name.entry(pkg.name.as_str()).or_default().push(index);
    }
    let resolve = |dependency: &str| -> Option<usize> {
        let mut parts = dependency.split_whitespace();
        let name = parts.next()?;
        let candidates = by_name.get(name)?;
        match parts.next() {
            Some(version) => candidates
                .iter()
                .copied()
                .find(|&index| packages[index].version == version),
            None => candidates.first().copied(),
        }
    };
    // crystal-sys-only packages: every crate reaches them through
    // crystal-sys, so check who depends on them directly.
    let owns = |pkg: &LockPackage, crate_name: &str, list: &BTreeSet<(&str, &str)>| {
        if pkg.registry {
            list.contains(&(pkg.name.as_str(), pkg.version.as_str()))
        } else {
            pkg.name == crate_name
        }
    };
    for pkg in &packages {
        for dependency in &pkg.dependencies {
            let target = resolve(dependency)
                .ok_or_else(|| invalid(format!("Cargo.lock names unknown {dependency}")))?;
            let target_pkg = &packages[target];
            let target_key = (target_pkg.name.as_str(), target_pkg.version.as_str());
            if !target_pkg.registry || !sys_only.contains(&target_key) {
                continue;
            }
            let allowed = owns(pkg, SYS_CRATE, &sys_only)
                || (opal_only.contains(&target_key) && owns(pkg, OPAL_CRATE, &opal_only));
            if !allowed {
                return Err(invalid(format!(
                    "{} depends on crystal-sys-only package {} {}",
                    pkg.name, target_pkg.name, target_pkg.version
                )));
            }
        }
    }
    let mut stack: Vec<usize> = packages
        .iter()
        .enumerate()
        .filter(|(_, pkg)| !pkg.registry && pkg.name != OPAL_CRATE)
        .map(|(index, _)| index)
        .collect();
    let mut seen: BTreeSet<usize> = stack.iter().copied().collect();
    while let Some(index) = stack.pop() {
        for dependency in &packages[index].dependencies {
            let target = resolve(dependency)
                .ok_or_else(|| invalid(format!("Cargo.lock names unknown {dependency}")))?;
            let target_pkg = &packages[target];
            if !target_pkg.registry && target_pkg.name == OPAL_CRATE {
                return Err(invalid(format!(
                    "{} depends on {OPAL_CRATE}",
                    packages[index].name
                )));
            }
            let target_key = (target_pkg.name.as_str(), target_pkg.version.as_str());
            if target_pkg.registry
                && !shared.contains(&target_key)
                && !sys_only.contains(&target_key)
            {
                return Err(invalid(format!(
                    "{} reaches Opal-only package {} {}",
                    packages[index].name, target_pkg.name, target_pkg.version
                )));
            }
            if seen.insert(target) {
                stack.push(target);
            }
        }
    }
    Ok(())
}

fn lock_value(line: &str, key: &str) -> Option<String> {
    line.strip_prefix(key)?
        .strip_prefix(" = \"")?
        .strip_suffix('"')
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
        let overflow =
            validate_ppm(b"P6\n4294967295 4294967295\n255\n", u32::MAX, u32::MAX).unwrap_err();
        assert_eq!(overflow.kind(), io::ErrorKind::InvalidData);
        assert!(overflow.to_string().contains("overflow"));
    }

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn members() -> std::collections::BTreeSet<String> {
        workspace_members(&root()).unwrap()
    }

    #[test]
    fn committed_lockfile_matches_exact_dependency_allowlist() {
        let members = members();
        assert!(members.contains("crystal-sys") && members.contains("xdg-desktop-portal-crystal"));
        let lock = fs::read_to_string(root().join("Cargo.lock")).unwrap();
        audit_cargo_lock(&lock, &members).unwrap();
    }

    #[test]
    fn git_registry_and_vendored_packages_fail_the_audit() {
        let lock = fs::read_to_string(root().join("Cargo.lock")).unwrap();
        let members = members();
        let with = |package: &str| format!("{lock}\n[[package]]\n{package}");
        // A crate from git, even one named like an allowed crate.
        let git = with(
            "name = \"memchr\"\nversion = \"9.9.9\"\n\
             source = \"git+https://example.org/memchr#0123\"\n",
        );
        let error = audit_cargo_lock(&git, &members).unwrap_err().to_string();
        assert!(error.contains("comes from git+https"), "{error}");
        // Another registry.
        let other = with(
            "name = \"evil\"\nversion = \"1.0.0\"\n\
             source = \"registry+https://example.org/index\"\n",
        );
        let error = audit_cargo_lock(&other, &members).unwrap_err().to_string();
        assert!(error.contains("not crates.io"), "{error}");
        // A path dependency outside the workspace has no source at all.
        let vendored = with("name = \"vendored\"\nversion = \"0.1.0\"\n");
        let error = audit_cargo_lock(&vendored, &members)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("vendored is not a workspace member"),
            "{error}"
        );
        // Nor may one take a member's name.
        let shadow = with("name = \"crystal-sys\"\nversion = \"0.1.0\"\n");
        let error = audit_cargo_lock(&shadow, &members).unwrap_err().to_string();
        assert!(
            error.contains("two path packages named crystal-sys"),
            "{error}"
        );
        // Opal-only packages may not be reached by other workspace crates.
        let tampered = lock.replacen(
            "name = \"crystal-beryl\"\nversion = \"0.8.0-alpha\"\ndependencies = [\n",
            "name = \"crystal-beryl\"\nversion = \"0.8.0-alpha\"\ndependencies = [\n \"resvg\",\n",
            1,
        );
        assert_ne!(tampered, lock);
        let error = audit_cargo_lock(&tampered, &members)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("crystal-beryl reaches Opal-only package resvg"),
            "{error}"
        );
    }

    #[test]
    fn only_crystal_sys_depends_on_its_crypto_packages() {
        let lock = fs::read_to_string(root().join("Cargo.lock")).unwrap();
        let members = members();
        let shared: std::collections::BTreeSet<_> = ALLOWED_REGISTRY_PACKAGES.iter().collect();
        assert!(
            SYS_ONLY_PACKAGES.iter().all(|pkg| !shared.contains(pkg)),
            "a shared package needs no exception"
        );
        let add_dependency = |lock: &str, package: &str, dependency: &str| {
            let header = format!("name = \"{package}\"\nversion = ");
            let start = lock.find(&header).unwrap();
            let list = start + lock[start..].find("dependencies = [\n").unwrap();
            let at = list + "dependencies = [\n".len();
            format!("{} \"{dependency}\",\n{}", &lock[..at], &lock[at..])
        };
        // A workspace crate naming a crypto crate itself.
        let direct = add_dependency(&lock, "xdg-desktop-portal-crystal", "sha2");
        let error = audit_cargo_lock(&direct, &members).unwrap_err().to_string();
        assert!(
            error.contains("xdg-desktop-portal-crystal depends on crystal-sys-only package sha2"),
            "{error}"
        );
        // Opal, too: its exception covers only its own formats.
        let opal = add_dependency(&lock, "crystal-opal", "aes");
        let error = audit_cargo_lock(&opal, &members).unwrap_err().to_string();
        assert!(
            error.contains("crystal-opal depends on crystal-sys-only package aes"),
            "{error}"
        );
        // A shared package pulling one in.
        let shared_edge = add_dependency(&lock, "flate2", "subtle");
        let error = audit_cargo_lock(&shared_edge, &members)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("flate2 depends on crystal-sys-only package subtle"),
            "{error}"
        );
        // The overlap with Opal stays open to Opal's packages, not others.
        let opal_libc = add_dependency(&lock, "crystal-opal", "libc");
        audit_cargo_lock(&opal_libc, &members).unwrap();
        let beryl_libc = add_dependency(&lock, "crystal-beryl", "libc");
        let error = audit_cargo_lock(&beryl_libc, &members)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("crystal-beryl depends on crystal-sys-only package libc"),
            "{error}"
        );
    }
}
