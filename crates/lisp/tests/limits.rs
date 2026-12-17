//! Adversarial but bounded cases for a long-lived image. The error path must
//! restore the old bindings and leave the image usable for the next edit.
use lisp_rs::{Image, Value};

#[test]
fn captured_names_survive_lexical_scope_exit_without_duplicate_slots() {
    let mut image = Image::new();
    let body = "(let ((n 0)) x) (try (error \"oops\") (catch n x)) ".repeat(30);
    image
        .eval(
            "factory",
            &format!("(defn factory (x) (fn () {body} (list (let ((x 3)) x) (count x))))"),
        )
        .unwrap();
    let f = image
        .call("user/factory", &[Value::string(&"x".repeat(100_000))])
        .unwrap();
    image.bind("user/closure", f);
    assert_eq!(
        image.eval("after", "(closure)").unwrap().to_string(),
        "(3 100000)"
    );
}

#[test]
fn compiled_constants_cannot_hide_a_chain_of_old_versions() {
    let mut image = Image::new();
    image
        .eval("init", "(def f 7) (defmacro snapshot () f) (def n 0)")
        .unwrap();
    for i in 1..=300 {
        let result = image.eval(
            "replace",
            &format!("(set! n {i}) (def f (fn () (fn () '(dummy)) (snapshot)))"),
        );
        if let Err(e) = result {
            assert!(e.message.contains("nesting limit"), "{e}");
            assert_eq!(image.lookup("user/n"), Some(&Value::int(i - 1)));
            assert!(i > 10);
            assert!(image.call("user/f", &[]).is_ok());
            image.eval("release", "(def f 9)").unwrap();
            return;
        }
    }
    panic!("a macro retained an unbounded chain of old closures");
}

#[test]
fn oversized_quote_and_host_values_do_not_bypass_the_vm_limits() {
    let mut image = Image::new();
    image
        .eval("init", "(def n 7) (defn id (v) (set! n 0) v)")
        .unwrap();
    let quote = format!("(set! n 2) (def huge '({}))", "abcdefgh ".repeat(98_000));
    let err = image.eval("wide", &quote).unwrap_err();
    assert!(err.message.contains("size limit"), "{}", err.message);
    assert!(image.lookup("user/huge").is_none());
    let big = Value::string(&"a".repeat(4 * 1024 * 1024));
    for func in ["user/id", "core/count"] {
        assert!(image.call(func, std::slice::from_ref(&big)).is_err());
    }
    image.bind("user/large", big);
    assert!(image.eval("read", "large").is_err());
    assert_eq!(image.lookup("user/n"), Some(&Value::int(7)));
}

#[test]
fn bootstrap_definitions_are_read_only_from_lisp() {
    let mut image = Image::new();
    image
        .eval("init", "(def n 1) (defn add () (+ 2 3))")
        .unwrap();
    for change in [
        "(set! + -)",
        "(set! core/+ *)",
        "(ns core) (def altered 0)",
        "(ns core) (defmacro defn (name) 0)",
        "(ns json) (def parse 0)",
        "(ns map) (defmacro get (x) 9)",
        "(set! fs/files (object))",
        "(defmacro swap () '(set! core/+ -)) (swap)",
    ] {
        assert!(
            image.eval("bad", &format!("(set! n 3) {change}")).is_err(),
            "{change}"
        );
        assert_eq!(image.lookup("user/n"), Some(&Value::int(1)));
        assert_eq!(image.call("user/add", &[]).unwrap(), Value::int(5));
    }
    assert_eq!(
        image.eval("lexical", "(let ((+ -)) (+ 9 4))").unwrap(),
        Value::int(5)
    );
}

#[test]
fn wide_functions_and_parallel_lets_compile_without_quadratic_duplicate_scans() {
    let params = (0..30_000).map(|i| format!("v{i} ")).collect::<String>();
    let pairs = (0..20_000)
        .map(|i| format!("(k{i} {i})"))
        .collect::<String>();
    let mut image = Image::new();
    image
        .eval_strict("wide", &format!("(defn wide ({params}) v29999)"))
        .unwrap();
    assert!(image.accepts("user/wide", 30_000));
    assert_eq!(
        image
            .eval("many", &format!("(let ({pairs}) (+ k1 k19999))"))
            .unwrap(),
        Value::int(20_000)
    );
}

#[test]
fn namespace_prefix_amplification_is_charged_before_interning() {
    let mut image = Image::new();
    let body = (0..1200).map(|i| format!("v{i} ")).collect::<String>();
    let source = format!("(ns {}) (defn large () {body})", "m".repeat(65536));
    let e = image.eval("long", &source).unwrap_err();
    assert!(e.message.contains("budget"), "{}", e.message);
    assert_eq!(image.eval("after", "(+ 1 2)").unwrap(), Value::int(3));
}
