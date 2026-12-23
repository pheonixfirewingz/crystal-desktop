//! `crystal-greeter`: Crystal's display manager and login screen.
//!
//! ```text
//! crystal-greeter                     the daemon (root, from crystal-greeter.service)
//! crystal-greeter --ui                the login screen (run by the daemon in crystal-comp --kiosk)
//! crystal-greeter --switch            show the login screen to switch users (from a session)
//! crystal-greeter --set autologin USER|none   change automatic login (root)
//! ```
mod config;
mod daemon;
mod setup;
mod ui;
mod wire;
mod worker;

use std::process::ExitCode;

fn switch_user() -> Result<(), Box<dyn std::error::Error>> {
    let mut stream = crystal_sys::net::UnixStream::connect(config::SOCKET)
        .map_err(|_| "The Crystal login manager is not running")?;
    wire::send(&mut stream, &["switch"])?;
    Ok(())
}

fn set(key: &str, value: &str) -> Result<(), Box<dyn std::error::Error>> {
    if crystal_sys::process::user_id() != 0 {
        return Err("changing the login manager needs root".into());
    }
    let value = match (key, value) {
        ("autologin", "none" | "") => None,
        ("autologin", user) if config::valid_user(user) => {
            crystal_sys::users::by_name(user).map_err(|_| format!("no user {user}"))?;
            Some(user)
        }
        ("autologin_session", session)
            if session
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) =>
        {
            (!session.is_empty()).then_some(session)
        }
        _ => return Err(format!("cannot set {key} to {value}").into()),
    };
    let path = std::path::Path::new(config::CONFIG);
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let updated = config::set_value(&text, key, value);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let staging = path.with_extension("conf.new");
    std::fs::write(&staging, updated)?;
    std::fs::rename(staging, path)?;
    Ok(())
}

fn main() -> ExitCode {
    let _ = crystal_sys::process::return_large_allocations();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        [] => {
            if crystal_sys::process::user_id() != 0 {
                Err("the login manager must run as root (crystal-greeter.service)".into())
            } else {
                daemon::Daemon::new(config::Config::load())
                    .and_then(daemon::Daemon::run)
                    .map_err(Into::into)
            }
        }
        ["--ui"] => ui::run(),
        ["--worker"] => worker::run(),
        ["--switch"] => switch_user(),
        ["--set", key, value] => set(key, value),
        ["--help" | "-h"] => {
            println!(
                "crystal-greeter [--ui | --switch | --set autologin USER|none | --set autologin_session ID]"
            );
            Ok(())
        }
        _ => Err("unknown arguments; see --help".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("crystal-greeter: {error}");
            ExitCode::FAILURE
        }
    }
}
