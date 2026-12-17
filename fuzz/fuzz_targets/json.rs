//! JSON from untrusted clients: parsing must not panic, and anything accepted
//! must encode and parse back to an equal value.
#![no_main]
use libfuzzer_sys::fuzz_target;
use lisp_rs::{Image, Value};

thread_local! {
    static BASE: Image = Image::new();
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let mut image = BASE.with(Image::clone);
    let Ok(parsed) = image.call("json/parse", &[Value::string(text)]) else {
        return;
    };
    let Ok(encoded) = image.call("json/encode", &[parsed.clone()]) else {
        return;
    };
    let again = image.call("json/parse", &[encoded.clone()]).unwrap();
    assert_eq!(again, parsed, "round trip changed {encoded}");
});
