use lisp_rs::{Image, Value};
use std::{hint::black_box, time::Instant};

fn measure(label: &str, iterations: u32, mut work: impl FnMut() -> Value) {
    for _ in 0..10 {
        black_box(work());
    }
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(work());
    }
    println!(
        "{label}: {:?}/iteration ({iterations} iterations)",
        start.elapsed() / iterations
    );
}

fn main() {
    let mut image = Image::new();
    image
        .eval(
            "bench",
            "
        (defn step (x) (+ x 1))
        (defn run (n) (if (= n 0) n (run (- n 1))))",
        )
        .unwrap();
    measure("host call", 100_000, || {
        image.call("user/step", &[Value::int(1)]).unwrap()
    });
    measure("1,000 tail calls", 500, || {
        image.call("user/run", &[Value::int(1000)]).unwrap()
    });
    measure("read, expand, compile and replace", 10_000, || {
        image
            .eval("bench", black_box("(defn step (x) (+ x 2))"))
            .unwrap()
    });
}
