#[macro_use]
#[path = "../../guard.rs"]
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
#[cfg(unix)]
mod metrics;
#[cfg(unix)]
mod replica;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod storage;
#[cfg(unix)]
mod tailnet;

use lisp_rs::Image;
use std::{
    env, fs,
    io::Read,
    io::{self, IsTerminal, Write},
    path::Path,
    process::ExitCode,
};

const USAGE: &str = "Usage: lisp-rs [FILE]
       lisp-rs serve FILE SOCKET    (Unix)
       lisp-rs send SOCKET          (read a batch from stdin)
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

fn read_source(path: &str) -> io::Result<String> {
    let mut text = String::new();
    let mut read = |input: &mut dyn Read| input.take(1048577).read_to_string(&mut text);
    if path == "-" {
        read(&mut io::stdin())?;
    } else {
        read(&mut fs::File::open(path)?)?;
    }
    fail_if!(text.len() > 1048576, io::Error::other("source exceeds 1 MiB"));
    Ok(text)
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
        [cmd, socket] if cmd == "send" => server::send(Path::new(socket), &read_source("-")?)?,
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
                _ => return Err(USAGE.into()),
            };
            app::private_dir(path)?;
            server::send(&path.join("control.sock"), &message)?;
        }
        #[cfg(not(unix))]
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn repl(image: &mut Image) -> Result<(), Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    let mut source = String::new();
    let mut submission = 1;
    let mut failed = false;
    loop {
        if interactive {
            let prompt = if source.is_empty() { "user> " } else { "....> " };
            print!("{prompt}");
            io::stdout().flush()?;
        }
        let eof = io::BufRead::read_line(&mut stdin.lock().take((1048577 - source.len()) as u64), &mut source)? == 0;
        fail_if!(source.len() > 1048576, "source exceeds 1 MiB");
        if source.is_empty() {
            break;
        }
        if source.trim().is_empty() || source.trim_start().starts_with(';') {
            source.clear();
            continue;
        }
        match image.eval(&format!("<repl:{submission}>"), &source) {
            Ok(value) => println!("{value}"),
            Err(e) if !eof && e.is_incomplete() => continue,
            Err(e) => {
                eprintln!("{e}");
                failed = true;
            }
        }
        source.clear();
        submission += 1;
    }
    fail_if!(failed && !interactive, "one or more submissions failed");
    Ok(())
}
