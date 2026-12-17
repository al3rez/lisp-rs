//! Bounded, process-local Prometheus metrics. No paths, source, customer data
//! or other user-controlled labels enter the sample set.
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Counter(AtomicU64);
impl Counter {
    pub fn inc(&self) {
        self.0.fetch_add(1, Relaxed);
    }
    fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

const BOUNDS_US: [u64; 11] = [
    100, 250, 500, 1000, 2500, 5000, 10000, 50000, 100000, 500000, 2000000,
];

#[derive(Default)]
pub struct Histogram {
    bins: [Counter; BOUNDS_US.len() + 1],
    micros: AtomicU64,
}

impl Histogram {
    pub fn observe(&self, elapsed: Duration) {
        let micros = elapsed.as_micros() as u64;
        self.micros.fetch_add(micros, Relaxed);
        self.bins[BOUNDS_US.partition_point(|&bound| bound < micros)].inc();
    }
    fn render(&self, name: &str, help: &str, out: &mut String) {
        writeln!(out, "# HELP {name} {help}\n# TYPE {name} histogram").unwrap();
        let mut total = 0;
        for (bin, bound) in self.bins.iter().zip(BOUNDS_US) {
            total += bin.get();
            writeln!(
                out,
                "{name}_bucket{{le=\"{}\"}} {total}",
                bound as f64 / 1e6
            )
            .unwrap();
        }
        total += self.bins.last().unwrap().get();
        writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {total}").unwrap();
        writeln!(out, "{name}_sum {}", self.micros.load(Relaxed) as f64 / 1e6).unwrap();
        writeln!(out, "{name}_count {total}").unwrap();
    }
}

#[derive(Default)]
pub struct Metrics {
    start: std::sync::OnceLock<Instant>,
    pub version: AtomicU64,
    pub published: Counter,
    pub rejected: Counter,
    pub publication_time: Histogram,
    pub saturated: Counter,
    pub queue_full: Counter,
    pub transport_errors: Counter,
    pub timeouts: Counter,
    pub accept_errors: Counter,
    pub db_errors: Counter,
    pub interrupts: Counter,
    pub probes_failed: Counter,
    responses: [Counter; 3],
    unauthorized: Counter,
    latency: Histogram,
}

impl Metrics {
    pub fn new(version: u64) -> Self {
        Self {
            start: Instant::now().into(),
            version: AtomicU64::new(version),
            ..Self::default()
        }
    }

    pub fn response(&self, status: u16, elapsed: Duration) {
        self.responses[match status {
            200..=399 => 0,
            400..=499 => 1,
            _ => 2,
        }]
        .inc();
        if status == 401 {
            self.unauthorized.inc();
        }
        self.latency.observe(elapsed);
    }

    pub fn render(&self, depth: usize) -> String {
        let mut out = String::with_capacity(4800);
        for (name, kind, help, value) in [
            (
                "uptime_seconds",
                "gauge",
                "Seconds since the network service started.",
                self.start.get_or_init(Instant::now).elapsed().as_secs(),
            ),
            (
                "release_version",
                "gauge",
                "Current committed release, or zero in development mode.",
                self.version.load(Relaxed),
            ),
            (
                "queue_depth",
                "gauge",
                "Image jobs waiting for dispatch.",
                depth as u64,
            ),
            (
                "releases_total",
                "counter",
                "Successful publications including rollbacks.",
                self.published.get(),
            ),
            (
                "release_failures_total",
                "counter",
                "Rejected or failed publications and rollbacks.",
                self.rejected.get(),
            ),
            (
                "connections_refused_total",
                "counter",
                "Connections dropped at the HTTP or control concurrency limit.",
                self.saturated.get(),
            ),
            (
                "queue_overflows_total",
                "counter",
                "Jobs refused by the bounded queue.",
                self.queue_full.get(),
            ),
            (
                "http_unauthorized_total",
                "counter",
                "HTTP requests rejected for invalid or missing credentials.",
                self.unauthorized.get(),
            ),
            (
                "http_transport_errors_total",
                "counter",
                "HTTP protocol or transport errors.",
                self.transport_errors.get(),
            ),
            (
                "http_timeouts_total",
                "counter",
                "HTTP header or connection deadline expirations.",
                self.timeouts.get(),
            ),
            (
                "accept_errors_total",
                "counter",
                "HTTP and control listener accept failures.",
                self.accept_errors.get(),
            ),
            (
                "db_errors_total",
                "counter",
                "SQLite or storage failures reported during image operations.",
                self.db_errors.get(),
            ),
            (
                "interrupts_total",
                "counter",
                "Cancellation requests from the owner socket.",
                self.interrupts.get(),
            ),
            (
                "probe_failures_total",
                "counter",
                "Failed readiness checks in the image owner.",
                self.probes_failed.get(),
            ),
        ] {
            writeln!(
                out,
                "# HELP lisp_{name} {help}\n# TYPE lisp_{name} {kind}\nlisp_{name} {value}"
            )
            .unwrap();
        }
        writeln!(out, "# HELP lisp_http_responses_total Completed handler responses by status class.\n# TYPE lisp_http_responses_total counter").unwrap();
        for (counter, class) in self.responses.iter().zip(["2xx", "4xx", "5xx"]) {
            writeln!(
                out,
                "lisp_http_responses_total{{class=\"{class}\"}} {}",
                counter.get()
            )
            .unwrap();
        }
        self.latency.render(
            "lisp_http_request_seconds",
            "HTTP body, queue and image time before response transmission.",
            &mut out,
        );
        self.publication_time.render(
            "lisp_publication_seconds",
            "Image publication and rollback execution time including failures.",
            &mut out,
        );
        out
    }
}
