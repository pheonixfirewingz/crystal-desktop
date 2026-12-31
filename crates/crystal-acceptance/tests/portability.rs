//! Enforces the single OS boundary: only `crates/crystal-sys` may use
//! platform-specific standard-library OS modules, foreign functions, or
//! inline assembly.
//! Everything else must go through `crystal-sys` so a LunaOS backend replaces
//! one crate.

use std::fs;
use std::path::{Path, PathBuf};

/// Crates allowed to touch the OS directly.
const BOUNDARY_CRATES: &[&str] = &["crystal-sys"];

/// Forbidden source fragments. Assembled at runtime so this file does not
/// match its own patterns.
fn forbidden() -> Vec<(String, &'static str)> {
    let join = |parts: &[&str]| parts.concat();
    vec![
        (join(&["std", "::os::unix"]), "Unix std extensions"),
        (join(&["std", "::os::linux"]), "Linux std extensions"),
        (join(&["std", "::os::fd"]), "raw descriptor types"),
        (join(&["asm", "!"]), "inline assembly"),
        (join(&["::arch", "::x86"]), "CPU intrinsics"),
        (join(&["::arch", "::aarch64"]), "CPU intrinsics"),
        (join(&["extern ", "\"C\""]), "foreign function declarations"),
        (
            join(&["extern ", "\"system\""]),
            "foreign function declarations",
        ),
        (join(&["#[", "link("]), "native library linking"),
        (join(&["#[", "link_name"]), "native symbol binding"),
    ]
}

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crystal-acceptance lives under crates/")
        .to_path_buf()
}

fn rust_sources(directory: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("readable source directory") {
        let path = entry.expect("readable directory entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// Returns `file:line: reason` for every violation in `source`.
fn violations_with(file: &Path, source: &str, patterns: &[(String, &'static str)]) -> Vec<String> {
    let std_os = ["std", "::os"].concat();
    let allowed_std_os = ["std", "::os::raw"].concat();
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let location = format!("{}:{}", file.display(), index + 1);
        for (pattern, reason) in patterns {
            if line.contains(pattern.as_str()) {
                found.push(format!("{location}: {reason} (`{pattern}`)"));
            }
        }
        // Catch grouped or aliased imports of the OS module too; only the
        // portable C type aliases in its `raw` submodule are allowed.
        let mut rest = line;
        while let Some(position) = rest.find(&std_os) {
            let tail = &rest[position..];
            let reported = patterns
                .iter()
                .any(|(pattern, _)| tail.starts_with(pattern));
            if !tail.starts_with(&allowed_std_os) && !reported {
                found.push(format!("{location}: platform std module (`{std_os}`)"));
            }
            rest = &tail[std_os.len()..];
        }
    }
    found
}

fn violations(file: &Path, source: &str) -> Vec<String> {
    violations_with(file, source, &forbidden())
}

#[test]
fn only_crystal_sys_touches_the_operating_system() {
    let crates = crates_dir();
    let patterns = forbidden();
    let mut scanned = 0;
    let mut found = Vec::new();
    for entry in fs::read_dir(&crates).expect("readable crates directory") {
        let crate_dir = entry.expect("readable crate entry").path();
        let name = crate_dir
            .file_name()
            .expect("crate directory entry has a file name")
            .to_string_lossy()
            .into_owned();
        if !crate_dir.is_dir() || BOUNDARY_CRATES.contains(&name.as_str()) {
            continue;
        }
        let mut sources = Vec::new();
        rust_sources(&crate_dir, &mut sources);
        assert!(!sources.is_empty(), "no Rust sources found in {name}");
        for source in sources {
            scanned += 1;
            let text = fs::read_to_string(&source).expect("UTF-8 Rust source");
            found.extend(violations_with(&source, &text, &patterns));
        }
    }
    assert!(
        scanned >= 15,
        "scanned only {scanned} files under {crates:?}"
    );
    assert!(
        found.is_empty(),
        "OS access outside crystal-sys; route it through crystal-sys instead:\n{}",
        found.join("\n")
    );
    let sys = crates.join("crystal-sys");
    for required in [
        "src/lib.rs",
        "src/linux/mod.rs",
        "src/luna/mod.rs",
        "PORTING.md",
    ] {
        assert!(
            sys.join(required).is_file(),
            "missing crystal-sys/{required}"
        );
    }
}

#[test]
fn detector_flags_every_forbidden_form() {
    let file = Path::new("example.rs");
    let samples = [
        ["use std", "::os::unix::net::UnixStream;"].concat(),
        ["use std", "::os::linux::fs::MetadataExt;"].concat(),
        ["use std", "::os::fd::OwnedFd;"].concat(),
        ["use std", "::os::{fd, unix};"].concat(),
        ["unsafe { core::arch::as", "m!(\"nop\") }"].concat(),
        ["use core::arch", "::x86_64::*;"].concat(),
        ["unsafe extern ", "\"C\" { fn getpid() -> i32; }"].concat(),
        ["#[", "link(name = \"c\")]"].concat(),
    ];
    for sample in &samples {
        assert_eq!(violations(file, sample).len(), 1, "{sample}");
    }
    let portable = ["let x: std", "::os::raw::c_int = 0;"].concat();
    assert!(violations(file, &portable).is_empty());
    assert!(violations(file, "use crystal_sys::net::UnixStream;").is_empty());
}
