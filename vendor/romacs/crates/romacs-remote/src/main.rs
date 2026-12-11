//! `romacs-remote`: native multiplexed remote agent for Romacs.
//!
//! Subcommands:
//!   - `romacs-remote stdio` — speak `RMTR` framed binary RPC over stdin/stdout.
//!   - `romacs-remote daemon [--socket PATH]` — persistent Unix socket daemon.
//!   - `romacs-remote attach [--socket PATH]` — attach stdin/stdout to daemon.
//!   - `romacs-remote serve-tailscale [--bind IP] [--port PORT]` — direct
//!     WireGuard-encrypted Tailscale TCP listener with ephemeral token auth.
//!   - `romacs-remote pty-bridge REMOTE [--name NAME | --id ID]
//!     [--shell PROGRAM] [-- FALLBACK...]` — run in a local terminal: open or
//!     reattach the remote daemon's persistent PTY NAME, or attach listed PTY
//!     ID (exited ones too), or exec FALLBACK when the remote cannot hold one.
//!   - `romacs-remote pty-list REMOTE` — print the persistent PTYs as JSON.
//!   - `romacs-remote pty-close REMOTE ID|NAME` — hang up a persistent PTY.
#![forbid(unsafe_code)]

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use romacs_remote::client::pty_bridge::{self, BridgeArgs, PtyTarget};
use romacs_remote::server::{self, daemon};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("pty-bridge") => return bridge(&args[1..]),
        Some("pty-list") => pty_list(&args[1..]),
        Some("pty-close") => match &args[1..] {
            [remote, target] => pty_bridge::close(remote, target),
            _ => Err(usage()),
        },
        Some(_) | None => serve(&args),
    };
    finish(res)
}

fn finish(res: Result<(), String>) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("romacs-remote: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn serve(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("stdio") => server::serve_stream(io::stdin(), io::stdout(), 1),
        Some("daemon") => {
            let sock = flag_value(args, "--socket")
                .map_or_else(daemon::default_socket_path, PathBuf::from);
            daemon::run_daemon(&sock)
        }
        Some("attach") => {
            let sock = flag_value(args, "--socket")
                .map_or_else(daemon::default_socket_path, PathBuf::from);
            daemon::attach_or_start(&sock)
        }
        Some("serve-tailscale") => {
            let bind = flag_value(args, "--bind");
            let port = flag_value(args, "--port")
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(0);
            let detach = args.iter().any(|a| a == "--daemon");
            if detach {
                daemon::ensure_tailscale_daemon(bind.as_deref(), port)
            } else {
                daemon::run_tailscale_direct(bind.as_deref(), port)
            }
        }
        Some("--version" | "-V") => {
            println!("romacs-remote {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(usage()),
    }
}

fn bridge(args: &[String]) -> ExitCode {
    let (own, fallback) = match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], args[i + 1..].to_vec()),
        None => (args, Vec::new()),
    };
    let Some(remote) = own.first().filter(|r| !r.starts_with("--")) else {
        return finish(Err(usage()));
    };
    let target = match flag_value(own, "--id").map(|id| id.parse::<u64>()) {
        Some(Ok(id)) => PtyTarget::Id(id),
        Some(Err(_)) => return finish(Err(usage())),
        None => PtyTarget::Name(flag_value(own, "--name")),
    };
    let bridge_args = BridgeArgs {
        remote: remote.clone(),
        target,
        shell: flag_value(own, "--shell").unwrap_or_default(),
        fallback,
    };
    match pty_bridge::run_bridge(&bridge_args) {
        Ok(status) => ExitCode::from(status),
        Err(msg) => finish(Err(msg)),
    }
}

fn pty_list(args: &[String]) -> Result<(), String> {
    let [remote] = args else { return Err(usage()) };
    let infos = pty_bridge::list(remote)?;
    println!("{}", serde_json::to_string(&infos).map_err(|e| e.to_string())?);
    Ok(())
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn usage() -> String {
    "usage: romacs-remote stdio\n       romacs-remote daemon [--socket PATH]\n       romacs-remote attach [--socket PATH]\n       romacs-remote serve-tailscale [--bind IP] [--port PORT]\n       romacs-remote pty-bridge REMOTE [--name NAME | --id ID] [--shell PROGRAM] [-- FALLBACK...]\n       romacs-remote pty-list REMOTE\n       romacs-remote pty-close REMOTE ID|NAME".into()
}
