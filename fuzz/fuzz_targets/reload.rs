//! Sequences of live edits against one image, the way an operator works at a
//! REPL. Bytes choose templates, names and constants. Invariants after every
//! batch: no panic; a rejected batch restores each binding to the identical
//! value (functions compare by pointer); the image keeps evaluating.
#![no_main]
use libfuzzer_sys::fuzz_target;
use lisp_rs::{Image, Value};

const NAMES: [&str; 4] = ["a", "b", "c", "d"];
const MACROS: [&str; 2] = ["m", "n"];

thread_local! {
    static BASE: Image = Image::new();
}

fn form(op: u8, x: u8, y: u8) -> String {
    let p = NAMES[usize::from(x) % NAMES.len()];
    let q = NAMES[usize::from(y) % NAMES.len()];
    let m = MACROS[usize::from(x) % MACROS.len()];
    let k = i64::from(y) - 128;
    match op % 16 {
        0 => format!("(def {p} {k})"),
        1 => format!("(defn {p} (x) (+ x ({q} {k})))"),
        2 => format!("(defn {p} (& xs) (cons {k} xs))"),
        3 => format!("(defmacro {m} (x) `(list ,x {q} '{p}))"),
        4 => format!("(set! {p} (+ {p} {k}))"),
        5 => format!("({p} {k})"),
        6 => format!("({m} {p})"),
        7 => format!("(def {p} {k}) (error \"abort {k}\")"),
        8 => format!("(defonce {p} (fn () {q}))"),
        9 => format!("(try ({p}) (catch e (str e)))"),
        10 => format!(
            "(defn {p} (n) (if (< n 1) {q} ({p} (- n 1)))) ({p} {})",
            u32::from(y) * 8
        ),
        11 => format!("(defmacro {m} (& xs) (if (< (count xs) {}) `({m} 0 ,@xs) xs))", y % 40),
        12 => format!("(def {p} (let ((v {q})) (fn () v)))"),
        13 => format!("(ns {p}) (def {q} {k}) (ns user)"),
        14 => format!("(def {p} (object \"k\" {q}))"),
        _ => format!("(def {p} `(,{q} ,@(list {k} {k})))"),
    }
}

fn snapshot(image: &Image) -> Vec<Option<Value>> {
    NAMES
        .iter()
        .map(|n| image.lookup(&format!("user/{n}")).cloned())
        .collect()
}

fuzz_target!(|data: &[u8]| {
    let mut image = BASE.with(Image::clone);
    // Each chunk is a batch: [flags, op, x, y, op, x, y, ...] up to 3 forms.
    for chunk in data.chunks(10).take(24) {
        let Some((&flags, rest)) = chunk.split_first() else {
            continue;
        };
        let source: Vec<String> = rest
            .chunks_exact(3)
            .take(usize::from(flags % 3) + 1)
            .map(|c| form(c[0], c[1], c[2]))
            .collect();
        let source = source.join(" ");
        let before = snapshot(&image);
        let result = if flags & 0x80 != 0 {
            image.eval_strict("edit", &source)
        } else {
            image.eval("edit", &source)
        };
        match result {
            Ok(value) => drop(value.to_string()),
            Err(error) => {
                drop(error.to_string());
                assert!(snapshot(&image) == before, "rollback failed for {source}");
            }
        }
        assert_eq!(image.eval("probe", "(+ 2 3)").unwrap(), Value::int(5));
    }
});
