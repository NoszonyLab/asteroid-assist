//! Where a Home Assistant is.

use std::fmt;

/// A scheme, a host and a port, and nothing else. Only https, but for tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub host: String,
    pub port: u16,
    #[cfg(test)]
    pub plain: bool,
}

impl Origin {
    /// What a user types or a network announces: `home.example`,
    /// `https://home.example:8443/`. Keyboards put capitals at the start and
    /// spaces around dots; neither means anything here.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let rest = match text.split_once("://") {
            Some((scheme, rest)) if scheme.trim().eq_ignore_ascii_case("https") => rest,
            Some(_) => return None,
            None => text,
        };
        let rest = rest.trim();
        Self::authority(rest.strip_suffix('/').unwrap_or(rest))
    }

    fn authority(text: &str) -> Option<Self> {
        let (host, port) = match text.rsplit_once(':') {
            Some((host, port)) => (host, port.trim().parse().ok().filter(|port| *port != 0)?),
            None => (text, 443),
        };
        let host = host.split('.').map(str::trim).collect::<Vec<_>>().join(".");
        let label = |label: &str| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        };
        (host.len() <= 253 && host.split('.').all(label)).then(|| Self {
            host: host.to_ascii_lowercase(),
            port,
            #[cfg(test)]
            plain: false,
        })
    }

    #[cfg(test)]
    pub fn plain(address: std::net::SocketAddr) -> Self {
        Self {
            host: address.ip().to_string(),
            port: address.port(),
            plain: true,
        }
    }

    pub fn secure(&self) -> bool {
        #[cfg(test)]
        if self.plain {
            return false;
        }
        true
    }

    /// `host` or `host:port`, as in a Host header and for people to read.
    pub fn name(&self) -> String {
        match self.port {
            443 if self.secure() => self.host.clone(),
            port => format!("{}:{port}", self.host),
        }
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{}://{}",
            if self.secure() { "https" } else { "http" },
            self.name()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_and_only_an_origin() {
        let name = |text: &str| Origin::parse(text).map(|origin| origin.to_string());
        assert_eq!(
            name("Home.Example").as_deref(),
            Some("https://home.example")
        );
        assert_eq!(
            name(" https://home.example/ ").as_deref(),
            Some("https://home.example")
        );
        assert_eq!(
            name("https://home.example:8443").as_deref(),
            Some("https://home.example:8443")
        );
        for typed in [
            "HTTPS://Home.Example",
            "Https://HOME.EXAMPLE/",
            "https:// home.example",
            "https ://home.example",
            "home. example",
            "Home .Example ",
            " home . example / ",
            "\thome.example\n",
            "home.example: 443",
        ] {
            assert_eq!(
                name(typed).as_deref(),
                Some("https://home.example"),
                "{typed:?}"
            );
        }
        for wrong in [
            "",
            "http://home.example",
            "https://user@home.example",
            "https://home.example/path",
            "https://home.example?x",
            "home.example:0",
            "home.example:99999",
            "home..example",
            "home. .example",
            "home example.org",
            "home.exa mple",
            "home.example/ path",
            "home.example:84 43",
            "h ttps://home.example",
            "home.example\r\nX: y",
            "https://",
            "ftp://home.example",
        ] {
            assert_eq!(name(wrong), None, "{wrong:?}");
        }
    }
}
