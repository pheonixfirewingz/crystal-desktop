//! Shared user profile picture (avatar) resolution across Crystal Desktop.
//!
//! Resolves a user's avatar from `~/.face`, `~/.face.icon`, the `Icon=` key in
//! `/var/lib/AccountsService/users/<user>`, and
//! `/var/lib/AccountsService/icons/<user>`, preferring the most recently
//! modified regular file.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

const ACCOUNTS_SERVICE_ROOT: &str = "/var/lib/AccountsService";

/// Returns the best readable profile picture path for `user`, checking `home`
/// (`~/.face`, `~/.face.icon`) and AccountsService
/// (`/var/lib/AccountsService/users/<user>` `Icon=` and
/// `/var/lib/AccountsService/icons/<user>`).
///
/// When multiple files exist and are readable, the most recently modified file
/// wins so updates written to `~/.face` take effect even when AccountsService
/// is absent or out of date, and updates written through AccountsService take
/// effect even when an older `~/.face` exists.
pub fn avatar_path(user: &str, home: Option<&Path>) -> Option<PathBuf> {
    avatar_path_in(user, home, Path::new(ACCOUNTS_SERVICE_ROOT))
}

/// Returns the current session user's profile picture path, or `None` when
/// `CRYSTAL_DETERMINISTIC` is set (so acceptance goldens never depend on the
/// host user's picture).
pub fn current_user_avatar_path() -> Option<PathBuf> {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return None;
    }
    let user = crystal_sys::auth::current_username()
        .ok()
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    avatar_path(&user, home.as_deref())
}

/// Parses the `Icon=` entry from an AccountsService user file
/// (`/var/lib/AccountsService/users/<user>`).
pub fn parse_accounts_service_icon(contents: &str) -> Option<PathBuf> {
    let mut in_user_section = false;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_user_section = section.trim() == "User";
            continue;
        }
        if !in_user_section {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "Icon"
        {
            let value = value.trim();
            if !value.is_empty() {
                let path = PathBuf::from(value);
                if path.is_absolute() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn valid_account_name(user: &str) -> bool {
    !user.is_empty() && user != "." && user != ".." && !user.contains(['/', '\0'])
}

fn avatar_path_in(user: &str, home: Option<&Path>, accounts_root: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(4);
    if let Some(home) = home {
        candidates.push(home.join(".face"));
        candidates.push(home.join(".face.icon"));
    }
    if valid_account_name(user) {
        let user_file = accounts_root.join("users").join(user);
        if let Ok(contents) = std::fs::read_to_string(&user_file)
            && let Some(icon) = parse_accounts_service_icon(&contents)
        {
            candidates.push(icon);
        }
        candidates.push(accounts_root.join("icons").join(user));
    }

    let mut seen = Vec::with_capacity(candidates.len());
    let mut best: Option<(PathBuf, Option<SystemTime>)> = None;
    for path in candidates {
        if seen.iter().any(|existing| existing == &path) {
            continue;
        }
        seen.push(path.clone());
        // Only stat: opening a FIFO here would block. Readers open the
        // chosen path themselves (the greeter daemon as the user, without
        // blocking).
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().ok();
        let replace = match &best {
            None => true,
            Some((_, best_time)) => match (modified, *best_time) {
                (Some(t), Some(b)) => t > b,
                (Some(_), None) => true,
                _ => false,
            },
        };
        if replace {
            best = Some((path, modified));
        }
    }
    best.map(|(path, _)| path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "crystal-config-avatar-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_accounts_service_icon_in_user_section_only() {
        let text = "\
[Other]
Icon=/wrong/path.png

[User]
Language=en_US.UTF-8
Icon=/var/lib/AccountsService/icons/alice
SystemAccount=false
";
        assert_eq!(
            parse_accounts_service_icon(text),
            Some(PathBuf::from("/var/lib/AccountsService/icons/alice"))
        );
        assert_eq!(
            parse_accounts_service_icon("[User]\nIcon=relative.png\n"),
            None
        );
        assert_eq!(parse_accounts_service_icon("[User]\nIcon=\n"), None);
    }

    #[test]
    fn resolves_face_face_icon_and_accounts_service_fallbacks() {
        let root = temp_dir("fallbacks");
        let home = root.join("home");
        let acct = root.join("accounts");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(acct.join("users")).unwrap();
        std::fs::create_dir_all(acct.join("icons")).unwrap();

        assert_eq!(avatar_path_in("alice", Some(&home), &acct), None);

        // AccountsService icons/<user>
        let svc_icon = acct.join("icons/alice");
        std::fs::write(&svc_icon, b"png").unwrap();
        assert_eq!(
            avatar_path_in("alice", Some(&home), &acct),
            Some(svc_icon.clone())
        );

        // AccountsService users/<user> Icon= custom path (newer)
        let custom = root.join("custom.png");
        std::thread::sleep(std::time::Duration::from_millis(15));
        std::fs::write(&custom, b"png2").unwrap();
        std::fs::write(
            acct.join("users/alice"),
            format!("[User]\nIcon={}\n", custom.display()),
        )
        .unwrap();
        assert_eq!(avatar_path_in("alice", Some(&home), &acct), Some(custom));

        // ~/.face.icon (newer)
        let face_icon = home.join(".face.icon");
        std::thread::sleep(std::time::Duration::from_millis(15));
        std::fs::write(&face_icon, b"png3").unwrap();
        assert_eq!(avatar_path_in("alice", Some(&home), &acct), Some(face_icon));

        // ~/.face (newest)
        let face = home.join(".face");
        std::thread::sleep(std::time::Duration::from_millis(15));
        std::fs::write(&face, b"png4").unwrap();
        assert_eq!(
            avatar_path_in("alice", Some(&home), &acct),
            Some(face.clone())
        );

        // If AccountsService icon is updated later, it wins over the older ~/.face.
        std::thread::sleep(std::time::Duration::from_millis(15));
        std::fs::write(&svc_icon, b"png5").unwrap();
        assert_eq!(avatar_path_in("alice", Some(&home), &acct), Some(svc_icon));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_in_username() {
        let root = temp_dir("traversal");
        let acct = root.join("accounts");
        std::fs::create_dir_all(acct.join("icons")).unwrap();
        std::fs::write(root.join("escape"), b"png").unwrap();
        assert_eq!(avatar_path_in("../../escape", None, &acct), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
