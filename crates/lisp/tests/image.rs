use lisp_rs::{Image, Value};

fn eval(image: &mut Image, text: &str) -> Value {
    image
        .eval("test.lisp", text)
        .unwrap_or_else(|e| panic!("{e}"))
}
fn result(text: &str) -> String {
    eval(&mut Image::new(), text).to_string()
}

#[test]
fn existing_callers_follow_slots_but_saved_functions_pin_code() {
    let mut image = Image::new();
    eval(
        &mut image,
        "
        (defonce visits 0)
        (defn handler (n) (+ n 1))
        (def saved handler)
        (defn request () (set! visits (+ visits 1)) (handler visits))",
    );
    assert_eq!(eval(&mut image, "(request)"), Value::int(2));
    eval(
        &mut image,
        "(defonce visits (error \"must skip\")) (defn handler (n) (* n 10))",
    );
    assert_eq!(
        eval(&mut image, "(list (request) (saved visits) visits)").to_string(),
        "(20 3 2)"
    );
}

#[test]
fn failed_batches_leave_state_code_and_transformers_unchanged() {
    let mut image = Image::new();
    eval(&mut image, "(def x 5) (defn f () x) (defmacro m () 1)");
    for bad in ["(", "(fn (a a) a)", "(error \"oops\")", "(mystery)"] {
        let batch = format!("(set! x 9) (defn f () 0) (defmacro m () 2) (def fresh 42) {bad}");
        assert!(image.eval("bad", &batch).is_err());
        assert_eq!(eval(&mut image, "(list x (f) (m))").to_string(), "(5 5 1)");
        assert!(image.eval("check", "fresh").is_err());
    }
}

#[test]
fn macro_replacement_applies_on_recompilation() {
    let mut image = Image::new();
    eval(
        &mut image,
        "(defmacro adjust (n) `(+ ,n 1)) (defn old () (adjust 5))",
    );
    eval(&mut image, "(defmacro adjust (n) `(* ,n 2))");
    assert_eq!(
        eval(&mut image, "(list (old) (adjust 5))").to_string(),
        "(6 10)"
    );
    eval(&mut image, "(defn old () (adjust 5))");
    assert_eq!(eval(&mut image, "(old)"), Value::int(10));
}

#[test]
fn procedural_macros_receive_syntax_and_splice_unevaluated_bodies() {
    assert_eq!(
        result(
            "
        (defn wrap (body) (cons 'do body))
        (defmacro unless (test & body) `(if ,test nil ,(wrap body)))
        (defmacro add-all (& args) `(+ ,@args))
        (def x 0)
        (unless true (error \"never\"))
        (unless false (set! x 3) (add-all x 4 5))"
        ),
        "12"
    );
    assert_eq!(result("(let ((when +)) (when 2 4))"), "6");
    assert_eq!(result("'(when true unknown)"), "(when true unknown)");
}

#[test]
fn nested_quasiquote_tracks_depth() {
    assert_eq!(
        result("(def x 7) `(,x `(,x ,,x) ,@'(a b))"),
        "(7 (quasiquote ((unquote x) (unquote 7))) a b)"
    );
}

#[test]
fn lexical_capture_crosses_levels_and_let_is_parallel() {
    assert_eq!(
        result(
            "
        (defn make (x) (fn (y) (fn (z) (+ x y z))))
        (def f ((make 1) 2))
        (let ((x 5)) (let ((x 9) (y x)) (list (f 3) x y)))"
        ),
        "(6 9 5)"
    );
    assert_eq!(result("((fn (x & xs) (list x xs)) 1 2 3)"), "(1 (2 3))");
}

#[test]
fn mutually_recursive_tail_calls_reuse_frames() {
    assert_eq!(
        result(
            "
        (defn even (n) (if (= n 0) true (odd (- n 1))))
        (defn odd (n) (if (= n 0) false (let ((m (- n 1))) (even m))))
        (even 100000)"
        ),
        "true"
    );
}

#[test]
fn namespaces_reload_independently() {
    let mut image = Image::new();
    eval(
        &mut image,
        "(ns a) (def x 1) (defn get () x) (ns b) (def x 2) (defn sum () (+ x (a/get)))",
    );
    assert_eq!(eval(&mut image, "(b/sum)"), Value::int(3));
    eval(&mut image, "(ns a) (def x 9)");
    assert_eq!(eval(&mut image, "(b/sum)"), Value::int(11));
    assert!(image.eval("check", "x").is_err());
}

#[test]
fn stack_trace_keeps_definition_and_call_sites_across_submissions() {
    let mut image = Image::new();
    eval(
        &mut image,
        "(defn fail ()\n  (/ 2 0))\n(defn caller () (+ 1 (fail)))",
    );
    let err = image.eval("repl", "(caller)").unwrap_err();
    assert_eq!(err.span.name(), "test.lisp");
    assert_eq!(err.span.location(), (2, 3));
    let msg = err.to_string();
    assert!(
        msg.contains("division by zero")
            && msg.contains("in user/fail")
            && msg.contains("in user/caller"),
        "{msg}"
    );
}

#[test]
fn malformed_forms_and_runtime_errors_are_recoverable() {
    let mut image = Image::new();
    for text in [
        "(fn (x & y z) x)",
        "(let ((a 1) (a 2)) a)",
        "(if 1)",
        ",x",
        "`(,@42)",
        "(+ 9223372036854775807 1)",
        "(/ -9223372036854775808 -1)",
        "(1 2)",
        "(set! missing 1)",
        "((fn (a) a))",
        "(+ \"a\" 2)",
        "(defmacro recursive () '(recursive)) (recursive)",
        "(defn f () (+ 1 (f))) (f)",
    ] {
        assert!(image.eval("test", text).is_err(), "{text}");
    }
    assert_eq!(eval(&mut image, "(+ 40 2)"), Value::int(42));
}

#[test]
fn native_functions_share_late_binding_and_errors() {
    let mut image = Image::new();
    image.register("host/greet", |args| {
        Ok(Value::string(&format!("hello {}", args[0])))
    });
    assert_eq!(
        eval(&mut image, "(defn greeting () (host/greet 7)) (greeting)"),
        Value::string("hello 7")
    );
    image.register("host/greet", |_| Err("offline".into()));
    assert_eq!(
        image.eval("test", "(greeting)").unwrap_err().message,
        "offline"
    );
}

#[test]
fn host_calls_rollback_and_guard_foreign_slot_indices() {
    let mut image = Image::new();
    eval(&mut image, "(def x 42) (defn apply (f) (set! x 0) (f))");
    let foreign = eval(&mut Image::new(), "(def x 5) (fn () x)");
    let err = image.call("user/apply", &[foreign]).unwrap_err();
    assert!(err.message.contains("foreign global"));
    assert_eq!(eval(&mut image, "x"), Value::int(42));
}

#[test]
fn depth_limits_reject_pathological_syntax() {
    let mut image = Image::new();
    for n in [110, 150] {
        let text = format!("{}0{}", "(+ 1 ".repeat(n), ")".repeat(n));
        assert!(
            image
                .eval("nested", &text)
                .unwrap_err()
                .message
                .contains("nesting limit")
        );
    }
}

#[test]
fn transformers_are_first_class_and_accept_raw_syntax() {
    let mut image = Image::new();
    eval(
        &mut image,
        "(defmacro twice (x) `(+ ,x ,x)) (def expand (macro-function twice))",
    );
    eval(&mut image, "(defmacro twice (x) `(* ,x 2))");
    assert_eq!(
        eval(&mut image, "(list (expand 'n) ((macro-function twice) 'n))").to_string(),
        "((+ n n) (* n 2))"
    );
}

#[test]
fn active_frame_finishes_after_replacing_its_own_binding() {
    assert_eq!(
        result("(defn f () (set! f (fn () 9)) (+ 1 (f))) (list (f) (f))"),
        "(10 9)"
    );
}

#[test]
fn tail_loops_cannot_overflow_the_native_stack_with_nested_values() {
    let mut image = Image::new();
    for value in ["(list x)", "(fn () x)", "`(,x)"] {
        let batch = format!("(defn grow (x) (grow {value})) (grow nil)");
        assert_eq!(
            image.eval("deep", &batch).unwrap_err().message,
            "value nesting limit exceeded"
        );
    }
}

#[test]
fn composable_html_escapes_at_the_render_boundary() {
    let mut image = Image::new();
    let result = image
        .eval_strict(
            "components",
            r#"
        (defcomponent badge (label) (element strong label))
        (defcomponent card (name) (element h2 name) (badge "A&B") nil)
        (html/render (card "<script>"))
    "#,
        )
        .unwrap();
    assert_eq!(
        result.as_str(),
        Some("<h2>&lt;script&gt;</h2><strong>A&amp;B</strong>")
    );
    for bad in [
        "(html/render (element script 1))",
        "(html/render (list \"p\" 1))",
    ] {
        assert!(image.eval("bad", bad).is_err());
    }
    assert_eq!(
        image
            .eval(
                "sequences",
                "(seq/map (fn (n) (* n n)) (seq/filter (fn (n) (>= n 2)) '(1 2 3)))"
            )
            .unwrap()
            .to_string(),
        "(4 9)"
    );
}

#[test]
fn integer_calls_preserve_overflow_errors_and_rebinding() {
    let mut image = Image::new();
    eval(
        &mut image,
        "(defn step (x) (+ x 1)) (defn zero (x) (= x 0))",
    );
    let mut fork = image.clone();
    for n in [0, -7, i64::MAX - 1] {
        assert_eq!(
            image.call("user/step", &[Value::int(n)]).unwrap(),
            Value::int(n + 1)
        );
    }
    assert_eq!(
        image.call("user/zero", &[Value::string("0")]).unwrap(),
        Value::boolean(false)
    );
    for (bad, message) in [
        (Value::int(i64::MAX), "integer overflow"),
        (Value::nil(), "expected integer"),
    ] {
        let e = image.call("user/step", &[bad]).unwrap_err().to_string();
        assert!(e.contains(message) && e.contains("test.lisp"), "{e}");
    }
    image.register("core/+", |_| Ok(Value::int(8)));
    assert_eq!(
        image.call("user/step", &[Value::int(0)]).unwrap(),
        Value::int(8)
    );
    assert_eq!(
        fork.call("user/step", &[Value::int(0)]).unwrap(),
        Value::int(1)
    );
    image.bind("core/+", Value::nil());
    assert!(image.call("user/step", &[Value::int(1)]).is_err());
}

#[test]
fn tail_loop_rechecks_the_closure_and_rotates_arguments() {
    assert_eq!(
        result(
            "(defn rotate (n x y) (if (= n 0) (list x y)
        (let ((left y) (right x)) (rotate (- n 1) left right)))) (rotate 10001 1 2)"
        ),
        "(2 1)"
    );
    assert_eq!(
        result(
            "(defn make (n) (fn (x) (if (= x 0) n (do (set! go (make (+ n 1))) (go (- x 1))))))
        (def go (make 0)) (go 99)"
        ),
        "99"
    );
}

#[test]
fn strict_load_dependencies_follow_execution_and_forks() {
    let mut image = Image::new();
    image.bind("user/state", Value::int(1));
    image
        .eval_strict("load", "(defonce state 0) (defn fetch () state)")
        .unwrap();
    assert_eq!(image.call("user/fetch", &[]).unwrap(), Value::int(1));
    assert!(!image.used_during_load("user/state"));
    let mut fork = image.clone();
    fork.eval_strict("next", "(def copy (fetch))").unwrap();
    assert!(fork.used_during_load("user/state"));
    assert!(!image.used_during_load("user/state"));
    assert!(image.lookup("user/copy").is_none());
    image.eval_strict("write", "(set! state 1)").unwrap();
    assert!(image.used_during_load("user/state"));
}
