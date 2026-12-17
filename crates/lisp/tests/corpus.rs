//! Reproducible malformed-input and generated-program tests. Each mutation
//! starts from the same image. Keep seeds small so this also runs in debug CI.
use lisp_rs::{Image, Value};

#[test]
fn mutated_input_is_diagnostic_or_evaluable() {
    let image = Image::new();
    let seeds = [
        "(defmacro twice (x) `(+ ,x ,x)) (twice (+ 1 2))",
        "(defn f (x & rest) (if x (first rest) nil)) (f true 3)",
        "(let ((x 5)) (try ((fn (y) (+ x y)) 1) (catch e e)))",
        "(def x 2) `(a (b ,x) ,@'(1 2))",
        "(ns demo) (defonce a 9) (set! a 10) a",
        "(object \"title\" \"hello\" \"q\" (list -1 nil false))",
    ];
    for seed in seeds {
        for pos in 0..seed.len() {
            for token in [
                "",
                "(",
                " )",
                "'",
                "`",
                ",@",
                ",",
                "&",
                ";",
                "\n",
                "\\",
                "\"",
                "λ",
                "猫",
                "💬",
                "-1",
                "\0",
                "nil",
                "true",
                "9223372036854775808",
            ] {
                let mut text = seed.to_owned();
                text.replace_range(pos..=pos, token);
                let mut fork = image.clone();
                match fork.eval_strict("mutation", &text) {
                    Ok(v) => {
                        let _ = v.to_string();
                    }
                    Err(e) => {
                        let _ = e.to_string();
                        assert!(e.span.location().0 > 0);
                        assert!(fork.lookup("user/x").is_none());
                    }
                }
                assert_eq!(fork.eval("after", "(+ 2 3)").unwrap(), Value::int(5));
            }
        }
    }
}

#[test]
fn generated_bytecode_matches_checked_reference_arithmetic() {
    let mut image = Image::new();
    let mut seed = 0x4352u32;
    for _ in 0..250 {
        let mut expr = String::from("5");
        let mut expected = 5i64;
        for _ in 0..12 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = i64::from(seed % 7);
            (expr, expected) = match seed % 4 {
                0 => (format!("(+ {expr} {n})"), expected + n),
                1 => (format!("(let ((x {expr})) (- x {n}))"), expected - n),
                2 => (format!("((fn (x) (* {n} x)) {expr})"), expected * n),
                _ => (
                    format!("(if (< {n} 8) {expr} (error \"wrong branch\"))"),
                    expected,
                ),
            };
        }
        assert_eq!(
            image.eval_strict("generated", &expr).unwrap(),
            Value::int(expected),
            "{expr}"
        );
    }
}
