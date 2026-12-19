//! Interactive evaluation against a running application image.
use crate::control;
use std::{
    io::{self, BufRead, IsTerminal, Read, Write},
    path::Path,
};

pub fn repl(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let socket = dir.join("control.sock");
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    let mut input = stdin.lock();
    let mut text = String::new();
    let mut number = 1;
    let mut failed = false;
    loop {
        if interactive {
            print!("{}", if text.is_empty() { "app> " } else { "....> " });
            io::stdout().flush()?;
        }
        let limit = crate::input::SOURCE_LIMIT;
        let left = limit + 1 - text.len();
        let eof = (&mut input).take(left as u64).read_line(&mut text)? == 0;
        if text.len() > limit {
            return Err("source exceeds 1 MiB".into());
        }
        if text.is_empty() {
            break;
        }
        if text.trim().is_empty() || text.trim_start().starts_with(';') {
            if eof {
                break;
            }
            text.clear();
            continue;
        }
        match lisp_read(&format!("<repl:{number}>"), &text) {
            Err(problem) if !eof && problem.is_incomplete() => continue,
            Ok(forms) if forms.is_empty() => {
                text.clear();
                continue;
            }
            _ => {}
        }
        let command = format!("LISP/1 EVAL\n{text}");
        match control::send(&socket, &command) {
            Ok(()) => {}
            Err(problem) => {
                failed = true;
                eprintln!("{problem}");
            }
        }
        text.clear();
        number += 1;
    }
    if failed && !interactive {
        return Err("one or more submissions failed".into());
    }
    Ok(())
}

fn lisp_read(name: &str, text: &str) -> Result<Vec<lisp_rs::Value>, lisp_rs::Error> {
    lisp_rs::read(name, text)
}
