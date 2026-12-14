//! The greeter's settings (`/etc/crystal/greeter.conf`), the sessions it
//! can start (`wayland-sessions`), what it remembers between logins, and the
//! people it lists.

use std::path::{Path, PathBuf};

pub const CONFIG: &str = "/etc/crystal/greeter.conf";
pub const STATE: &str = "/var/lib/crystal-greeter/state";
pub const SOCKET_DIR: &str = "/run/crystal-greeter";
pub const SOCKET: &str = "/run/crystal-greeter/socket";
/// Root-owned `XDG_CONFIG_HOME` staged for the greeter's `crystal-comp`.
pub const GREETER_CONFIG_HOME: &str = "/run/crystal-greeter/config";

/// `greeter.conf`: `key = value` lines, `#` comments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// The VT the login screen starts on.
    pub vt: u16,
    /// Log this user in without asking, once, when the computer starts.
    pub autologin: Option<String>,
    /// The session for automatic login (a `wayland-sessions` ID).
    pub autologin_session: Option<String>,
    /// The system user the login screen runs as.
    pub greeter_user: String,
    /// Where `crystal-comp` and the greeter UI are installed.
    pub crystal_home: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            vt: 1,
            autologin: None,
            autologin_session: None,
            greeter_user: "crystal-greeter".into(),
            crystal_home: None,
        }
    }
}

pub fn values(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let line = line.split('#').next()?.trim();
        let (key, value) = line.split_once('=')?;
        Some((key.trim(), value.trim()))
    })
}

impl Config {
    pub fn parse(text: &str) -> Self {
        let mut config = Self::default();
        for (key, value) in values(text) {
            match key {
                "vt" => {
                    if let Ok(vt) = value.parse::<u16>()
                        && (1..=63).contains(&vt)
                    {
                        config.vt = vt;
                    }
                }
                "autologin" if valid_user(value) => config.autologin = Some(value.into()),
                "autologin_session" if !value.is_empty() => {
                    config.autologin_session = Some(value.into());
                }
                "greeter_user" if valid_user(value) => config.greeter_user = value.into(),
                "crystal_home" if value.starts_with('/') => {
                    config.crystal_home = Some(PathBuf::from(value));
                }
                _ => {}
            }
        }
        config
    }

    pub fn load() -> Self {
        std::fs::read_to_string(CONFIG)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }
}

pub fn valid_user(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
}

/// Sets (or with `None` removes) `key` in config text, keeping the rest.
pub fn set_value(text: &str, key: &str, value: Option<&str>) -> String {
    let mut out: Vec<String> = text
        .lines()
        .filter(|line| {
            line.split('#')
                .next()
                .and_then(|l| l.split_once('='))
                .is_none_or(|(k, _)| k.trim() != key)
        })
        .map(str::to_owned)
        .collect();
    if let Some(value) = value {
        out.push(format!("{key} = {value}"));
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// A session people can choose at the login screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    /// The desktop file name without `.desktop`.
    pub id: String,
    pub name: String,
    pub exec: Vec<String>,
    pub desktop_names: String,
}

/// Splits a desktop entry `Exec` line into words, dropping field codes.
pub fn exec_words(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut escaped, mut any) = (false, false, false);
    for c in exec.chars() {
        if escaped {
            word.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
            any = true;
        } else if c.is_whitespace() && !quoted {
            if any || !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            any = false;
        } else {
            word.push(c);
        }
    }
    if any || !word.is_empty() {
        words.push(word);
    }
    words
        .into_iter()
        .filter(|word| !(word.len() == 2 && word.starts_with('%')))
        .collect()
}

pub fn parse_session(id: &str, text: &str) -> Option<Session> {
    let (mut name, mut exec, mut names, mut hidden, mut in_entry) =
        (None, None, String::new(), false, false);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(value) = line.strip_prefix("Name=") {
            name.get_or_insert_with(|| value.to_owned());
        } else if let Some(value) = line.strip_prefix("Exec=") {
            exec = Some(exec_words(value));
        } else if let Some(value) = line.strip_prefix("DesktopNames=") {
            names = value.trim_end_matches(';').replace(';', ":");
        } else if line == "Hidden=true" || line == "NoDisplay=true" {
            hidden = true;
        }
    }
    let exec = exec.filter(|words| !words.is_empty())?;
    (!hidden).then(|| Session {
        id: id.to_owned(),
        name: name.unwrap_or_else(|| id.to_owned()),
        exec,
        desktop_names: names,
    })
}

/// The installed Wayland sessions, Crystal first.
pub fn sessions() -> Vec<Session> {
    let mut sessions: Vec<Session> = [
        "/usr/local/share/wayland-sessions",
        "/usr/share/wayland-sessions",
    ]
    .iter()
    .filter_map(|dir| std::fs::read_dir(dir).ok())
    .flat_map(|entries| entries.flatten())
    .filter_map(|entry| {
        let path = entry.path();
        let id = path.file_stem()?.to_str()?.to_owned();
        (path.extension()? == "desktop")
            .then(|| parse_session(&id, &std::fs::read_to_string(&path).ok()?))?
    })
    .take(32)
    .collect();
    sessions.sort_by_key(|session| (session.id != "crystal", session.name.to_lowercase()));
    sessions.dedup_by(|a, b| a.id == b.id);
    sessions
}

/// What the greeter remembers: the last user and each user's session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub last_user: Option<String>,
    pub sessions: Vec<(String, String)>,
}

impl State {
    pub fn parse(text: &str) -> Self {
        let mut state = Self::default();
        for (key, value) in values(text) {
            if key == "last_user" && valid_user(value) {
                state.last_user = Some(value.into());
            } else if let Some(user) = key.strip_prefix("session.")
                && valid_user(user)
                && !value.is_empty()
                && state.sessions.len() < 256
            {
                state.sessions.push((user.into(), value.into()));
            }
        }
        state
    }

    pub fn session_of(&self, user: &str) -> Option<&str> {
        self.sessions
            .iter()
            .find(|(name, _)| name == user)
            .map(|(_, id)| id.as_str())
    }

    pub fn remember(&mut self, user: &str, session: &str) {
        self.last_user = Some(user.into());
        self.sessions.retain(|(name, _)| name != user);
        self.sessions.push((user.into(), session.into()));
    }

    pub fn render(&self) -> String {
        let mut text = String::from("# Remembered by crystal-greeter.\n");
        if let Some(user) = &self.last_user {
            text.push_str(&format!("last_user = {user}\n"));
        }
        for (user, session) in &self.sessions {
            text.push_str(&format!("session.{user} = {session}\n"));
        }
        text
    }

    pub fn load() -> Self {
        std::fs::read_to_string(STATE)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Path::new(STATE);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, self.render());
    }
}

/// Someone the login screen lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub user: String,
    pub name: String,
    pub avatar: Option<PathBuf>,
}

/// People's accounts in `passwd` text, in the `login.defs` UID range, with
/// a login shell, by name.
pub fn people(passwd: &str, login_defs: &str) -> Vec<Person> {
    let value = |key: &str, default: u32| {
        values_ws(login_defs)
            .filter(|(k, _)| *k == key)
            .filter_map(|(_, v)| v.parse().ok())
            .next_back()
            .unwrap_or(default)
    };
    let (low, high) = (value("UID_MIN", 1000), value("UID_MAX", 60000));
    let mut people: Vec<Person> = passwd
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            let [user, _, uid, _, gecos, home, shell] = fields[..] else {
                return None;
            };
            let uid: u32 = uid.parse().ok()?;
            let nologin = shell.ends_with("/nologin") || shell.ends_with("/false");
            ((low..=high).contains(&uid) && !nologin && valid_user(user)).then(|| {
                let name = gecos.split(',').next().unwrap_or_default().trim();
                let home_path = (!home.is_empty()).then(|| Path::new(home));
                Person {
                    user: user.to_owned(),
                    name: if name.is_empty() {
                        user.to_owned()
                    } else {
                        name.to_owned()
                    },
                    // Stat only: the root daemon must not open users' files here.
                    avatar: crystal_config::avatar_candidates(user, home_path)
                        .into_iter()
                        .next(),
                }
            })
        })
        .take(64)
        .collect();
    people.sort_by_key(|person| person.name.to_lowercase());
    people
}

fn values_ws(text: &str) -> impl DoubleEndedIterator<Item = (&str, &str)> {
    text.lines()
        .filter_map(|line| line.split('#').next())
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?, words.next()?))
        })
        .collect::<Vec<_>>()
        .into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_edits_the_config() {
        let config = Config::parse("# Crystal\nvt = 2\nautologin = ada # me\ngreeter_user=-x\n");
        assert_eq!(config.vt, 2);
        assert_eq!(config.autologin.as_deref(), Some("ada"));
        assert_eq!(config.greeter_user, "crystal-greeter");
        assert_eq!(Config::parse("vt = 99\n").vt, 1);
        let text = set_value("vt = 2\nautologin = ada\n", "autologin", Some("bob"));
        assert_eq!(text, "vt = 2\nautologin = bob\n");
        assert_eq!(set_value(&text, "autologin", None), "vt = 2\n");
    }

    #[test]
    fn reads_sessions() {
        let session = parse_session(
            "crystal",
            "[Desktop Entry]\nName=Crystal\nExec=\"/home/ada/.local/bin/crystal-session\" %U\n\
             DesktopNames=Crystal;\nType=Application\n",
        )
        .unwrap();
        assert_eq!(session.exec, ["/home/ada/.local/bin/crystal-session"]);
        assert_eq!(session.desktop_names, "Crystal");
        assert_eq!(exec_words("sh -c 'x y'"), ["sh", "-c", "'x", "y'"]);
        assert_eq!(exec_words(r#"run "a b" c\ d"#), ["run", "a b", "c d"]);
        assert!(parse_session("x", "[Desktop Entry]\nName=X\n").is_none());
    }

    #[test]
    fn remembers_users_and_sessions() {
        let mut state = State::parse("last_user = ada\nsession.ada = crystal\nsession.-x = y\n");
        assert_eq!(state.session_of("ada"), Some("crystal"));
        assert_eq!(state.sessions.len(), 1);
        state.remember("bob", "hyprland");
        let again = State::parse(&state.render());
        assert_eq!(again, state);
        assert_eq!(again.last_user.as_deref(), Some("bob"));
    }

    #[test]
    fn lists_people() {
        let people = people(
            "root:x:0:0::/root:/bin/bash\nzoe:x:1001:1001:Zoë Ng:/home/zoe:/bin/zsh\n\
             ada:x:1000:1000::/home/ada:/bin/bash\nsvc:x:1002:1002::/:/usr/bin/nologin\n",
            "UID_MIN 1000\n",
        );
        let names: Vec<&str> = people.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["ada", "Zoë Ng"]);
    }
}
