//! Arbitrary source against a long-lived image. Invariants:
//! - no panic, abort or native stack overflow;
//! - a rejected batch leaves every binding as it was (checked on a sentinel);
//! - the image still evaluates afterwards, and resubmitting the same batch
//!   (a live redefinition) obeys the same rules.
#![no_main]
use libfuzzer_sys::fuzz_target;
use lisp_rs::{Image, Value};

thread_local! {
    static BASE: Image = {
        let mut image = Image::new();
        image
            .eval("setup", "(def sentinel 41) (defn bump () (set! sentinel (+ sentinel 1)))")
            .unwrap();
        image
    };
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let mut image = BASE.with(Image::clone);
    for round in 0..2 {
        let before = image.lookup("user/sentinel").cloned();
        let result = if round == 0 {
            image.eval_strict("fuzz", text)
        } else {
            image.eval("fuzz", text)
        };
        match result {
            Ok(value) => {
                let _ = value.to_string();
            }
            Err(error) => {
                let _ = error.to_string();
                assert_eq!(image.lookup("user/sentinel").cloned(), before);
            }
        }
        assert_eq!(image.eval("probe", "(+ 2 3)").unwrap(), Value::int(5));
    }
});
