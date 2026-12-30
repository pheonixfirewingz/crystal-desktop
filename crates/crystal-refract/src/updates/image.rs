//! Image-based (immutable) systems, whose `/usr` is a read-only image that
//! updates whole: Crystal Linux (`crystal-update` rebuilds the image from
//! Arch Linux's repositories) and rpm-ostree systems (Fedora Atomic desktops
//! and their derivatives). Their packages cannot be removed one by one, and
//! an update stages a new image that starts at the next boot.
//!
//! Crystal Linux has no pacman database at run time (the image keeps only
//! `/usr`), so the image carries its package list in [`CRYSTAL_PACKAGES`],
//! and `crystal-update` writes the list of the image it staged to
//! [`CRYSTAL_STAGED`]. Updates are found by comparing that list with Arch's
//! repository databases, downloaded into the user's cache and read with
//! `pacman -Sl`; no root and no `checkupdates` are needed.

use super::{PackageSource, PendingUpdate, capture};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

/// Present on Crystal Linux (the same marker `crystal-admin` checks).
pub const CRYSTAL_UPDATER: &str = "/usr/lib/crystal-linux/crystal-update-run";
/// The running image's packages, written when the image is built.
pub const CRYSTAL_PACKAGES: &str = "/usr/lib/crystal-linux/packages";
/// The packages of the image `crystal-update` staged for the next boot.
pub const CRYSTAL_STAGED: &str = "/var/lib/crystal-linux/staged";
/// The build configuration `crystal-update` uses (its `Mirror=`).
const CRYSTAL_BUILD_CONFIG: &str = "/usr/share/crystal-linux/mkosi/mkosi.conf";
const CRYSTAL_DEFAULT_MIRROR: &str = "https://geo.mirror.pkgbuild.com";
/// The repositories a Crystal Linux image is built from (mkosi's Arch
/// default).
const CRYSTAL_REPOS: [&str; 2] = ["core", "extra"];
/// Present on a booted ostree system.
const OSTREE_BOOTED: &str = "/run/ostree-booted";
/// `rpm-ostree upgrade --check` and `status --pending-exit-77`: the answer
/// is "no update" / "an update is staged".
const OSTREE_EXIT_77: i32 = 77;
/// Longest a repository database download may take.
const DOWNLOAD_TIMEOUT_SECS: &str = "120";

/// Which kind of image-based system this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    CrystalLinux,
    RpmOstree,
}

pub fn detect(command_exists: impl Fn(&str) -> bool) -> Option<Kind> {
    if is_file(Path::new(CRYSTAL_UPDATER)) {
        Some(Kind::CrystalLinux)
    } else if crystal_sys::fs::metadata(OSTREE_BOOTED).is_ok() && command_exists("rpm-ostree") {
        Some(Kind::RpmOstree)
    } else {
        None
    }
}

fn is_file(path: &Path) -> bool {
    crystal_sys::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// One package of an image's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePackage {
    pub name: String,
    pub version: String,
    /// Asked for by the image's configuration rather than pulled in.
    pub explicit: bool,
}

/// An image's package list: `version=<image version>` (staged lists only),
/// then one `name version [explicit]` line per package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackageList {
    pub version: Option<String>,
    pub packages: Vec<ImagePackage>,
}

pub fn parse_package_list(text: &str) -> PackageList {
    let mut list = PackageList::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(version) = line.strip_prefix("version=") {
            list.version = Some(version.trim().to_owned()).filter(|v| !v.is_empty());
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(name), Some(version)) = (fields.next(), fields.next()) else {
            continue;
        };
        list.packages.push(ImagePackage {
            name: name.to_owned(),
            version: version.to_owned(),
            explicit: fields.next() == Some("explicit"),
        });
    }
    list
}

fn read_package_list(path: &str) -> Option<PackageList> {
    crystal_sys::fs::read_to_string(path)
        .ok()
        .map(|text| parse_package_list(&text))
}

/// Whether the running image carries its package list.
pub fn crystal_has_package_list() -> bool {
    is_file(Path::new(CRYSTAL_PACKAGES))
}

/// The running image's packages, or `None` on an image built before it
/// carried a list.
pub fn crystal_running_packages() -> Option<PackageList> {
    read_package_list(CRYSTAL_PACKAGES)
}

/// `IMAGE_VERSION` from os-release text.
pub fn parse_image_version(os_release: &str) -> Option<String> {
    os_release.lines().find_map(|line| {
        let value = line.strip_prefix("IMAGE_VERSION=")?;
        let value = value.trim().trim_matches(['"', '\'']);
        (!value.is_empty()).then(|| value.to_owned())
    })
}

fn running_image_version() -> Option<String> {
    ["/etc/os-release", "/usr/lib/os-release"]
        .into_iter()
        .find_map(|path| crystal_sys::fs::read_to_string(path).ok())
        .and_then(|text| parse_image_version(&text))
}

/// The image `crystal-update` staged, when it is not the one running (after
/// the restart into it, the staged list describes the running image).
pub fn crystal_staged() -> Option<PackageList> {
    let staged = read_package_list(CRYSTAL_STAGED)?;
    let version = staged.version.as_deref()?;
    (running_image_version().as_deref() != Some(version)).then_some(staged)
}

/// Packages the repositories hold in a newer version than the image the
/// next boot starts (the staged one, else the running one).
pub fn crystal_pending(cancel: &AtomicBool) -> Result<Vec<PendingUpdate>, String> {
    let Some(base) = crystal_staged().or_else(crystal_running_packages) else {
        return Err(
            "This system image has no package list. It gets one with the next update.".into(),
        );
    };
    let cache = repo_cache_dir().ok_or("No cache folder for the package lists.")?;
    let mirror = crystal_sys::fs::read_to_string(CRYSTAL_BUILD_CONFIG)
        .ok()
        .and_then(|text| parse_mirror(&text))
        .unwrap_or_else(|| CRYSTAL_DEFAULT_MIRROR.to_owned());
    let listing = sync_and_list(&cache, &mirror, &CRYSTAL_REPOS, cancel)?;
    Ok(pending_from_listing(&base.packages, &listing))
}

/// `Mirror=` from an mkosi configuration.
pub fn parse_mirror(config: &str) -> Option<String> {
    config.lines().find_map(|line| {
        let value = line.trim().strip_prefix("Mirror=")?.trim();
        (!value.is_empty()).then(|| value.trim_end_matches('/').to_owned())
    })
}

fn repo_cache_dir() -> Option<PathBuf> {
    Some(crystal_sys::dirs::cache_home()?.join("crystal/image-repos"))
}

/// Brings the repository databases in `dir` up to date (a database that
/// has not changed is not downloaded again) and returns `pacman -Sl` output
/// for them.
fn sync_and_list(
    dir: &Path,
    mirror: &str,
    repos: &[&str],
    cancel: &AtomicBool,
) -> Result<String, String> {
    let sync = dir.join("sync");
    crystal_sys::fs::create_dir_all(&sync)
        .map_err(|e| format!("Could not create {}: {e}", sync.display()))?;
    let arch = std::env::consts::ARCH;
    for repo in repos {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Err("Cancelled.".into());
        }
        download_database(
            &format!("{mirror}/{repo}/os/{arch}/{repo}.db"),
            &sync.join(format!("{repo}.db")),
        )?;
    }
    // Arch does not sign its databases (its own pacman.conf has
    // DatabaseOptional); they come over HTTPS, are only listed here, and
    // the image build checks every package's signature.
    let mut config =
        format!("[options]\nArchitecture = {arch}\nSigLevel = Required DatabaseOptional\n");
    for repo in repos {
        config.push_str(&format!("[{repo}]\n"));
    }
    let config_path = dir.join("pacman.conf");
    crystal_sys::fs::write(&config_path, config)
        .map_err(|e| format!("Could not write {}: {e}", config_path.display()))?;
    let mut cmd = Command::new("pacman");
    cmd.arg("-Sl")
        .arg("--config")
        .arg(&config_path)
        .arg("--dbpath")
        .arg(dir)
        .args(repos);
    match capture(&mut cmd) {
        Ok((0, out, _)) => Ok(out),
        Ok((_, _, err)) => Err(first_line(&err, "Could not read the package lists.")),
        Err(e) => Err(format!("Could not run pacman: {e}")),
    }
}

/// Downloads `url` to `target` unless the server's copy is no newer.
fn download_database(url: &str, target: &Path) -> Result<(), String> {
    let part = target.with_extension("db.part");
    let _ = crystal_sys::fs::remove_file(&part);
    let mut cmd = Command::new("curl");
    cmd.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        DOWNLOAD_TIMEOUT_SECS,
        "--remote-time",
        "--output",
    ])
    .arg(&part);
    if is_file(target) {
        cmd.arg("--time-cond").arg(target);
    }
    cmd.arg(url);
    match capture(&mut cmd) {
        Ok((0, _, _)) => {}
        Ok((_, _, err)) => {
            let _ = crystal_sys::fs::remove_file(&part);
            return Err(first_line(&err, "Could not download the package lists."));
        }
        Err(e) => return Err(format!("Could not run curl: {e}")),
    }
    // A 304 (not modified) writes nothing.
    if crystal_sys::fs::metadata(&part).is_ok_and(|meta| meta.len() > 0) {
        crystal_sys::fs::rename(&part, target)
            .map_err(|e| format!("Could not save {}: {e}", target.display()))?;
    } else {
        let _ = crystal_sys::fs::remove_file(&part);
    }
    Ok(())
}

fn first_line(text: &str, fallback: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

/// Compares an image's packages with `pacman -Sl` lines
/// (`repo name version [installed]`).
pub fn pending_from_listing(packages: &[ImagePackage], listing: &str) -> Vec<PendingUpdate> {
    let available: HashMap<&str, &str> = listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _repo = fields.next()?;
            Some((fields.next()?, fields.next()?))
        })
        .collect();
    packages
        .iter()
        .filter_map(|pkg| {
            let newer = *available.get(pkg.name.as_str())?;
            (vercmp(newer, &pkg.version) == Ordering::Greater).then(|| PendingUpdate {
                name: pkg.name.clone(),
                current: pkg.version.clone(),
                available: newer.to_owned(),
                source: PackageSource::System,
                id: String::new(),
                scope: None,
            })
        })
        .collect()
}

/// pacman's version order (`alpm_pkg_vercmp`): `[epoch:]version[-release]`,
/// each part compared with rpm's segment rules.
pub fn vercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (epoch_a, version_a, release_a) = split_evr(a);
    let (epoch_b, version_b, release_b) = split_evr(b);
    rpmvercmp(epoch_a, epoch_b)
        .then_with(|| rpmvercmp(version_a, version_b))
        .then_with(|| match (release_a, release_b) {
            (Some(x), Some(y)) => rpmvercmp(x, y),
            _ => Ordering::Equal,
        })
}

fn split_evr(evr: &str) -> (&str, &str, Option<&str>) {
    let digits = evr.bytes().take_while(u8::is_ascii_digit).count();
    let (epoch, rest) = if evr.as_bytes().get(digits) == Some(&b':') {
        let epoch = &evr[..digits];
        (
            if epoch.is_empty() { "0" } else { epoch },
            &evr[digits + 1..],
        )
    } else {
        ("0", evr)
    };
    match rest.rfind('-') {
        Some(dash) => (epoch, &rest[..dash], Some(&rest[dash + 1..])),
        None => (epoch, rest, None),
    }
}

/// rpm's segment comparison, as pacman implements it (`rpmvercmp`).
fn rpmvercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (start_i, start_j) = (i, j);
        while i < a.len() && !a[i].is_ascii_alphanumeric() {
            i += 1;
        }
        while j < b.len() && !b[j].is_ascii_alphanumeric() {
            j += 1;
        }
        if i >= a.len() || j >= b.len() {
            break;
        }
        // A longer run of separators is the newer version.
        if i - start_i != j - start_j {
            return (i - start_i).cmp(&(j - start_j));
        }
        let numeric = a[i].is_ascii_digit();
        let class = |c: &u8| {
            if numeric {
                c.is_ascii_digit()
            } else {
                c.is_ascii_alphabetic()
            }
        };
        let seg_a_end = i + a[i..].iter().take_while(|c| class(c)).count();
        let seg_b_end = j + b[j..].iter().take_while(|c| class(c)).count();
        let (mut seg_a, mut seg_b) = (&a[i..seg_a_end], &b[j..seg_b_end]);
        if seg_b.is_empty() {
            // A number beats letters; letters lose to a number.
            return if numeric {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        if numeric {
            while seg_a.first() == Some(&b'0') {
                seg_a = &seg_a[1..];
            }
            while seg_b.first() == Some(&b'0') {
                seg_b = &seg_b[1..];
            }
            match seg_a.len().cmp(&seg_b.len()) {
                Ordering::Equal => {}
                longer => return longer,
            }
        }
        match seg_a.cmp(seg_b) {
            Ordering::Equal => {}
            order => return order,
        }
        i = seg_a_end;
        j = seg_b_end;
    }
    let (rest_a, rest_b) = (&a[i.min(a.len())..], &b[j.min(b.len())..]);
    if rest_a.is_empty() && rest_b.is_empty() {
        return Ordering::Equal;
    }
    // Whatever is left decides; a leftover letter never beats nothing.
    let a_alpha = rest_a.first().is_some_and(u8::is_ascii_alphabetic);
    let b_alpha = rest_b.first().is_some_and(u8::is_ascii_alphabetic);
    if (rest_a.is_empty() && !b_alpha) || a_alpha {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

/// One image version reported by `systemd-sysupdate list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageVersion {
    pub version: String,
    pub installed: bool,
    pub running: bool,
    /// Installed in the inactive slot and newer than the running image.
    pub pending: bool,
    pub available: bool,
}

impl ImageVersion {
    pub fn status_label(&self) -> &'static str {
        if self.running {
            "Running"
        } else if self.pending {
            "Pending (next restart)"
        } else if self.installed {
            "Installed (fallback)"
        } else if self.available {
            "Available"
        } else {
            "Listed"
        }
    }
}

/// Summary of the most recent `crystal-update.service` run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastUpdateRun {
    pub result: String,
    pub timestamp: String,
}

impl LastUpdateRun {
    pub fn summary(&self) -> String {
        if self.timestamp.is_empty() {
            self.result.clone()
        } else {
            format!("{} · {}", self.result, self.timestamp)
        }
    }
}

/// Image version and update-service status on Crystal Linux.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageStatus {
    pub running_version: Option<String>,
    pub pending_version: Option<String>,
    pub versions: Vec<ImageVersion>,
    pub last_run: Option<LastUpdateRun>,
}

/// Parses `systemd-sysupdate list` output into structured image versions.
pub fn parse_sysupdate_list(output: &str, running: Option<&str>) -> Vec<ImageVersion> {
    let mut versions = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('(') {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let Some(first) = tokens.next() else {
            continue;
        };
        if first.eq_ignore_ascii_case("VERSION") {
            continue;
        }
        let (glyph, version) = match first {
            "●" | "*" | "✓" | "+" | "↓" | "→" | "v" | "↻" | "@" | "✗" | "x" => {
                let Some(ver) = tokens.next() else {
                    continue;
                };
                (Some(first), ver)
            }
            _ => (None, first),
        };
        if version.is_empty()
            || version.eq_ignore_ascii_case("VERSION")
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        {
            continue;
        }
        if versions.iter().any(|v: &ImageVersion| v.version == version) {
            continue;
        }
        let installed = matches!(glyph, Some("●" | "*" | "✓" | "+" | "↻" | "@") | None);
        let available = matches!(glyph, Some("↓" | "→" | "v" | "↻" | "@"));
        let is_running = running == Some(version);
        let pending = installed
            && !is_running
            && running.is_none_or(|cur| vercmp(version, cur) == Ordering::Greater);
        versions.push(ImageVersion {
            version: version.to_owned(),
            installed,
            running: is_running,
            pending,
            available,
        });
        if versions.len() >= 16 {
            break;
        }
    }
    versions.sort_by(|a, b| vercmp(&b.version, &a.version));
    versions
}

/// Parses `systemctl show crystal-update.service --property=...` output.
pub fn parse_last_update_run(output: &str) -> Option<LastUpdateRun> {
    let mut active_state = "";
    let mut result = "";
    let mut start_ts = "";
    let mut exit_ts = "";
    let mut exit_status = "";
    for line in output.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key {
            "ActiveState" => active_state = value,
            "Result" => result = value,
            "ExecMainStartTimestamp" => start_ts = value,
            "ExecMainExitTimestamp" => exit_ts = value,
            "ExecMainStatus" => exit_status = value,
            _ => {}
        }
    }
    if active_state == "activating" || active_state == "active" {
        return Some(LastUpdateRun {
            result: "Running".into(),
            timestamp: start_ts.to_owned(),
        });
    }
    let ts = if !exit_ts.is_empty() {
        exit_ts
    } else {
        start_ts
    };
    if ts.is_empty() && matches!(result, "" | "success") && active_state != "failed" {
        return None;
    }
    let label = match result {
        "success" => "Succeeded".to_owned(),
        "exit-code" if !exit_status.is_empty() && exit_status != "0" => {
            format!("Failed (exit {exit_status})")
        }
        "timeout" => "Timed out".to_owned(),
        "" if active_state == "failed" => "Failed".to_owned(),
        "" => "Completed".to_owned(),
        other => format!("Failed ({other})"),
    };
    Some(LastUpdateRun {
        result: label,
        timestamp: ts.to_owned(),
    })
}

/// Collects running/installed/pending Crystal Linux image versions
/// (`systemd-sysupdate list`) and the last `crystal-update.service` run.
pub fn crystal_image_status() -> ImageStatus {
    let running_version = running_image_version();
    let mut list_cmd = Command::new("systemd-sysupdate");
    list_cmd.args(["list", "--no-pager", "--no-legend"]);
    let versions = capture(&mut list_cmd)
        .ok()
        .filter(|(code, _, _)| *code == 0)
        .map(|(_, out, _)| parse_sysupdate_list(&out, running_version.as_deref()))
        .unwrap_or_default();

    let pending_version = crystal_staged().and_then(|s| s.version).or_else(|| {
        versions
            .iter()
            .find(|v| v.pending)
            .map(|v| v.version.clone())
    });

    let mut svc_cmd = Command::new("systemctl");
    svc_cmd.args([
        "show",
        "crystal-update.service",
        "--property=ActiveState,Result,ExecMainStartTimestamp,ExecMainExitTimestamp,ExecMainStatus",
    ]);
    let last_run = capture(&mut svc_cmd)
        .ok()
        .filter(|(code, _, _)| *code == 0)
        .and_then(|(_, out, _)| parse_last_update_run(&out));

    ImageStatus {
        running_version,
        pending_version,
        versions,
        last_run,
    }
}

/// rpm-ostree: one "System image" entry when the remote has a newer image.
pub fn ostree_pending() -> Result<Vec<PendingUpdate>, String> {
    let mut cmd = Command::new("rpm-ostree");
    cmd.args(["upgrade", "--check"]);
    match capture(&mut cmd) {
        Ok((OSTREE_EXIT_77, _, _)) => Ok(Vec::new()),
        Ok((0, out, _)) => {
            let mut status = Command::new("rpm-ostree");
            status.args(["status", "--booted"]);
            let current = capture(&mut status)
                .ok()
                .and_then(|(_, out, _)| parse_ostree_version(&out, None))
                .unwrap_or_default();
            let available = parse_ostree_version(&out, Some("AvailableUpdate:"))
                .unwrap_or_else(|| "newer image".into());
            Ok(vec![PendingUpdate {
                name: "System image".into(),
                current,
                available,
                source: PackageSource::System,
                id: String::new(),
                scope: None,
            }])
        }
        Ok((_, _, err)) => Err(first_line(&err, "rpm-ostree could not check for updates.")),
        Err(e) => Err(format!("Could not run rpm-ostree: {e}")),
    }
}

/// The first `Version:` value (without its date) in rpm-ostree output,
/// after `marker` when one is given.
pub fn parse_ostree_version(output: &str, marker: Option<&str>) -> Option<String> {
    let mut lines = output.lines();
    if let Some(marker) = marker {
        lines.find(|line| line.trim() == marker)?;
    }
    lines.find_map(|line| {
        let value = line.trim().strip_prefix("Version:")?.trim();
        let version = value.split_whitespace().next()?;
        Some(version.to_owned())
    })
}

/// Whether rpm-ostree has a new deployment waiting for the next boot.
pub fn ostree_staged() -> bool {
    let mut cmd = Command::new("rpm-ostree");
    cmd.args(["status", "--pending-exit-77"]);
    matches!(capture(&mut cmd), Ok((OSTREE_EXIT_77, _, _)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_like_pacman() {
        // Expected values from pacman's vercmp.
        let cases = [
            ("1.5.0", "1.5.0", Ordering::Equal),
            ("1.5.1", "1.5.0", Ordering::Greater),
            ("1.5.0-1", "1.5.0-2", Ordering::Less),
            ("1.5.0-2", "1.5.1-1", Ordering::Less),
            ("1.5", "1.5-1", Ordering::Equal),
            ("1.0", "1.0.a", Ordering::Less),
            ("1.0.a", "1.0.b", Ordering::Less),
            ("1.0alpha", "1.0", Ordering::Less),
            ("1.0", "1.0pre", Ordering::Greater),
            ("1.0", "1.0.1", Ordering::Less),
            ("1.0", "1.0_1", Ordering::Less),
            ("1.0.1", "1.0_1", Ordering::Equal),
            ("1.0..1", "1.0.1", Ordering::Greater),
            ("1:1.0", "2.0", Ordering::Greater),
            ("0:1.0", "1.0", Ordering::Equal),
            ("1:1.0", "1:2.0", Ordering::Less),
            ("1.5.b-1", "1.5.b", Ordering::Equal),
            ("1.5-1", "1.5.b", Ordering::Less),
            ("010", "10", Ordering::Equal),
            ("10", "9", Ordering::Greater),
            ("1.0a", "1.0b", Ordering::Less),
            ("20261224-1", "20261110-1", Ordering::Greater),
            ("1.0+1", "1.0", Ordering::Greater),
            ("r123", "r45", Ordering::Greater),
        ];
        for (a, b, expected) in cases {
            assert_eq!(vercmp(a, b), expected, "{a} vs {b}");
            assert_eq!(vercmp(b, a), expected.reverse(), "{b} vs {a}");
        }
    }

    #[test]
    fn parses_package_lists_and_finds_updates() {
        let list = parse_package_list(
            "version=261227.1200\nacl 2.4.0-1 explicit\nbash 5.3.3-1\n\nbad\nzstd 1.5.7-2\n",
        );
        assert_eq!(list.version.as_deref(), Some("261227.1200"));
        assert_eq!(list.packages.len(), 3);
        assert!(list.packages[0].explicit && !list.packages[1].explicit);

        let listing = "core acl 2.4.0-1\ncore bash 5.3.4-1\nextra zstd 1:1.0-1\nextra new 1-1\n";
        let pending = pending_from_listing(&list.packages, listing);
        let names: Vec<_> = pending.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["bash", "zstd"]);
        assert_eq!(pending[0].current, "5.3.3-1");
        assert_eq!(pending[0].available, "5.3.4-1");
    }

    #[test]
    fn reads_image_version_mirror_and_ostree_output() {
        assert_eq!(
            parse_image_version("NAME=\"Crystal Linux\"\nIMAGE_VERSION=261223.1842\n").as_deref(),
            Some("261223.1842")
        );
        assert_eq!(parse_image_version("NAME=Arch\n"), None);
        assert_eq!(
            parse_mirror("[Distribution]\nMirror=https://geo.mirror.pkgbuild.com/\n").as_deref(),
            Some("https://geo.mirror.pkgbuild.com")
        );
        let check = "Note: --check and --preview may be unreliable.\nAvailableUpdate:\n        Version: 41.20241201.0 (2024-12-01T00:00:00Z)\n         Commit: abc\n";
        assert_eq!(
            parse_ostree_version(check, Some("AvailableUpdate:")).as_deref(),
            Some("41.20241201.0")
        );
        let status = "State: idle\nDeployments:\n● fedora:fedora/41/x86_64/silverblue\n                  Version: 41.20241120.0 (2024-11-20T00:00:00Z)\n";
        assert_eq!(
            parse_ostree_version(status, None).as_deref(),
            Some("41.20241120.0")
        );
        assert_eq!(
            parse_ostree_version("nothing", Some("AvailableUpdate:")),
            None
        );
    }

    #[test]
    fn parses_sysupdate_list_and_last_update_run() {
        let out = "\
  VERSION      TIMESTAMP                  PTFLAGS\n\
● 261228.0900  Mon 2026-12-28 09:00:00    0\n\
✓ 261227.1200  Sun 2026-12-27 12:00:00    0\n\
↓ 261229.0800  Tue 2026-12-29 08:00:00    0\n\
(3 versions listed)\n";
        let versions = parse_sysupdate_list(out, Some("261227.1200"));
        assert_eq!(versions.len(), 3);
        // Sorted newest-first.
        assert_eq!(versions[0].version, "261229.0800");
        assert!(versions[0].available && !versions[0].installed);
        assert_eq!(versions[1].version, "261228.0900");
        assert!(versions[1].installed && versions[1].pending && !versions[1].running);
        assert_eq!(versions[2].version, "261227.1200");
        assert!(versions[2].installed && versions[2].running && !versions[2].pending);

        let show_ok = "\
ActiveState=inactive\n\
Result=success\n\
ExecMainStartTimestamp=Mon 2026-12-28 09:00:01 UTC\n\
ExecMainExitTimestamp=Mon 2026-12-28 09:04:12 UTC\n\
ExecMainStatus=0\n";
        let run = parse_last_update_run(show_ok).expect("completed run");
        assert_eq!(run.result, "Succeeded");
        assert_eq!(run.timestamp, "Mon 2026-12-28 09:04:12 UTC");

        let show_fail = "\
ActiveState=failed\n\
Result=exit-code\n\
ExecMainExitTimestamp=Mon 2026-12-28 09:05:00 UTC\n\
ExecMainStatus=1\n";
        let run = parse_last_update_run(show_fail).expect("failed run");
        assert_eq!(run.result, "Failed (exit 1)");

        let show_never = "\
ActiveState=inactive\n\
Result=success\n\
ExecMainStartTimestamp=\n\
ExecMainExitTimestamp=\n\
ExecMainStatus=0\n";
        assert_eq!(parse_last_update_run(show_never), None);
    }
}
