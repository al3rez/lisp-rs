#[cfg(unix)]
mod server;

use lisp_rs::Image;
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

const USAGE: &str = "Usage: lisp-rs [FILE]
       lisp-rs serve FILE SOCKET    (Unix)
       lisp-rs send SOCKET          (read a batch from stdin)";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let mut image = Image::new();
    match args.as_slice() {
        [] => repl(&mut image)?,
        [flag] if flag == "--help" || flag == "-h" => println!("{USAGE}"),
        [file] => println!("{}", image.eval(file, &fs::read_to_string(file)?)?),
        #[cfg(unix)]
        [cmd, file, socket] if cmd == "serve" => {
            image.eval(file, &fs::read_to_string(file)?)?;
            server::serve(image, socket)?;
        }
        #[cfg(unix)]
        [cmd, socket] if cmd == "send" => server::send(socket)?,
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
            print!(
                "{}",
                if source.is_empty() {
                    "user> "
                } else {
                    "....> "
                }
            );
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
