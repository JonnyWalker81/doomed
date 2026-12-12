//! neomacs's emacsclient: GNU's lib-src/emacsclient.c for a neomacs
//! server (server.el's `server-start'), so that with-editor, git's
//! `GIT_EDITOR` and the shell find a client whose `--version` is neomacs's
//! own (with-editor accepts only one matching `emacs-version').
//!
//! `emacsclient [-n] [-s NAME] [-a EDITOR] [-q] [-u] [+LINE[:COL]] FILE...`
//! visits each FILE in the server's current frame and waits until it is
//! done with them (`server-edit'); `-e EXPR...` evaluates and prints. A
//! server that cannot be reached runs the alternate editor (`-a`,
//! `ALTERNATE_EDITOR`) on the same arguments, as GNU's does. Frames of
//! their own (`-c`, `-t`) are not offered: neomacs shows one terminal frame.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::ExitCode;

/// neomacs's `emacs-version' (the VM's emacs.c variable); tests/emacsclient.rs
/// checks the two agree.
const VERSION: &str = "32.0.50";

struct Options {
    socket: Option<String>,
    alternate: Option<String>,
    nowait: bool,
    eval: bool,
    quiet: bool,
    suppress_output: bool,
    /// The arguments after the options: files (each maybe after a
    /// +LINE[:COL]) or, with `eval`, expressions.
    rest: Vec<String>,
}

fn usage() -> ExitCode {
    eprintln!("usage: emacsclient [-n] [-e] [-q] [-u] [-s SOCKET] [-a EDITOR] [+LINE[:COL]] FILE...");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Options { socket: None, alternate: None, nowait: false, eval: false, quiet: false, suppress_output: false, rest: vec![] };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let value = |i: &mut usize, long: &str| -> Option<String> {
            match arg.strip_prefix(long).and_then(|v| v.strip_prefix('=')) {
                Some(v) => Some(v.to_owned()),
                None => {
                    *i += 1;
                    args.get(*i).cloned()
                }
            }
        };
        match arg.as_str() {
            "--" => {
                o.rest.extend(args[i + 1..].iter().cloned());
                break;
            }
            "-V" | "--version" => {
                println!("emacsclient {VERSION}");
                return ExitCode::SUCCESS;
            }
            "-H" | "--help" => {
                usage();
                return ExitCode::SUCCESS;
            }
            "-n" | "--no-wait" => o.nowait = true,
            "-e" | "--eval" => o.eval = true,
            "-q" | "--quiet" => o.quiet = true,
            "-u" | "--suppress-output" => o.suppress_output = true,
            "-c" | "--create-frame" | "-t" | "-nw" | "--tty" => {
                eprintln!("emacsclient: neomacs shows one terminal frame; {arg} is not offered");
                return ExitCode::FAILURE;
            }
            a if a == "-s" || a.starts_with("--socket-name") => match value(&mut i, "--socket-name") {
                Some(v) => o.socket = Some(v),
                None => return usage(),
            },
            a if a == "-a" || a.starts_with("--alternate-editor") => match value(&mut i, "--alternate-editor") {
                Some(v) => o.alternate = Some(v),
                None => return usage(),
            },
            a if a.starts_with('-') && a.len() > 1 => {
                eprintln!("emacsclient: unrecognized option {a}");
                return usage();
            }
            _ => {
                o.rest.extend(args[i..].iter().cloned());
                break;
            }
        }
        i += 1;
    }
    if o.rest.is_empty() && !o.eval {
        eprintln!("emacsclient: file name or argument required");
        return usage();
    }
    match run(&o) {
        Ok(code) => code,
        Err(error) => match o.alternate.clone().or_else(|| std::env::var("ALTERNATE_EDITOR").ok()).filter(|a| !a.is_empty()) {
            Some(editor) => alternate(&editor, &o.rest),
            None => {
                eprintln!("emacsclient: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

/// emacsclient.c `fail': the alternate editor, its space-separated words
/// then the arguments after this client's options.
fn alternate(editor: &str, args: &[String]) -> ExitCode {
    let mut words = editor.split(' ').filter(|w| !w.is_empty());
    let Some(program) = words.next() else { return ExitCode::FAILURE };
    let error = std::process::Command::new(program).args(words).args(args).exec();
    eprintln!("emacsclient: {program}: {error}");
    ExitCode::FAILURE
}

/// emacsclient.c `set_local_socket': a NAME with a slash is the socket's
/// path; otherwise it is under $XDG_RUNTIME_DIR/emacs or $TMPDIR/emacsUID.
fn socket_path(name: Option<&str>) -> PathBuf {
    let name = name.map(str::to_owned).or_else(|| std::env::var("EMACS_SOCKET_NAME").ok()).unwrap_or_else(|| "server".into());
    if name.contains('/') {
        return PathBuf::from(name);
    }
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("emacs").join(name);
    }
    let tmp = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    tmp.join(format!("emacs{uid}")).join(name)
}

/// server.el `server-quote-arg'.
fn quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    for c in arg.chars() {
        match c {
            '&' => out.push_str("&&"),
            '-' => out.push_str("&-"),
            '\n' => out.push_str("&n"),
            ' ' => out.push_str("&_"),
            c => out.push(c),
        }
    }
    out
}

/// server.el `server-unquote-arg'.
fn unquote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    let mut chars = arg.chars();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('&') => out.push('&'),
            Some('-') => out.push('-'),
            Some('n') => out.push('\n'),
            Some(_) => out.push(' '),
            None => {}
        }
    }
    out
}

/// The request line emacsclient.c `main' sends: the version, the working
/// directory, how to wait, then each file (after its position) or expression.
fn request(o: &Options) -> Result<String, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("cannot get current working directory: {e}"))?;
    let mut line = format!("-version {} -dir {} ", quote(VERSION), quote(&format!("{}/", cwd.display())));
    if o.nowait {
        line.push_str("-nowait ");
    }
    line.push_str("-current-frame ");
    for arg in &o.rest {
        if o.eval {
            line.push_str(&format!("-eval {} ", quote(arg)));
        } else if arg.starts_with('+') && arg[1..].split(':').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            line.push_str(&format!("-position {} ", quote(arg)));
        } else {
            let path = cwd.join(arg);
            line.push_str(&format!("-file {} ", quote(&path.to_string_lossy())));
        }
    }
    line.push('\n');
    Ok(line)
}

fn run(o: &Options) -> Result<ExitCode, String> {
    let path = socket_path(o.socket.as_deref());
    let mut stream = UnixStream::connect(&path).map_err(|e| format!("can't connect to {}: {e}", path.display()))?;
    stream.write_all(request(o)?.as_bytes()).map_err(|e| format!("write to the server: {e}"))?;
    if !o.eval && !o.nowait && !o.quiet {
        println!("Waiting for Emacs...");
    }
    // The server's commands, one a line, until it closes the connection.
    let mut status = ExitCode::SUCCESS;
    let mut needlf = false;
    let mut pending = Vec::new();
    let mut buf = [0u8; 4096];
    let stdout = std::io::stdout();
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read from the server: {e}")),
        };
        pending.extend_from_slice(&buf[..n]);
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
            let mut out = stdout.lock();
            if let Some(text) = line.strip_prefix("-print ").or_else(|| line.strip_prefix("-print-nonl ")) {
                if !o.suppress_output {
                    let text = unquote(text);
                    let _ = out.write_all(text.as_bytes());
                    if !text.is_empty() {
                        needlf = !text.ends_with('\n');
                    }
                }
            } else if let Some(text) = line.strip_prefix("-error ") {
                if needlf {
                    let _ = out.write_all(b"\n");
                }
                let text = unquote(text);
                eprint!("*ERROR*: {text}");
                needlf = !text.ends_with('\n');
                status = ExitCode::FAILURE;
            } else if line.starts_with("-emacs-pid ") || line.trim().is_empty() {
            } else if line.starts_with("-window-system-unsupported") || line.starts_with("-suspend") {
                // Only frames of their own, which this client never asks for.
            } else {
                if needlf {
                    let _ = out.write_all(b"\n");
                }
                let _ = writeln!(out, "*ERROR*: Unknown message: {line}");
                needlf = false;
            }
            let _ = out.flush();
        }
    }
    if needlf {
        println!();
    }
    Ok(status)
}
