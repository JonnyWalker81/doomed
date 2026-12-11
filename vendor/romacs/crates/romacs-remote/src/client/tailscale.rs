//! Tailscale peer discovery and `~/.ssh/config` host listing.
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const UNREACHABLE_TTL_SECS: u64 = 600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedEndpoint {
    pub addr: String,
    pub port: u16,
    pub token_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointState {
    Reachable(CachedEndpoint),
    Unreachable,
    Missing,
}

fn now_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn endpoint_cache_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME") {
        return Some(PathBuf::from(dir).join("romacs/remote-endpoints.json"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/romacs/remote-endpoints.json"))
}

pub fn load_endpoint_state(key: &str) -> EndpointState {
    let Some(path) = endpoint_cache_path() else { return EndpointState::Missing };
    let Ok(text) = fs::read_to_string(path) else { return EndpointState::Missing };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else { return EndpointState::Missing };
    let Some(entry) = root.get(key) else { return EndpointState::Missing };
    if let Some(until) = entry.get("unreachable_until").and_then(serde_json::Value::as_u64) {
        return if until > now_epoch_secs() { EndpointState::Unreachable } else { EndpointState::Missing };
    }
    let Some(addr) = entry.get("addr").and_then(serde_json::Value::as_str) else { return EndpointState::Missing };
    let Some(port) = entry.get("port").and_then(serde_json::Value::as_u64) else { return EndpointState::Missing };
    let Some(token) = entry.get("token").and_then(serde_json::Value::as_str) else { return EndpointState::Missing };
    EndpointState::Reachable(CachedEndpoint { addr: addr.to_owned(), port: port as u16, token_hex: token.to_owned() })
}

fn write_endpoint_entry(key: &str, value: serde_json::Value) {
    let Some(path) = endpoint_cache_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(parent);
    }
    let mut map = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&t).ok())
        .unwrap_or_default();
    map.insert(key.to_owned(), value);
    let tmp = path.with_extension("tmp");
    if let Ok(mut f) = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)
        && f.write_all(serde_json::Value::Object(map).to_string().as_bytes()).is_ok()
    {
        let _ = fs::rename(tmp, path);
    }
}

pub fn save_cached_endpoint(key: &str, ep: &CachedEndpoint) {
    write_endpoint_entry(key, serde_json::json!({ "addr": ep.addr, "port": ep.port, "token": ep.token_hex }));
}

pub fn mark_endpoint_unreachable(key: &str) {
    write_endpoint_entry(key, serde_json::json!({ "unreachable_until": now_epoch_secs() + UNREACHABLE_TTL_SECS }));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscalePeer {
    pub name: String,
    pub dns_name: String,
    pub ip: String,
    pub os: String,
    pub online: bool,
    pub relay: String,
}

/// Discover live and offline peers from `tailscale status --json`.
pub fn discover_tailscale_peers() -> Vec<TailscalePeer> {
    let Ok(out) = Command::new("tailscale").args(["status", "--json"]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Vec::new();
    };
    let Some(peers) = val.get("Peer").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for (_key, peer) in peers {
        let name = peer.get("HostName").and_then(|v| v.as_str()).unwrap_or("").to_owned();
        if name.is_empty() {
            continue;
        }
        let dns_name = peer
            .get("DNSName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim_end_matches('.')
            .to_owned();
        let ip = peer
            .get("TailscaleIPs")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let os = peer.get("OS").and_then(|v| v.as_str()).unwrap_or("").to_owned();
        let online = peer.get("Online").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let relay = peer.get("Relay").and_then(|v| v.as_str()).unwrap_or("").to_owned();
        list.push(TailscalePeer { name, dns_name, ip, os, online, relay });
    }
    list.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.name.cmp(&b.name)));
    list
}

/// Resolve a Tailscale peer's IPv4 address by short name or DNS name.
pub fn resolve_tailscale_ip(host: &str) -> Option<String> {
    let needle = host.trim_end_matches('.');
    discover_tailscale_peers()
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(needle) || p.dns_name.eq_ignore_ascii_case(needle) || p.ip == needle)
        .map(|p| p.ip)
}

/// Extract concrete `Host` aliases from `~/.ssh/config` (skipping wildcards).
pub fn discover_ssh_config_hosts() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else { return Vec::new() };
    let path = PathBuf::from(home).join(".ssh/config");
    let Ok(text) = fs::read_to_string(path) else { return Vec::new() };
    let mut hosts = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(kw) = parts.next() else { continue };
        if !kw.eq_ignore_ascii_case("host") {
            continue;
        }
        for alias in parts {
            if !alias.contains('*') && !alias.contains('?') && !alias.starts_with('!') {
                hosts.insert(alias.to_owned());
            }
        }
    }
    hosts.into_iter().collect()
}
