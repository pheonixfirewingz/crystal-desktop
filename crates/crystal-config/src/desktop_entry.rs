//! The freedesktop key-file formats Crystal reads: desktop entries
//! (applications, autostart files, Wayland sessions), their `Exec` command
//! lines, and `mimeapps.list`.
//!
//! This is the only desktop-entry parser and the only `Exec` tokenizer, so
//! a `.desktop` file launches the same way from Start, autostart, the
//! compositor's terminal and browser keys, and the login screen. It follows
//! the Desktop Entry Specification 1.5:
//!
//! - values of string type are unescaped (`\s`, `\n`, `\t`, `\r`, `\\`);
//! - `Exec` arguments are split on unquoted blanks. Inside double quotes a
//!   backslash escapes only `"`, `` ` ``, `$` and `\`. Like GLib, single
//!   quotes (taken literally) and a backslash outside quotes are accepted
//!   too, since real desktop files use them;
//! - field codes expand as the spec says: `%f` and `%u` to one target,
//!   `%F` and `%U` (as a whole argument) to every target, `%i` to
//!   `--icon <Icon>`, `%c` to the name, `%k` to the file's location, and
//!   `%%` to `%`. The deprecated `%d %D %n %N %v %m` and unknown codes
//!   expand to nothing, as in GLib.

/// Bytes read from one desktop file or `mimeapps.list`; larger files are
/// skipped by the callers that read them.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Items kept from one list value (`Categories`, `MimeType`, …).
const MAX_LIST_ITEMS: usize = 256;
/// Arguments kept from one `Exec` line.
const MAX_EXEC_ARGS: usize = 256;

/// The keys of every `[group]` group in a key file, in order, with key
/// and value trimmed. Comments and blank lines are skipped. Localised keys
/// (`Name[de]`) keep their suffix, so they never match a plain key.
pub fn group<'a>(text: &'a str, group: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
    let mut inside = false;
    text.lines().filter_map(move |line| {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[') {
            inside = name.strip_suffix(']') == Some(group);
            return None;
        }
        if !inside || line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        Some((key.trim(), value.trim()))
    })
}

/// The value of a string key with its escapes (`\s \n \t \r \\`) undone.
/// Other backslashes are kept, so `Exec` quoting survives this pass.
pub fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// `value` escaped for a string key: the inverse of [`unescape`].
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

/// The items of a `;`-separated list value, unescaped, empty items
/// dropped, at most 256.
pub fn list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut item = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.clone().next() == Some(';') => {
                chars.next();
                item.push(';');
            }
            ';' => {
                let done = std::mem::take(&mut item);
                if !done.trim().is_empty() && items.len() < MAX_LIST_ITEMS {
                    items.push(unescape(done.trim()));
                }
            }
            _ => item.push(c),
        }
    }
    if !item.trim().is_empty() && items.len() < MAX_LIST_ITEMS {
        items.push(unescape(item.trim()));
    }
    items
}

/// A boolean value: `true` (any case) is true, anything else false.
pub fn boolean(value: &str) -> bool {
    value.eq_ignore_ascii_case("true")
}

/// The `[Desktop Entry]` group of a desktop file: the keys Crystal reads.
/// String values are unescaped; empty ones are `None`. When a key repeats
/// (which the spec forbids) the first one wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopEntry {
    /// `Type`: `Application`, `Link`, or `Directory`.
    pub kind: Option<String>,
    pub name: Option<String>,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    /// `Exec`, unescaped as a string; split it with [`Exec::parse`].
    pub exec: Option<String>,
    pub try_exec: Option<String>,
    pub icon: Option<String>,
    /// `Path`: the working directory.
    pub path: Option<String>,
    pub terminal: bool,
    pub no_display: bool,
    pub hidden: bool,
    /// `X-GNOME-Autostart-enabled`, true unless it says `false`.
    pub autostart_enabled: bool,
    pub categories: Vec<String>,
    pub mime_types: Vec<String>,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    /// `DesktopNames` (Wayland session files).
    pub desktop_names: Vec<String>,
}

impl DesktopEntry {
    /// Reads the `[Desktop Entry]` group of `text`, or `None` if it has
    /// none.
    pub fn parse(text: &str) -> Option<Self> {
        let mut entry = Self {
            autostart_enabled: true,
            ..Self::default()
        };
        let mut found = false;
        let mut seen: Vec<&str> = Vec::new();
        for line in text.lines() {
            if line.trim() == "[Desktop Entry]" {
                found = true;
                break;
            }
        }
        if !found {
            return None;
        }
        for (key, value) in group(text, "Desktop Entry") {
            if seen.contains(&key) {
                continue;
            }
            let string = || Some(unescape(value)).filter(|v| !v.is_empty());
            match key {
                "Type" => entry.kind = string(),
                "Name" => entry.name = string(),
                "GenericName" => entry.generic_name = string(),
                "Comment" => entry.comment = string(),
                "Exec" => entry.exec = string(),
                "TryExec" => entry.try_exec = string(),
                "Icon" => entry.icon = string(),
                "Path" => entry.path = string(),
                "Terminal" => entry.terminal = boolean(value),
                "NoDisplay" => entry.no_display = boolean(value),
                "Hidden" => entry.hidden = boolean(value),
                "X-GNOME-Autostart-enabled" => {
                    entry.autostart_enabled = !value.eq_ignore_ascii_case("false");
                }
                "Categories" => entry.categories = list(value),
                "MimeType" => entry.mime_types = list(value),
                "OnlyShowIn" => entry.only_show_in = list(value),
                "NotShowIn" => entry.not_show_in = list(value),
                "DesktopNames" => entry.desktop_names = list(value),
                _ => continue,
            }
            if seen.len() < 32 {
                seen.push(key);
            }
        }
        Some(entry)
    }

    /// Whether this is an application entry (a missing `Type` counts, as
    /// autostart files often omit it).
    pub fn is_application(&self) -> bool {
        self.kind
            .as_deref()
            .is_none_or(|kind| kind == "Application")
    }

    /// Whether menus should hide it (`NoDisplay` or `Hidden`).
    pub fn is_hidden(&self) -> bool {
        self.no_display || self.hidden
    }

    /// Whether `desktop` may show it, by `OnlyShowIn` and `NotShowIn`.
    pub fn shows_in(&self, desktop: &str) -> bool {
        let named = |list: &[String]| list.iter().any(|d| d.eq_ignore_ascii_case(desktop));
        (self.only_show_in.is_empty() || named(&self.only_show_in)) && !named(&self.not_show_in)
    }

    /// The `Exec` line split into arguments, with no targets: field codes
    /// that take files or URLs vanish, `%i` and `%c` use this entry's icon
    /// and name. `None` if there is no `Exec`, it does not parse, or it
    /// leaves no program.
    pub fn command(&self) -> Option<Vec<String>> {
        let exec = Exec::parse(self.exec.as_deref()?).ok()?;
        let argv = exec.expand(&Expansion {
            icon: self.icon.as_deref(),
            name: self.name.as_deref(),
            ..Expansion::default()
        });
        (!argv.is_empty()).then_some(argv)
    }
}

/// Why an `Exec` line did not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecError {
    /// A quote was never closed.
    UnclosedQuote,
    /// The line ends in a lone backslash.
    TrailingBackslash,
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnclosedQuote => "unclosed quote in Exec",
            Self::TrailingBackslash => "Exec ends in a backslash",
        })
    }
}

impl std::error::Error for ExecError {}

/// A field code in an `Exec` argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldCode {
    /// `%f`: one local file.
    File,
    /// `%F`: every local file.
    Files,
    /// `%u`: one URL.
    Url,
    /// `%U`: every URL.
    Urls,
    /// `%i`: `--icon <Icon>`.
    Icon,
    /// `%c`: the entry's name.
    Name,
    /// `%k`: where the desktop file is.
    Location,
    /// A deprecated or unknown code: expands to nothing.
    Dropped,
}

impl FieldCode {
    fn from_char(c: char) -> Self {
        match c {
            'f' => Self::File,
            'F' => Self::Files,
            'u' => Self::Url,
            'U' => Self::Urls,
            'i' => Self::Icon,
            'c' => Self::Name,
            'k' => Self::Location,
            _ => Self::Dropped,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Text(String),
    Code(FieldCode),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Word {
    pieces: Vec<Piece>,
    /// Had quotes, so it stays even when it expands to nothing (`""`).
    quoted: bool,
}

impl Word {
    fn push(&mut self, c: char) {
        if let Some(Piece::Text(text)) = self.pieces.last_mut() {
            text.push(c);
        } else {
            self.pieces.push(Piece::Text(c.to_string()));
        }
    }

    fn is_empty(&self) -> bool {
        self.pieces.is_empty() && !self.quoted
    }

    /// The code when the word is that code alone.
    fn only_code(&self) -> Option<FieldCode> {
        match self.pieces.as_slice() {
            [Piece::Code(code)] if !self.quoted => Some(*code),
            _ => None,
        }
    }
}

/// What field codes expand to.
#[derive(Clone, Copy, Debug, Default)]
pub struct Expansion<'a> {
    /// Files or URLs to open, for `%f %F %u %U`.
    pub targets: &'a [&'a str],
    /// `Icon`, for `%i`.
    pub icon: Option<&'a str>,
    /// The (translated) `Name`, for `%c`.
    pub name: Option<&'a str>,
    /// The desktop file's path or URI, for `%k`.
    pub location: Option<&'a str>,
}

/// A tokenized `Exec` line, field codes kept until [`Exec::expand`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exec {
    words: Vec<Word>,
}

impl Exec {
    /// Splits an `Exec` value (already unescaped as a string, as
    /// [`DesktopEntry::exec`] is) into arguments.
    pub fn parse(exec: &str) -> Result<Self, ExecError> {
        #[derive(PartialEq)]
        enum Quote {
            None,
            Double,
            Single,
        }
        let mut words = Vec::new();
        let mut word = Word::default();
        let mut quote = Quote::None;
        let mut chars = exec.chars().peekable();
        while let Some(c) = chars.next() {
            // Field codes are read in and out of quotes, as GLib does.
            if c == '%' {
                match chars.next() {
                    Some('%') | None => word.push('%'),
                    Some(code) => word.pieces.push(Piece::Code(FieldCode::from_char(code))),
                }
                continue;
            }
            match quote {
                Quote::Single if c == '\'' => quote = Quote::None,
                Quote::Single => word.push(c),
                Quote::Double if c == '"' => quote = Quote::None,
                Quote::Double if c == '\\' => match chars.peek() {
                    Some(&next @ ('"' | '`' | '$' | '\\')) => {
                        chars.next();
                        word.push(next);
                    }
                    Some(_) => word.push('\\'),
                    None => return Err(ExecError::UnclosedQuote),
                },
                Quote::None if c == '\\' => match chars.next() {
                    Some(next) => word.push(next),
                    None => return Err(ExecError::TrailingBackslash),
                },
                Quote::None if c == '"' => {
                    quote = Quote::Double;
                    word.quoted = true;
                }
                Quote::None if c == '\'' => {
                    quote = Quote::Single;
                    word.quoted = true;
                }
                Quote::None if matches!(c, ' ' | '\t' | '\n') => {
                    if !word.is_empty() && words.len() < MAX_EXEC_ARGS {
                        words.push(std::mem::take(&mut word));
                    }
                    word = Word::default();
                }
                _ => word.push(c),
            }
        }
        if quote != Quote::None {
            return Err(ExecError::UnclosedQuote);
        }
        if !word.is_empty() && words.len() < MAX_EXEC_ARGS {
            words.push(word);
        }
        Ok(Self { words })
    }

    /// Whether the command takes files or URLs, and how many: `None` when
    /// it has no `%f %F %u %U`, `Some(true)` when it takes a list.
    pub fn takes_targets(&self) -> Option<bool> {
        let mut found = None;
        for piece in self.words.iter().flat_map(|word| &word.pieces) {
            match piece {
                Piece::Code(FieldCode::Files | FieldCode::Urls) => return Some(true),
                Piece::Code(FieldCode::File | FieldCode::Url) => found = Some(false),
                _ => {}
            }
        }
        found
    }

    /// The argument vector with field codes expanded. An unquoted argument
    /// that expands to nothing is dropped.
    pub fn expand(&self, with: &Expansion<'_>) -> Vec<String> {
        let mut argv = Vec::with_capacity(self.words.len());
        for word in &self.words {
            match word.only_code() {
                Some(FieldCode::Files | FieldCode::Urls) => {
                    argv.extend(with.targets.iter().map(|&target| target.to_owned()));
                    continue;
                }
                Some(FieldCode::Icon) => {
                    if let Some(icon) = with.icon.filter(|icon| !icon.is_empty()) {
                        argv.push("--icon".to_owned());
                        argv.push(icon.to_owned());
                    }
                    continue;
                }
                _ => {}
            }
            let mut arg = String::new();
            for piece in &word.pieces {
                match piece {
                    Piece::Text(text) => arg.push_str(text),
                    Piece::Code(code) => arg.push_str(match code {
                        // Inside a longer argument a list takes its first
                        // item, as a single code does.
                        FieldCode::File | FieldCode::Files | FieldCode::Url | FieldCode::Urls => {
                            with.targets.first().copied().unwrap_or("")
                        }
                        FieldCode::Icon => with.icon.unwrap_or(""),
                        FieldCode::Name => with.name.unwrap_or(""),
                        FieldCode::Location => with.location.unwrap_or(""),
                        FieldCode::Dropped => "",
                    }),
                }
            }
            if word.quoted || !arg.is_empty() {
                argv.push(arg);
            }
        }
        argv
    }
}

/// Writes `argv` as an `Exec` value: each argument quoted when it needs
/// it, `%` doubled, and the whole escaped as a string, so
/// [`DesktopEntry::parse`] and [`Exec::parse`] give `argv` back.
pub fn exec_line(argv: &[String]) -> String {
    let words: Vec<String> = argv
        .iter()
        .map(|arg| {
            let arg = arg.replace('%', "%%");
            let reserved = |c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\''
                            | '\\'
                            | '>'
                            | '<'
                            | '~'
                            | '|'
                            | '&'
                            | ';'
                            | '$'
                            | '*'
                            | '?'
                            | '#'
                            | '('
                            | ')'
                            | '`'
                    )
            };
            if !arg.is_empty() && !arg.contains(reserved) {
                return arg;
            }
            let mut quoted = String::with_capacity(arg.len() + 2);
            quoted.push('"');
            for c in arg.chars() {
                if matches!(c, '"' | '`' | '$' | '\\') {
                    quoted.push('\\');
                }
                quoted.push(c);
            }
            quoted.push('"');
            quoted
        })
        .collect();
    escape(&words.join(" "))
}

// ── mimeapps.list ───────────────────────────────────────────────────────

/// The default app for `mime` in a `mimeapps.list`: the first desktop ID
/// listed for it under `[Default Applications]`.
pub fn default_app(text: &str, mime: &str) -> Option<String> {
    group(text, "Default Applications")
        .find(|&(key, _)| key == mime)
        .and_then(|(_, value)| list(value).into_iter().next())
}

/// The default web browser in a `mimeapps.list`: the `https` handler, else
/// the `http` one, else the `text/html` one.
pub fn default_browser(text: &str) -> Option<String> {
    [
        "x-scheme-handler/https",
        "x-scheme-handler/http",
        "text/html",
    ]
    .into_iter()
    .find_map(|mime| default_app(text, mime))
}

/// `text` (a `mimeapps.list`) with `app` as the default for each of
/// `mime_types`, keeping every other line.
pub fn set_default_apps(text: &str, mime_types: &[&str], app: &str) -> String {
    let lines: Vec<String> = mime_types
        .iter()
        .map(|mime| format!("{mime}={app};"))
        .collect();
    set_keys(text, "Default Applications", mime_types, &lines)
}

/// `text` with the `keys` of `[group]` removed and `lines` added at the
/// group's end (after its last non-blank line). The group is added at the
/// end of the file if missing. Every other line is kept.
pub fn set_keys(text: &str, group: &str, keys: &[&str], lines: &[String]) -> String {
    let header = format!("[{group}]");
    let mut out: Vec<String> = Vec::new();
    let mut inside = false;
    let mut found = false;
    // Where the open group's last non-blank line is in `out`.
    let mut end = 0;
    let mut insert_at = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if inside {
                insert_at = Some(end);
            }
            inside = trimmed == header;
            if inside && !found {
                found = true;
                end = out.len() + 1;
            } else {
                inside = false;
            }
            out.push(line.to_owned());
            continue;
        }
        if inside {
            if let Some((key, _)) = trimmed.split_once('=')
                && keys.contains(&key.trim())
            {
                continue;
            }
            out.push(line.to_owned());
            if !trimmed.is_empty() {
                end = out.len();
            }
            continue;
        }
        out.push(line.to_owned());
    }
    if inside {
        insert_at = Some(end);
    }
    match insert_at {
        Some(at) => {
            out.splice(at..at, lines.iter().cloned());
        }
        None => {
            if out.last().is_some_and(|line| !line.trim().is_empty()) {
                out.push(String::new());
            }
            out.push(header);
            out.extend(lines.iter().cloned());
        }
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(exec: &str) -> Vec<String> {
        Exec::parse(exec).unwrap().expand(&Expansion::default())
    }

    fn expand(exec: &str, with: &Expansion<'_>) -> Vec<String> {
        Exec::parse(exec).unwrap().expand(with)
    }

    #[test]
    fn splits_on_unquoted_blanks() {
        assert_eq!(split("app"), ["app"]);
        assert_eq!(split("  app   -a\t-b \n c  "), ["app", "-a", "-b", "c"]);
        assert!(split("").is_empty());
        assert!(split("   ").is_empty());
    }

    #[test]
    fn double_quotes_group_and_escape_only_four_characters() {
        assert_eq!(
            split(r#""/opt/My App/run" "a b""#),
            ["/opt/My App/run", "a b"]
        );
        assert_eq!(split(r#"x "say \"hi\"""#), ["x", r#"say "hi""#]);
        assert_eq!(split(r#"x "\$HOME \`id\` \\""#), ["x", r"$HOME `id` \"]);
        // Any other backslash inside double quotes is literal.
        assert_eq!(split(r#"x "a\nb\q""#), ["x", r"a\nb\q"]);
        // Quotes join with the text around them into one argument.
        assert_eq!(split(r#"x pre"mid dle"post"#), ["x", "premid dlepost"]);
        // An empty quoted argument is kept.
        assert_eq!(split(r#"x "" y"#), ["x", "", "y"]);
    }

    #[test]
    fn single_quotes_and_bare_backslashes_are_tolerated() {
        assert_eq!(split("sh -c 'x y'"), ["sh", "-c", "x y"]);
        assert_eq!(split(r"sh -c 'a\b'"), ["sh", "-c", r"a\b"]);
        assert_eq!(split(r#"run c\ d e\"f"#), ["run", "c d", "e\"f"]);
        assert_eq!(split(r#"x '"' "'""#), ["x", "\"", "'"]);
        assert_eq!(split("x ''"), ["x", ""]);
    }

    #[test]
    fn malformed_lines_are_errors() {
        assert_eq!(Exec::parse(r#"x "open"#), Err(ExecError::UnclosedQuote));
        assert_eq!(Exec::parse("x 'open"), Err(ExecError::UnclosedQuote));
        assert_eq!(Exec::parse(r#"x "\"#), Err(ExecError::UnclosedQuote));
        assert_eq!(Exec::parse(r"x \"), Err(ExecError::TrailingBackslash));
    }

    #[test]
    fn file_and_url_codes_take_targets() {
        let one = Expansion {
            targets: &["/tmp/a b.txt"],
            ..Expansion::default()
        };
        let two = Expansion {
            targets: &["/tmp/a", "/tmp/b"],
            ..Expansion::default()
        };
        for code in ["%f", "%u"] {
            let exec = format!("edit {code}");
            assert_eq!(expand(&exec, &one), ["edit", "/tmp/a b.txt"]);
            assert_eq!(expand(&exec, &two), ["edit", "/tmp/a"]);
            assert_eq!(split(&exec), ["edit"]);
        }
        for code in ["%F", "%U"] {
            let exec = format!("edit --new {code} --end");
            assert_eq!(
                expand(&exec, &two),
                ["edit", "--new", "/tmp/a", "/tmp/b", "--end"]
            );
            assert_eq!(split(&exec), ["edit", "--new", "--end"]);
        }
        // Inside a longer argument, every target code takes the first one.
        assert_eq!(expand("b --url=%u", &two), ["b", "--url=/tmp/a"]);
        assert_eq!(expand("b --all=%U", &two), ["b", "--all=/tmp/a"]);
        assert_eq!(split("b --url=%u"), ["b", "--url="]);
        // In quotes, as GLib does.
        assert_eq!(
            expand(r#"sh -c "cat %f""#, &one),
            ["sh", "-c", "cat /tmp/a b.txt"]
        );
        assert_eq!(
            expand("sh -c 'cat %f'", &one),
            ["sh", "-c", "cat /tmp/a b.txt"]
        );
    }

    #[test]
    fn icon_name_and_location_codes_expand() {
        let with = Expansion {
            icon: Some("org.example.App"),
            name: Some("Example App"),
            location: Some("/usr/share/applications/org.example.App.desktop"),
            ..Expansion::default()
        };
        assert_eq!(
            expand("app %i --class=%c %k", &with),
            [
                "app",
                "--icon",
                "org.example.App",
                "--class=Example App",
                "/usr/share/applications/org.example.App.desktop"
            ]
        );
        assert_eq!(expand("app %c", &with), ["app", "Example App"]);
        // With nothing to give, they vanish.
        assert_eq!(split("app %i %c %k"), ["app"]);
        assert_eq!(split("app --name=%c"), ["app", "--name="]);
    }

    #[test]
    fn percent_percent_is_a_literal_and_other_codes_vanish() {
        assert_eq!(split("printf 100%%"), ["printf", "100%"]);
        assert_eq!(split("x %%f"), ["x", "%f"]);
        assert_eq!(split(r#"x "50%%""#), ["x", "50%"]);
        assert_eq!(split("x %"), ["x", "%"]);
        assert_eq!(split("x %d %D %n %N %v %m %z"), ["x"]);
        assert_eq!(split("x a%zb"), ["x", "ab"]);
    }

    #[test]
    fn reports_what_targets_it_takes() {
        assert_eq!(Exec::parse("x").unwrap().takes_targets(), None);
        assert_eq!(Exec::parse("x %f").unwrap().takes_targets(), Some(false));
        assert_eq!(Exec::parse("x %u").unwrap().takes_targets(), Some(false));
        assert_eq!(Exec::parse("x %U").unwrap().takes_targets(), Some(true));
        assert_eq!(Exec::parse("x %%F").unwrap().takes_targets(), None);
    }

    #[test]
    fn exec_lines_round_trip() {
        let cases: &[&[&str]] = &[
            &["/usr/bin/app"],
            &["sh", "-c", "echo \"$HOME\" `id` \\ 100%"],
            &["app", "a b", "", "tab\there", "new\nline", "it's"],
        ];
        for &argv in cases {
            let argv: Vec<String> = argv.iter().map(|&a| a.to_owned()).collect();
            let text = format!("[Desktop Entry]\nExec={}\n", exec_line(&argv));
            assert_eq!(text.lines().count(), 2, "{text}");
            let entry = DesktopEntry::parse(&text).unwrap();
            assert_eq!(entry.command().unwrap(), argv);
        }
    }

    #[test]
    fn exec_values_are_unescaped_before_splitting() {
        let entry =
            DesktopEntry::parse("[Desktop Entry]\nExec=sh -c \"echo \\\\\"hi\\\\\"\"\n").unwrap();
        assert_eq!(entry.command().unwrap(), ["sh", "-c", "echo \"hi\""]);
        // `\s` is a space by the time the line is split, so it separates.
        let entry = DesktopEntry::parse("[Desktop Entry]\nExec=a\\sb c\n").unwrap();
        assert_eq!(entry.command().unwrap(), ["a", "b", "c"]);
        // A file's `\\ ` is one backslash, which then escapes the space.
        let entry = DesktopEntry::parse("[Desktop Entry]\nExec=a\\\\ b c\n").unwrap();
        assert_eq!(entry.command().unwrap(), ["a b", "c"]);
    }

    #[test]
    fn parses_the_desktop_entry_group() {
        let entry = DesktopEntry::parse(
            "# comment\n[Desktop Entry]\nType=Application\nName=Image Viewer\n\
             Name[de]=Bildbetrachter\nName=Second\nGenericName=\nComment=Views\\simages\n\
             Exec=view %U\nIcon=viewer\nTerminal=true\nCategories=Graphics;Viewer;\n\
             MimeType=image/png;image/jpeg;\nOnlyShowIn=GNOME;Crystal;\n\
             X-GNOME-Autostart-enabled=false\n\
             [Desktop Action new]\nName=New\nExec=other\n",
        )
        .unwrap();
        assert_eq!(entry.name.as_deref(), Some("Image Viewer"));
        assert_eq!(entry.generic_name, None);
        assert_eq!(entry.comment.as_deref(), Some("Views images"));
        assert_eq!(entry.command().unwrap(), ["view"]);
        assert_eq!(entry.categories, ["Graphics", "Viewer"]);
        assert_eq!(entry.mime_types, ["image/png", "image/jpeg"]);
        assert!(entry.terminal && entry.is_application() && !entry.is_hidden());
        assert!(!entry.autostart_enabled);
        assert!(entry.shows_in("crystal") && !entry.shows_in("KDE"));
        assert!(DesktopEntry::parse("[Other]\nName=X\n").is_none());
        assert!(
            DesktopEntry::parse("[Desktop Entry]\nExec=\n")
                .unwrap()
                .command()
                .is_none()
        );
        assert!(
            DesktopEntry::parse("[Desktop Entry]\nExec=\"x\n")
                .unwrap()
                .command()
                .is_none()
        );
    }

    #[test]
    fn lists_split_on_unescaped_semicolons() {
        assert_eq!(list("a;b\\;c;;d"), ["a", "b;c", "d"]);
        assert!(list(";;").is_empty());
        assert_eq!(list(&"x;".repeat(1000)).len(), MAX_LIST_ITEMS);
    }

    #[test]
    fn reads_other_groups() {
        let text =
            "[Flatpak Ref]\nName = org.example.App\nIcon=https://x/icon.png\n[Other]\nName=no\n";
        let keys: Vec<_> = group(text, "Flatpak Ref").collect();
        assert_eq!(
            keys,
            [("Name", "org.example.App"), ("Icon", "https://x/icon.png")]
        );
    }

    #[test]
    fn reads_default_apps_from_mimeapps() {
        let text = "[Added Associations]\nx-scheme-handler/https=other.desktop;\n\
            [Default Applications]\nx-scheme-handler/http=chromium.desktop;\n\
            x-scheme-handler/https=firefox.desktop;chromium.desktop;\n";
        assert_eq!(
            default_app(text, "x-scheme-handler/https").as_deref(),
            Some("firefox.desktop")
        );
        assert_eq!(default_browser(text).as_deref(), Some("firefox.desktop"));
        assert_eq!(
            default_browser("[Default Applications]\ntext/html=a.desktop;\n").as_deref(),
            Some("a.desktop")
        );
        assert_eq!(default_app(text, "image/png"), None);
    }

    #[test]
    fn edits_mimeapps_lists_in_place() {
        let text = "[Added Associations]\nimage/png=gimp.desktop;\n\n\
            [Default Applications]\ntext/html=firefox.desktop;\nimage/png=old.desktop;\n";
        let updated = set_default_apps(text, &["image/png", "image/jpeg"], "loupe.desktop");
        assert_eq!(
            updated,
            "[Added Associations]\nimage/png=gimp.desktop;\n\n\
             [Default Applications]\ntext/html=firefox.desktop;\n\
             image/png=loupe.desktop;\nimage/jpeg=loupe.desktop;\n"
        );
        assert_eq!(
            set_default_apps("", &["application/pdf"], "papers.desktop"),
            "[Default Applications]\napplication/pdf=papers.desktop;\n"
        );
        assert_eq!(
            set_default_apps(
                "[Default Applications]\na=b;\n\n[Other]\nx=y\n",
                &["c"],
                "d.desktop"
            ),
            "[Default Applications]\na=b;\nc=d.desktop;\n\n[Other]\nx=y\n"
        );
        assert_eq!(
            set_default_apps("[Other]\nx=y\n", &["c"], "d.desktop"),
            "[Other]\nx=y\n\n[Default Applications]\nc=d.desktop;\n"
        );
    }
}
