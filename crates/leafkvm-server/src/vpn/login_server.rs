// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Which coordination server Tailscale logs in to, and the command that does
//! it: Tailscale's own, or an alternative such as Headscale. Pure, so it is
//! built (and tested) without the `device` feature too.

use std::fmt;

/// Tailscale's own coordination server, the CLI's default.
pub const OFFICIAL: &str = "https://controlplane.tailscale.com";

/// A login server that is not an http(s) address.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidLoginServer;

impl fmt::Display for InvalidLoginServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a valid server address")
    }
}

/// An alternative login server as typed: trimmed, `https://` when no
/// scheme is given, no trailing slash.
pub fn parse(input: &str) -> Result<String, InvalidLoginServer> {
    let input = input.trim();
    if input.is_empty() {
        return Err(InvalidLoginServer);
    }
    let url = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or(InvalidLoginServer)?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || host.starts_with(':') || url.contains(char::is_whitespace) {
        return Err(InvalidLoginServer);
    }
    Ok(url.trim_end_matches('/').to_string())
}

/// Whether two login servers are the same; "" is the official one, and
/// login.tailscale.com is another name for it.
fn same(a: &str, b: &str) -> bool {
    let canonical = |url: &str| {
        let url = url.trim_end_matches('/').to_ascii_lowercase();
        match url.as_str() {
            "" | "https://login.tailscale.com" => OFFICIAL.to_string(),
            _ => url,
        }
    };
    canonical(a) == canonical(b)
}

/// The prefs' ControlURL when it is not the official server, else "".
pub fn custom(control_url: &str) -> &str {
    if same(control_url, "") {
        ""
    } else {
        control_url
    }
}

/// The settings a fresh profile is given, as they are now.
pub struct Carried {
    pub accept_routes: bool,
    pub accept_dns: bool,
}

/// The `tailscale` arguments that log in to `target` ("" for the official
/// server) from `current`, the server in the prefs.
///
/// The official server while it is the one in use stays a plain `up`, which
/// keeps every setting. Anything else takes `login`: `up` refuses while any
/// setting differs from its default (a custom server included) unless all of
/// them are repeated, whereas `login` starts from a fresh profile. That
/// resets Accept Routes and Accept DNS, so they are carried over.
pub fn login_args(target: &str, current: &str, carried: Option<Carried>) -> Vec<String> {
    if same(target, "") && same(current, "") {
        return vec!["up".into()];
    }
    let target = if target.is_empty() { OFFICIAL } else { target };
    let mut args = vec!["login".into(), format!("--login-server={target}")];
    if let Some(c) = carried {
        args.push(format!("--accept-routes={}", c.accept_routes));
        args.push(format!("--accept-dns={}", c.accept_dns));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_servers() {
        assert_eq!(parse("  "), Err(InvalidLoginServer));
        assert_eq!(
            parse(" hs.example.com/ "),
            Ok("https://hs.example.com".into())
        );
        assert_eq!(
            parse("http://10.0.0.2:8080"),
            Ok("http://10.0.0.2:8080".into())
        );
        assert_eq!(
            parse("https://hs.example.com/base/"),
            Ok("https://hs.example.com/base".into())
        );
        assert_eq!(parse("ftp://hs.example.com"), Err(InvalidLoginServer));
        assert_eq!(parse("https://"), Err(InvalidLoginServer));
        assert_eq!(parse("https://:443"), Err(InvalidLoginServer));
        assert_eq!(parse("hs.example .com"), Err(InvalidLoginServer));
    }

    #[test]
    fn official_names() {
        assert_eq!(custom(""), "");
        assert_eq!(custom("https://controlplane.tailscale.com"), "");
        assert_eq!(custom("https://login.tailscale.com/"), "");
        assert_eq!(custom("https://hs.example.com"), "https://hs.example.com");
    }

    #[test]
    fn official_keeps_up_others_log_in() {
        let carried = || {
            Some(Carried {
                accept_routes: true,
                accept_dns: false,
            })
        };
        assert_eq!(login_args("", "", carried()), ["up"]);
        assert_eq!(
            login_args("https://login.tailscale.com/", OFFICIAL, None),
            ["up"]
        );
        assert_eq!(
            login_args("https://hs.example.com", "https://hs.example.com", None),
            ["login", "--login-server=https://hs.example.com"]
        );
        assert_eq!(
            login_args("https://hs.example.com", "", carried()),
            [
                "login",
                "--login-server=https://hs.example.com",
                "--accept-routes=true",
                "--accept-dns=false"
            ]
        );
        assert_eq!(
            login_args("", "https://hs.example.com", None),
            ["login", "--login-server=https://controlplane.tailscale.com"]
        );
    }
}
