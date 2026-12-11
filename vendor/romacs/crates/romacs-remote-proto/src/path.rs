//! Pure remote file-name parser, formatter, and path expansion.
//!
//! Replaces GNU TRAMP's regexp/struct machinery with a single deterministic
//! parser covering:
//!   - `/method:user@host#port:/local/path`
//!   - `/host:/local/path` (default method `ssh`)
//!   - `/ssh:jump|ssh:target:/local/path` (multi-hop)
//!   - `/tailscale:host:/local/path` (direct Tailscale transport)
//!   - `/docker:container:/local/path`, `/podman:container:/local/path`
//!   - `/mock:host:/local/path` (in-process test transport)
//!   - `/:...` quoted local paths (never treated as remote).
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Method {
    Ssh,
    Tailscale,
    Docker,
    Podman,
    Mock,
    Custom(String),
}

impl Method {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ssh" | "sshx" | "scp" | "scpx" | "rsync" => Some(Self::Ssh),
            "tailscale" | "ts" => Some(Self::Tailscale),
            "docker" => Some(Self::Docker),
            "podman" => Some(Self::Podman),
            "mock" => Some(Self::Mock),
            _ => None,
        }
    }

    pub fn canonical_name(&self) -> &str {
        match self {
            Self::Ssh => "ssh",
            Self::Tailscale => "tailscale",
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Mock => "mock",
            Self::Custom(name) => name.as_str(),
        }
    }
}

/// One hop in a remote address (e.g. `ssh:user@host#2222`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Hop {
    pub method: Method,
    pub raw_method: String,
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

/// Parsed remote file name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RemotePath {
    pub hops: Vec<Hop>,
    pub localname: String,
}

impl RemotePath {
    pub fn target(&self) -> Option<&Hop> {
        self.hops.last()
    }

    pub fn prefix(&self) -> String {
        let mut out = String::from("/");
        for (i, hop) in self.hops.iter().enumerate() {
            if i > 0 {
                out.push('|');
            }
            format_hop_into(&mut out, hop);
        }
        out.push(':');
        out
    }

    pub fn format(&self) -> String {
        let mut out = self.prefix();
        out.push_str(&self.localname);
        out
    }

    #[must_use]
    pub fn with_localname(&self, localname: impl Into<String>) -> Self {
        Self { hops: self.hops.clone(), localname: localname.into() }
    }

    /// Stable connection identity key independent of `localname`.
    pub fn connection_key(&self) -> String {
        let mut out = String::new();
        for (i, hop) in self.hops.iter().enumerate() {
            if i > 0 {
                out.push('|');
            }
            out.push_str(hop.method.canonical_name());
            out.push(':');
            if let Some(user) = &hop.user {
                out.push_str(user);
                out.push('@');
            }
            out.push_str(&hop.host);
            if let Some(port) = hop.port {
                out.push('#');
                out.push_str(&port.to_string());
            }
        }
        out
    }
}

fn format_hop_into(out: &mut String, hop: &Hop) {
    out.push_str(&hop.raw_method);
    out.push(':');
    if let Some(user) = &hop.user {
        out.push_str(user);
        out.push('@');
    }
    if hop.host.contains(':') && !hop.host.starts_with('[') {
        out.push('[');
        out.push_str(&hop.host);
        out.push(']');
    } else {
        out.push_str(&hop.host);
    }
    if let Some(port) = hop.port {
        out.push('#');
        out.push_str(&port.to_string());
    }
}

/// Format a `RemotePath` back into its Emacs string form.
pub fn format_remote_path(path: &RemotePath) -> String {
    path.format()
}

fn find_prefix_end(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let mut in_brackets = false;
    let mut last_colon = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => in_brackets = true,
            b']' => in_brackets = false,
            b'/' if !in_brackets => break,
            b':' if !in_brackets => last_colon = Some(i),
            _ => {}
        }
        i += 1;
    }
    last_colon
}

fn parse_host_and_port(spec: &str) -> Option<(String, Option<u16>)> {
    if spec.is_empty() {
        return None;
    }
    if let Some(stripped) = spec.strip_prefix('[') {
        let close = stripped.find(']')?;
        let host = &stripped[..close];
        let after = &stripped[close + 1..];
        let port = if let Some(p) = after.strip_prefix('#') {
            Some(p.parse::<u16>().ok()?)
        } else if after.is_empty() {
            None
        } else {
            return None;
        };
        return (!host.is_empty()).then(|| (host.to_owned(), port));
    }
    if let Some((host, port_str)) = spec.rsplit_once('#') {
        if host.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        Some((host.to_owned(), Some(port)))
    } else {
        Some((spec.to_owned(), None))
    }
}

fn parse_hop(segment: &str, default_method: &str) -> Option<Hop> {
    if segment.is_empty() {
        return None;
    }
    let (raw_method, target) = match segment.find(':') {
        Some(idx) if !segment[..idx].contains('[') => {
            let m = &segment[..idx];
            if m.is_empty() || !m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return None;
            }
            (m, &segment[idx + 1..])
        }
        _ => (default_method, segment),
    };
    let method = Method::parse(raw_method)?;
    let (user, host_port) = match target.rsplit_once('@') {
        Some((u, hp)) if !u.is_empty() => (Some(u.to_owned()), hp),
        Some(_) => return None,
        None => (None, target),
    };
    let (host, port) = parse_host_and_port(host_port)?;
    Some(Hop { method, raw_method: raw_method.to_owned(), user, host, port })
}

/// Parse an Emacs remote file name, returning `None` for ordinary local paths
/// and `/:` quoted local paths.
pub fn parse_remote_path(input: &str) -> Option<RemotePath> {
    if !input.starts_with('/') || input.starts_with("/:") || input.starts_with("//") {
        return None;
    }
    let rest = &input[1..];
    let colon_idx = find_prefix_end(rest)?;
    let header = &rest[..colon_idx];
    if header.is_empty() {
        return None;
    }
    let localname = &rest[colon_idx + 1..];
    let mut hops = Vec::new();
    for seg in header.split('|') {
        hops.push(parse_hop(seg, "ssh")?);
    }
    if hops.is_empty() {
        return None;
    }
    Some(RemotePath { hops, localname: localname.to_owned() })
}

/// Normalize POSIX path segments (`.`, `..`, duplicate slashes) purely.
pub fn normalize_posix_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let trailing_slash = path.len() > 1 && path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if absolute || parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let mut out = if absolute { String::from("/") } else { String::new() };
    out.push_str(&parts.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    if out.is_empty() {
        if absolute { String::from("/") } else { String::from(".") }
    } else {
        out
    }
}

fn expand_tilde(local: &str, home: &str) -> String {
    if local == "~" {
        return home.to_owned();
    }
    if let Some(rest) = local.strip_prefix("~/") {
        let base = home.trim_end_matches('/');
        return format!("{base}/{rest}");
    }
    local.to_owned()
}

/// Pure `expand-file-name` for remote paths given an optional `default_dir` and
/// remote `home` directory.
pub fn expand_remote_file_name(name: &str, default_dir: Option<&str>, home: &str) -> Option<String> {
    if let Some(parsed) = parse_remote_path(name) {
        let local = if parsed.localname.is_empty() {
            home.to_owned()
        } else if parsed.localname.starts_with('~') {
            expand_tilde(&parsed.localname, home)
        } else if parsed.localname.starts_with('/') {
            parsed.localname.clone()
        } else {
            let base = home.trim_end_matches('/');
            format!("{base}/{}", parsed.localname)
        };
        return Some(parsed.with_localname(normalize_posix_path(&local)).format());
    }
    let base_remote = default_dir.and_then(parse_remote_path)?;
    if name.starts_with('/') {
        return Some(base_remote.with_localname(normalize_posix_path(name)).format());
    }
    if name.starts_with('~') {
        let expanded = expand_tilde(name, home);
        return Some(base_remote.with_localname(normalize_posix_path(&expanded)).format());
    }
    let base_local = if base_remote.localname.is_empty() {
        home.to_owned()
    } else if base_remote.localname.starts_with('~') {
        expand_tilde(&base_remote.localname, home)
    } else {
        base_remote.localname.clone()
    };
    let joined = if name.is_empty() {
        base_local
    } else if base_local.ends_with('/') {
        format!("{base_local}{name}")
    } else {
        format!("{base_local}/{name}")
    };
    Some(base_remote.with_localname(normalize_posix_path(&joined)).format())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_shorthand_remote_paths() {
        let p = parse_remote_path("/ssh:thanos@theodora#2222:/etc/hosts").expect("parse");
        assert_eq!(p.hops.len(), 1);
        assert_eq!(p.hops[0].method, Method::Ssh);
        assert_eq!(p.hops[0].user.as_deref(), Some("thanos"));
        assert_eq!(p.hops[0].host, "theodora");
        assert_eq!(p.hops[0].port, Some(2222));
        assert_eq!(p.localname, "/etc/hosts");
        assert_eq!(p.format(), "/ssh:thanos@theodora#2222:/etc/hosts");

        let short = parse_remote_path("/theodora:/tmp/a").expect("shorthand");
        assert_eq!(short.hops[0].method, Method::Ssh);
        assert_eq!(short.hops[0].host, "theodora");
        assert_eq!(short.localname, "/tmp/a");

        let ts = parse_remote_path("/tailscale:racknerd-9c0e9aa:~/code").expect("tailscale");
        assert_eq!(ts.hops[0].method, Method::Tailscale);
        assert_eq!(ts.localname, "~/code");
    }

    #[test]
    fn parses_multihop_and_ipv6_and_rejects_local() {
        let mh = parse_remote_path("/ssh:bastion|ssh:root@[::1]#22:/var/log").expect("multihop");
        assert_eq!(mh.hops.len(), 2);
        assert_eq!(mh.hops[0].host, "bastion");
        assert_eq!(mh.hops[1].host, "::1");
        assert_eq!(mh.hops[1].port, Some(22));
        assert_eq!(mh.localname, "/var/log");

        assert!(parse_remote_path("/etc/hosts").is_none());
        assert!(parse_remote_path("/:/ssh:notremote:/x").is_none());
        assert!(parse_remote_path("//double/slash").is_none());
    }

    #[test]
    fn expands_relative_tilde_and_dotdot() {
        assert_eq!(
            expand_remote_file_name("foo/../bar.rs", Some("/ssh:theodora:/home/thanos/proj/"), "/home/thanos").as_deref(),
            Some("/ssh:theodora:/home/thanos/proj/bar.rs")
        );
        assert_eq!(
            expand_remote_file_name("/ssh:theodora:~/notes", None, "/home/thanos").as_deref(),
            Some("/ssh:theodora:/home/thanos/notes")
        );
        assert_eq!(
            expand_remote_file_name("/etc/hosts", Some("/ssh:theodora:/tmp/"), "/home/thanos").as_deref(),
            Some("/ssh:theodora:/etc/hosts")
        );
    }
}
