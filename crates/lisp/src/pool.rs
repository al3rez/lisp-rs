//! Parallel calls to a trusted, read-only Lisp program. Images never cross
//! threads. Only bounded JSON messages and owned diagnostics do.
use crate::{Image, Value, value::MAX_WEIGHT};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
};

type Output = Result<String, String>;
struct Job {
    function: String,
    args: String,
    answer: mpsc::Sender<Output>,
}

/// A bounded set of OS threads for independent, CPU-intensive calls.
/// Use process isolation for workloads that need distinct memory limits.
pub struct ImagePool {
    jobs: Option<mpsc::SyncSender<Job>>,
    threads: Vec<JoinHandle<()>>,
}

impl ImagePool {
    /// Compile the same strict program once per worker before accepting calls.
    pub fn new(workers: usize, source: &str) -> Result<Self, String> {
        fail_if!(!(1..=32).contains(&workers), "expected 1 to 32 workers");
        fail_if!(source.len() > 1024 * 1024, "source exceeds 1 MiB");
        let (sender, receiver) = mpsc::sync_channel::<Job>(workers);
        let jobs = Arc::new(Mutex::new(receiver));
        let mut pool = Self { jobs: Some(sender), threads: Vec::with_capacity(workers) };
        let program: Arc<str> = Arc::from(source);
        let (ready, startup) = mpsc::channel();
        for id in 0..workers {
            let (jobs, source, ready) = (jobs.clone(), program.clone(), ready.clone());
            let worker = thread::Builder::new()
                .name(format!("lisp-{id}"))
                .stack_size(8 << 20)
                .spawn(move || {
                    let mut image = Image::new();
                    let result = image.eval_strict("<pool>", &source).map(|_| ()).map_err(|e| e.to_string());
                    let ok = result.is_ok();
                    if ready.send(result).is_err() || !ok {
                        return;
                    }
                    drop(ready);
                    loop {
                        // Release the receiver lock before evaluating the job.
                        let message = jobs.lock().unwrap().recv();
                        let Ok(job) = message else { break };
                        let output = Value::from_json(&job.args).and_then(|args| {
                            let values = args.as_list().ok_or("expected a JSON array of arguments")?;
                            image.call_restricted(&job.function, values, &[]).map_err(|e| e.to_string())?.to_json()
                        });
                        let _ = job.answer.send(output);
                    }
                })
                .map_err(|e| e.to_string())?;
            pool.threads.push(worker);
        }
        drop(ready);
        for _ in 0..workers {
            startup.recv().map_err(|_| "worker startup failed")??;
        }
        Ok(pool)
    }

    /// Replace all workers together. A compilation error leaves the old pool live.
    pub fn reload(&mut self, source: &str) -> Result<(), String> {
        *self = Self::new(self.threads.len(), source)?;
        Ok(())
    }

    /// Submit a qualified name and a JSON array. Concurrent callers share
    /// the workers. Reject queue overflow instead of accumulating jobs.
    pub fn call_json(&self, function: &str, args: &str) -> Output {
        fail_if!(function.len() > 4096 || args.len() > MAX_WEIGHT, "job too large");
        let (answer, result) = mpsc::channel();
        self.jobs
            .as_ref()
            .unwrap()
            .try_send(Job { function: function.into(), args: args.into(), answer })
            .map_err(|e| e.to_string())?;
        result.recv().map_err(|_| "worker stopped")?
    }
}

impl Drop for ImagePool {
    fn drop(&mut self) {
        drop(self.jobs.take());
        for worker in self.threads.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_calls_are_read_only_and_reload_as_a_unit() {
        assert!(ImagePool::new(0, "").is_err());
        let mut pool = ImagePool::new(3, "(def n 1) (defn f (x) (+ x n)) (defn bad () (set! n 9))").unwrap();
        assert!(pool.call_json("user/bad", "[]").is_err());
        assert!(pool.call_json("user/f", "{}").is_err());
        assert!(pool.reload("(defn f (x) (missing x))").is_err());
        thread::scope(|s| {
            for n in 0..3 {
                let pool = &pool;
                s.spawn(move || {
                    for _ in 0..100 {
                        assert_eq!(pool.call_json("user/f", &format!("[{n}]")).unwrap(), (n + 1).to_string());
                    }
                });
            }
        });
        pool.reload("(defn f (x) (+ x 2))").unwrap();
        assert_eq!(pool.call_json("user/f", "[40]").unwrap(), "42");
    }
}
