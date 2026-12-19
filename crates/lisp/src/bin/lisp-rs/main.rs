#[macro_use]
#[path = "../../../../../lisp-rattle/src/guard.rt"]
mod guard;
#[cfg(unix)]
macro_rules! reject_if {
    ($condition:expr, $status:expr, $message:expr $(,)?) => {
        if $condition {
            return crate::server::Reply::text($status, $message);
        }
    };
}

#[cfg(unix)]
mod app;
#[cfg(unix)]
mod commerce;
#[path = "../../../../../lisp-rattle/cli/src/console.rt"]
mod console;
#[cfg(unix)]
#[path = "../../../../../lisp-rattle/cli/src/control.rt"]
mod control;
#[path = "../../../../../lisp-rattle/cli/src/input.rt"]
mod input;
#[cfg(unix)]
mod live_repl;
#[cfg(unix)]
#[path = "../../../../../lisp-rattle/cli/src/metrics.rt"]
mod metrics;
#[cfg(unix)]
mod replica;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod storage;
#[cfg(unix)]
mod tailnet;

use console::{repl, source as read_source};
use lisp_rs::Image;
use std::{env, io, path::Path, process::ExitCode};

const USAGE: &str = "Usage: lisp-rs [FILE]
       lisp-rs serve FILE SOCKET    (Unix)
       lisp-rs send SOCKET          (read a batch from stdin)
       lisp-rs repl DIR             (interactive live eval over the app socket)
       lisp-rs eval DIR [FILE]      (evaluate a batch in the running app image)
       lisp-rs app FILE DIR [PORT]  (use - as FILE to reopen a database)
       lisp-rs replica FILE DIR PORT (etcd-backed app, - to join)
       lisp-rs tailnet FILE DIR PORT  (trusted Tailscale Serve proxy only)
       lisp-rs bazaar THEME DIR PORT  (store builder; use - as THEME to reopen)
       lisp-rs publish DIR EXPECTED_VERSION FILE
       lisp-rs rollback DIR EXPECTED_VERSION TARGET_VERSION
       lisp-rs status DIR
       lisp-rs probe DIR
       lisp-rs metrics DIR
       lisp-rs cancel DIR
       lisp-rs snapshot DIR NAME
       lisp-rs backup DIR ARCHIVE
       lisp-rs verify-backup ARCHIVE SHA256
       lisp-rs restore ARCHIVE SHA256 NEW_DIR";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

// A hard per-process boundary for Linux workers, including native allocations.
// Never raise an inherited limit. Refuse a requested limit on unsupported platforms.
fn memory_limit() -> io::Result<()> {
    let Some(raw) = env::var_os("LISP_MAX_AS_MIB") else { return Ok(()) };
    let mib = raw
        .to_str()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|m| (64..=1048576).contains(m))
        .ok_or_else(|| io::Error::other("LISP_MAX_AS_MIB must be 64..1048576"))?;
    #[cfg(target_os = "linux")]
    {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        let old = getrlimit(Resource::As);
        let limit = Some((mib << 20).min(old.current.unwrap_or(u64::MAX)).min(old.maximum.unwrap_or(u64::MAX)));
        setrlimit(Resource::As, Rlimit { current: limit, maximum: limit })?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    Err(io::Error::other(format!("LISP_MAX_AS_MIB={mib} requires Linux")))
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    memory_limit()?;
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => repl(&mut Image::new())?,
        [flag] if flag == "--help" || flag == "-h" => println!("{USAGE}"),
        [file] => println!("{}", Image::new().eval(file, &read_source(file)?)?),
        #[cfg(unix)]
        [cmd, file, socket] if cmd == "serve" => {
            let mut image = Image::new();
            image.eval(file, &read_source(file)?)?;
            server::Mode::Demo(Box::new(image)).serve(server::Access::Demo, Path::new(socket), 0)?;
        }
        #[cfg(unix)]
        [cmd, socket] if cmd == "send" => control::send(Path::new(socket), &read_source("-")?)?,
        #[cfg(unix)]
        [cmd, file, dir, extra @ ..]
            if (cmd == "app" && extra.len() <= 1) || (cmd == "tailnet" && extra.len() == 1) =>
        {
            let port = extra.first().map(|x| x.parse()).transpose()?.unwrap_or(0);
            let path = Path::new(dir);
            let policy = if cmd == "tailnet" { Some(tailnet::Tailnet::load(path)?) } else { None };
            let (application, token) = app::App::open(file, path)?;
            server::Mode::App(Box::new(application)).serve(
                policy.map_or(server::Access::Key(token), server::Access::Tailnet),
                &path.join("control.sock"),
                port,
            )?;
        }
        #[cfg(unix)]
        [cmd, dir] if cmd == "repl" => {
            let path = Path::new(dir);
            app::private_dir(path)?;
            live_repl::repl(path)?;
        }
        #[cfg(unix)]
        [cmd, file, dir, port] if cmd == "replica" => {
            let path = Path::new(dir);
            let port = port.parse()?;
            let (worker, key) = replica::Replica::open(file, path)?;
            server::Mode::Replica(Box::new(worker)).serve(
                server::Access::Key(key),
                &path.join("control.sock"),
                port,
            )?;
        }
        #[cfg(unix)]
        [cmd, theme, dir, port] if cmd == "bazaar" => commerce::serve(theme, Path::new(dir), port.parse()?)?,
        #[cfg(unix)]
        [cmd, dir, file] if cmd == "backup" => storage::backup(Path::new(dir), Path::new(file))?,
        #[cfg(unix)]
        [cmd, file, hash] if cmd == "verify-backup" => storage::restore(Path::new(file), hash, None)?,
        #[cfg(unix)]
        [cmd, file, hash, dir] if cmd == "restore" => storage::restore(Path::new(file), hash, Some(Path::new(dir)))?,
        #[cfg(unix)]
        [cmd, dir, rest @ ..] => {
            let path = Path::new(dir);
            let message = match (cmd.as_str(), rest) {
                ("cancel", []) => "LISP/1 CANCEL".into(),
                ("probe", []) => "LISP/1 PROBE".into(),
                ("metrics", []) => "LISP/1 METRICS".into(),
                ("status", []) => "LISP/1 STATUS".into(),
                ("snapshot", [name]) => format!("LISP/1 SNAPSHOT {name}"),
                ("publish", [expected, file]) => {
                    format!("LISP/1 PUBLISH {}\n{}", expected.parse::<i64>()?, read_source(file)?)
                }
                ("rollback", [expected, target]) => {
                    format!("LISP/1 ROLLBACK {} {}", expected.parse::<i64>()?, target.parse::<i64>()?)
                }
                ("eval", []) => format!("LISP/1 EVAL\n{}", read_source("-")?),
                ("eval", [file]) => format!("LISP/1 EVAL\n{}", read_source(file)?),
                _ => return Err(USAGE.into()),
            };
            app::private_dir(path)?;
            control::send(&path.join("control.sock"), &message)?;
        }
        #[cfg(not(unix))]
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
