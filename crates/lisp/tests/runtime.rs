use lisp_rs::{Image, Value};

#[test]
fn strict_linking_defers_forward_references_and_rejects_dead_typos() {
    let mut image = Image::new();
    image
        .eval_strict("good", "(defn f () (g)) (defn g () 8)")
        .unwrap();
    let e = image
        .eval_strict("bad", "(defn f () 0)\n(defn rare () (typo))")
        .unwrap_err();
    assert_eq!(e.span.location(), (2, 16));
    assert_eq!(image.call("user/f", &[]).unwrap(), Value::int(8));
    assert!(
        image
            .eval_strict("bad", "(defn dormant () (macro-function missing))")
            .is_err()
    );
}

#[test]
fn nested_conditions_unwind_frames_without_losing_caller_operands() {
    let mut image = Image::new();
    let v = image.eval("try", r#"
      (defn bad () (/ 10 0))
      (defn compute (n) (+ n (try (+ 1 (bad)) (catch reason (if (= reason "division by zero") 7 0)))))
      (list (compute 5) (try (try (bad) (catch a (error a))) (catch b b)) (try 8 (catch e 9)))"#).unwrap();
    assert_eq!(v.to_string(), r#"(12 "division by zero" 8)"#);
}

#[test]
fn data_round_trips_and_html_text_is_escaped() {
    let mut image = Image::new();
    let v = image
        .eval(
            "data",
            r#"
        (def o (object "item" (list nil false 42 "猫")))
        (def edited (map/assoc o "name" "chair"))
        (list (= o (map/dissoc edited "name"))
              (map/get o "name") (map/get edited "name")
              (= edited (json/parse (json/encode edited)))
              (html/escape "<&>'\""))"#,
        )
        .unwrap();
    assert_eq!(
        v.to_string(),
        r#"(true nil "chair" true "&lt;&amp;&gt;&#39;&quot;")"#
    );
    assert!(Value::from_json("1.5").is_err());
    assert!(Value::from_json("9223372036854775808").is_err());
    assert!(Value::symbol("x").to_json().is_err());
}

#[test]
fn rejected_writes_and_panicking_hosts_rollback() {
    let mut image = Image::new();
    image.register("host/panic", |_| panic!("test panic"));
    image
        .eval(
            "test",
            "(def x 1) (defn write () (set! x 3)) (defn fail () (write) (host/panic))",
        )
        .unwrap();
    assert!(image.call_restricted("user/write", &[], &[]).is_err());
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| image.call("user/fail", &[])))
            .is_err()
    );
    assert_eq!(image.lookup("user/x"), Some(&Value::int(1)));
    image
        .call_restricted("user/write", &[], &["user/x"])
        .unwrap();
    assert_eq!(image.lookup("user/x"), Some(&Value::int(3)));
}

#[test]
fn expansion_and_evaluation_limits_fail_closed() {
    let mut image = Image::new();
    image.eval("test", "(def x 0)").unwrap();
    for form in [
        "(defn grow (v) (grow (list v v))) (grow 1)",
        "(defn grow (v) (grow (str v v))) (grow \"x\")",
        "(defn exhaust (x) (exhaust (count payload))) (def payload \"abcdefghij\") (try (exhaust 1) (catch e 42))",
    ] {
        let err = image
            .eval("test", &format!("(set! x 1) {form}"))
            .unwrap_err();
        assert!(
            err.message.contains("limit") || err.message.contains("budget"),
            "{err}"
        );
        assert_eq!(image.lookup("user/x"), Some(&Value::int(0)));
    }
}

#[test]
fn cancellation_is_fatal_for_one_transaction_only() {
    use std::sync::OnceLock;
    static HANDLE: OnceLock<lisp_rs::Interrupt> = OnceLock::new();
    let mut image = Image::new();
    assert!(HANDLE.set(image.interrupt()).is_ok());
    image.register("host/cancel", |_| {
        std::thread::spawn(|| HANDLE.get().unwrap().cancel())
            .join()
            .unwrap();
        Ok(Value::nil())
    });
    image.eval("seed", "(def x 1)").unwrap();
    let e = image
        .eval(
            "cancel",
            "(set! x 2) (try (do (host/cancel) 7) (catch e 8))",
        )
        .unwrap_err();
    assert_eq!(e.message, "evaluation interrupted");
    assert_eq!(image.eval("after", "x").unwrap(), Value::int(1));
}

#[test]
fn filesystem_access_is_an_explicit_snapshot() {
    let mut image = Image::new();
    image
        .mount_text("demo", "../../tests/fixtures/counter.lisp")
        .unwrap();
    assert_eq!(
        image
            .eval("test", "(fs/read \"demo\")")
            .unwrap()
            .as_str()
            .unwrap(),
        include_str!("../../../tests/fixtures/counter.lisp")
    );
    assert!(
        image
            .eval("test", "(fs/read \"../../Cargo.toml\")")
            .is_err()
    );
}

#[test]
fn json_rejects_ambiguous_keys_and_limits_expansion() {
    for text in [
        r#"{"next":1,"next":null}"#,
        r#"{"a":[{"x":1,"\u0078":2}]}"#,
        "1 true",
    ] {
        assert!(Value::from_json(text).is_err(), "{text}");
    }
    let deep = format!("{}0{}", "[".repeat(48), "]".repeat(48));
    assert!(
        Value::from_json(&deep)
            .unwrap_err()
            .contains("nesting limit")
    );
    let wide = format!("[{}0]", "0,".repeat(150_000));
    assert!(Value::from_json(&wide).unwrap_err().contains("too large"));
    for n in [i64::MIN, i64::MAX, 0] {
        assert_eq!(Value::from_json(&n.to_string()).unwrap(), Value::int(n));
    }
}

#[test]
fn json_unicode_and_numeric_boundaries() {
    let decoded = Value::from_json(r#" "\uD83D\uDCAC\/\u0000" "#).unwrap();
    assert_eq!(decoded.as_str(), Some("💬/\0"));
    assert_eq!(
        Value::from_json(&decoded.to_json().unwrap()).unwrap(),
        decoded
    );
    for s in [
        "0.0",
        "-0",
        "00",
        "-01",
        "1e0",
        "+1",
        "-9223372036854775809",
        "\u{00a0}null",
        "[1,]",
        "{\"x\":true,}",
        "\"\u{001f}\"",
        r#""\uDFFF""#,
        r#""\uD800\uAAAA""#,
        r#""\uD800""#,
        r#""\u00🐢""#,
        r#""\z""#,
        r#"{"💬":0,"\ud83d\udcac":1}"#,
    ] {
        assert!(Value::from_json(s).is_err(), "accepted {s:?}");
    }
}
