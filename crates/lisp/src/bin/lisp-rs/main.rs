#[cfg(unix)]
mod app;
#[cfg(unix)]
mod commerce;
#[cfg(unix)]
mod metrics;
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
pub fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(unix)]
fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex_encode(&bytes))
}

fn read_source(path: &str) -> io::Result<String> {
    let mut text = String::new();
    let mut read = |input: &mut dyn Read| input.take(1048577).read_to_string(&mut text);
    if path == "-" {
        read(&mut io::stdin())?;
    } else {
        read(&mut fs::File::open(path)?)?;
    }
    if text.len() > 1048576 {
        return Err(io::Error::other("source exceeds 1 MiB"));
    }
    Ok(text)
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let mut image = Image::new();
    match args.as_slice() {
        [] => repl(&mut image)?,
        [flag] if flag == "--help" || flag == "-h" => println!("{USAGE}"),
        [file] => println!("{}", image.eval(file, &read_source(file)?)?),
        #[cfg(unix)]
        [cmd, file, socket] if cmd == "serve" => {
            image.eval(file, &read_source(file)?)?;
            server::serve(
                server::Host::Lisp(server::Mode::Demo(Box::new(image)), server::Access::Demo),
                Path::new(socket),
                0,
            )?;
        }
        #[cfg(unix)]
        [cmd, socket] if cmd == "send" => server::send(Path::new(socket), &read_source("-")?)?,
        #[cfg(unix)]
        [cmd, file, dir, extra @ ..]
            if (cmd == "app" && extra.len() <= 1) || (cmd == "tailnet" && extra.len() == 1) =>
        {
            let port = extra.first().map(|x| x.parse()).transpose()?.unwrap_or(0);
            let path = Path::new(dir);
            let policy = if cmd == "tailnet" {
                Some(tailnet::Tailnet::load(path)?)
            } else {
                None
            };
            let (application, token) = app::App::open(file, path)?;
            server::serve(
                server::Host::Lisp(
                    server::Mode::App(Box::new(application)),
                    policy.map_or(server::Access::Key(token), server::Access::Tailnet),
                ),
                &path.join("control.sock"),
                port,
            )?;
        }
        #[cfg(unix)]
        [cmd, theme, dir, port] if cmd == "bazaar" => {
            commerce::serve(theme, Path::new(dir), port.parse()?)?
        }
        #[cfg(unix)]
        [cmd, dir, file] if cmd == "backup" => storage::backup(Path::new(dir), Path::new(file))?,
        #[cfg(unix)]
        [cmd, file, hash] if cmd == "verify-backup" => {
            storage::restore(Path::new(file), hash, None)?
        }
        #[cfg(unix)]
        [cmd, file, hash, dir] if cmd == "restore" => {
            storage::restore(Path::new(file), hash, Some(Path::new(dir)))?
        }
        #[cfg(unix)]
        [cmd, dir, rest @ ..] => {
            let path = Path::new(dir);
            let message = match (cmd.as_str(), rest) {
                ("cancel", []) => "LISP/1 CANCEL".into(),
                ("probe", []) => "LISP/1 PROBE".into(),
                ("metrics", []) => "LISP/1 METRICS".into(),
                ("status", []) => "LISP/1 STATUS".into(),
                ("snapshot", [name]) => format!("LISP/1 SNAPSHOT {name}"),
                ("publish", [expected, file]) => format!(
                    "LISP/1 PUBLISH {}\n{}",
                    expected.parse::<i64>()?,
                    read_source(file)?
                ),
                ("rollback", [expected, target]) => format!(
                    "LISP/1 ROLLBACK {} {}",
                    expected.parse::<i64>()?,
                    target.parse::<i64>()?
                ),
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
            let prompt = if source.is_empty() {
                "user> "
            } else {
                "....> "
            };
            print!("{prompt}");
            io::stdout().flush()?;
        }
        let eof = stdin.read_line(&mut source)? == 0;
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
    if failed && !interactive {
        return Err("one or more submissions failed".into());
    }
    Ok(())
}
