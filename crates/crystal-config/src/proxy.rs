//! The system proxy (Refract › Network › Proxy) as environment variables.
//!
//! Crystal has no proxy daemon: the shell hands these variables to every
//! app it starts and to D-Bus and systemd activation, so command-line
//! tools, browsers, and GLib apps follow them. GLib (and with it the
//! ProxyResolver portal) reads them through libproxy, which takes a PAC
//! file or WPAD from `PX_FORCE_CONFIG`.

/// How apps reach the network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProxyMode {
    /// Crystal leaves the environment alone.
    #[default]
    Off,
    /// Fixed proxies per protocol.
    Manual,
    /// A PAC file, or WPAD when no address is given.
    Automatic,
}

impl ProxyMode {
    pub const CHOICES: [(&'static str, &'static str); 3] =
        [("off", "Off"), ("manual", "Manual"), ("auto", "Automatic")];

    pub fn parse(text: &str) -> Self {
        match text {
            "manual" => Self::Manual,
            "auto" => Self::Automatic,
            _ => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Manual => "Manual",
            Self::Automatic => "Automatic",
        }
    }
}

/// Every variable Crystal manages, lower case first.
pub const PROXY_VARIABLES: [&str; 11] = [
    "http_proxy",
    "https_proxy",
    "ftp_proxy",
    "all_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "FTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "PX_FORCE_CONFIG",
];

/// Hosts reached directly unless the user lists others.
pub const DEFAULT_PROXY_IGNORE: &str = "localhost,127.0.0.0/8,::1";

/// `host:port`, or a URL, as a proxy URL with `scheme`.
fn proxy_url(text: &str, scheme: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    Some(if text.contains("://") {
        text.to_owned()
    } else {
        format!("{scheme}://{text}")
    })
}

impl crate::Config {
    pub fn proxy_mode(&self) -> ProxyMode {
        ProxyMode::parse(self.preference("proxy", "off"))
    }

    /// Each managed variable and its value; `None` unsets it. Empty when
    /// the proxy is off, so a proxy set some other way (a shell profile)
    /// keeps working.
    pub fn proxy_environment(&self) -> Vec<(&'static str, Option<String>)> {
        let mut values: Vec<(&'static str, Option<String>)> =
            PROXY_VARIABLES.iter().map(|name| (*name, None)).collect();
        let mut set = |names: [&'static str; 2], value: Option<String>| {
            for (name, slot) in &mut values {
                if names.contains(name) {
                    *slot = value.clone();
                }
            }
        };
        match self.proxy_mode() {
            ProxyMode::Off => return Vec::new(),
            ProxyMode::Manual => {
                let http = proxy_url(self.preference("proxy_http", ""), "http");
                let https = proxy_url(self.preference("proxy_https", ""), "http").or(http.clone());
                set(["http_proxy", "HTTP_PROXY"], http.clone());
                set(["https_proxy", "HTTPS_PROXY"], https);
                set(["ftp_proxy", "FTP_PROXY"], http);
                set(
                    ["all_proxy", "ALL_PROXY"],
                    proxy_url(self.preference("proxy_socks", ""), "socks5h"),
                );
                let ignore: Vec<&str> = self
                    .preference("proxy_ignore", DEFAULT_PROXY_IGNORE)
                    .split([',', ' '])
                    .map(str::trim)
                    .filter(|host| !host.is_empty())
                    .collect();
                set(
                    ["no_proxy", "NO_PROXY"],
                    (!ignore.is_empty()).then(|| ignore.join(",")),
                );
            }
            ProxyMode::Automatic => {
                let pac = self.preference("proxy_pac", "").trim();
                let config = if pac.is_empty() {
                    "wpad://".to_owned()
                } else {
                    format!("pac+{pac}")
                };
                set(["PX_FORCE_CONFIG", "PX_FORCE_CONFIG"], Some(config));
            }
        }
        values
    }
}

#[cfg(test)]
mod tests {
    use crate::Config;

    fn config(entries: &[(&str, &str)]) -> Config {
        let mut config = Config::default();
        for (key, value) in entries {
            config.preferences.insert((*key).into(), (*value).into());
        }
        config
    }

    fn value<'a>(env: &'a [(&str, Option<String>)], name: &str) -> Option<&'a str> {
        env.iter()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.as_deref())
    }

    #[test]
    fn off_leaves_the_environment_alone() {
        assert!(
            config(&[("proxy_http", "proxy:3128")])
                .proxy_environment()
                .is_empty()
        );
    }

    #[test]
    fn manual_sets_each_protocol() {
        let env = config(&[
            ("proxy", "manual"),
            ("proxy_http", "proxy.example.org:3128"),
            ("proxy_socks", "127.0.0.1:1080"),
            ("proxy_ignore", "localhost, .corp"),
        ])
        .proxy_environment();
        assert_eq!(
            value(&env, "http_proxy"),
            Some("http://proxy.example.org:3128")
        );
        assert_eq!(
            value(&env, "HTTPS_PROXY"),
            Some("http://proxy.example.org:3128")
        );
        assert_eq!(value(&env, "all_proxy"), Some("socks5h://127.0.0.1:1080"));
        assert_eq!(value(&env, "no_proxy"), Some("localhost,.corp"));
        assert_eq!(value(&env, "PX_FORCE_CONFIG"), None);
        assert_eq!(env.len(), super::PROXY_VARIABLES.len());
    }

    #[test]
    fn automatic_uses_a_pac_file_or_wpad() {
        let env = config(&[
            ("proxy", "auto"),
            ("proxy_pac", "http://wpad.corp/proxy.pac"),
        ])
        .proxy_environment();
        assert_eq!(
            value(&env, "PX_FORCE_CONFIG"),
            Some("pac+http://wpad.corp/proxy.pac")
        );
        assert_eq!(value(&env, "http_proxy"), None);
        let env = config(&[("proxy", "auto")]).proxy_environment();
        assert_eq!(value(&env, "PX_FORCE_CONFIG"), Some("wpad://"));
    }
}
