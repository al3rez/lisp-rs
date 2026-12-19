//! A durable single-writer application. Only the image owner touches SQLite.
//! Build replacements off to the side and make the database commit the
//! publication boundary. A crash after commit recovers the published version.
use super::metrics::Metrics;
use super::server::{Http, Reply};
use super::storage;
use lisp_rs::{Image, Interrupt, Value};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(super) use lisp_rs::app::{STATE, build, evaluate};

pub struct App {
    db: Connection,
    dir: PathBuf,
    _lock: File,
    image: Image,
    pub version: i64,
    identity: (u64, u64),
    source: String,
    requests: u64,
    errors: u64,
    live_edits: bool,
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other("use a private directory owned by this user (mode 0700)"));
    }
    Ok(())
}

pub fn lock_instance(dir: &Path) -> Result<(PathBuf, File)> {
    if !dir.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    private_dir(dir)?;
    let dir = fs::canonicalize(dir)?;
    let lock = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(dir.join("owner.lock"))?;
    lock.try_lock().map_err(|_| "application directory already locked")?;
    Ok((dir, lock))
}

// Install generated credentials atomically, including mock processor keys.
pub fn token(dir: &Path, name: &str, prefix: &str) -> storage::DbResult<String> {
    let path = dir.join(name);
    if !path.try_exists()? {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        write!(file, "{prefix}{}", super::random_token()?)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&path)?;
        File::open(dir)?.sync_all()?;
    }
    let meta = fs::symlink_metadata(&path)?;
    fail_if!(
        !meta.is_file() || meta.mode() & 0o077 != 0 || meta.len() != prefix.len() as u64 + 64,
        format!("{name} must be a private file containing {prefix} and 64 hex digits")
    );
    let value = fs::read_to_string(path)?;
    fail_if!(
        !value.strip_prefix(prefix).is_some_and(|s| s.bytes().all(|x| x.is_ascii_hexdigit())),
        format!("invalid {name}")
    );
    Ok(value)
}

impl App {
    pub fn open(seed: &str, dir: &Path) -> Result<(Self, String)> {
        if seed == "-" && !dir.join("image.sqlite3").try_exists()? {
            return Err("missing database, restore the instance from a verified backup".into());
        }
        let (dir, lock) = lock_instance(dir)?;
        let (db, storage::Loaded { version, image, source }) = storage::open(&dir, seed)?;
        let secret = token(&dir, "write.token", "").map_err(storage::local)?;
        let metadata = fs::symlink_metadata(dir.join("image.sqlite3"))?;
        Ok((
            Self {
                db,
                dir,
                _lock: lock,
                identity: (metadata.dev(), metadata.ino()),
                image,
                version,
                source,
                requests: 0,
                errors: 0,
                live_edits: false,
            },
            secret,
        ))
    }

    pub fn interrupt(&self) -> Interrupt {
        self.image.interrupt()
    }

    fn check_storage(&self) -> Result<()> {
        let file = fs::symlink_metadata(self.dir.join("image.sqlite3"))?;
        fail_if!((file.dev(), file.ino()) != self.identity, io::Error::other("database identity changed"));
        Ok(())
    }

    fn probe(&mut self) -> Result<String> {
        self.check_storage()?;
        // SQLite can still take a writer lock on a completely full volume.
        storage::check_volume(&self.dir)?;
        let encoded = self.image.lookup(STATE).ok_or("missing state")?.to_json()?;
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let matches = tx
            .prepare(
                "SELECT 1 FROM live JOIN releases USING(version)
              WHERE id=1 AND version=? AND source=? AND state=?",
            )?
            .exists(params![self.version, self.source, encoded])?;
        tx.rollback()?;
        fail_if!(!matches, "database and running image disagree");
        fail_if!(
            self.image.call_restricted("user/check", &[], &[])? != Value::boolean(true),
            "application check failed"
        );
        Ok(serde_json::json!({"ready":true,"version":self.version}).to_string())
    }

    pub fn control(&mut self, batch: &str, metrics: &Metrics) -> Result<String> {
        let command = batch.split_ascii_whitespace().nth(1);
        let start = std::time::Instant::now();
        let result = self.execute_control(batch);
        match command {
            Some("PUBLISH" | "ROLLBACK") => {
                metrics.publication_time.observe(start.elapsed());
                if result.is_ok() {
                    metrics.published.inc();
                    metrics.version.store(self.version as u64, std::sync::atomic::Ordering::Relaxed);
                } else {
                    metrics.rejected.inc();
                }
            }
            Some("PROBE") if result.is_err() => metrics.probes_failed.inc(),
            _ => {}
        }
        if let Err(e) = &result
            && (e.is::<rusqlite::Error>() || e.is::<io::Error>())
        {
            metrics.db_errors.inc();
        }
        result
    }

    fn execute_control(&mut self, batch: &str) -> Result<String> {
        use storage::Command::*;
        match storage::command(batch)? {
            Probe => self.probe(),
            Status => {
                let oldest = self.db.query_row("SELECT MIN(version) FROM releases", [], |r| r.get::<_, i64>(0))?;
                Ok(serde_json::json!({
                    "version": self.version, "oldest": oldest,
                    "requests": self.requests, "errors": self.errors,
                    "live_edits": self.live_edits,
                })
                .to_string())
            }
            Publish(expected, code) => self.publish(expected, code),
            Rollback(expected, target) => {
                self.publish(expected, &storage::historical_source(&self.db, target).map_err(storage::local)?)
            }
            Snapshot(name) => self.snapshot(name),
            Eval(source) => self.eval_live(source),
        }
    }

    fn eval_live(&mut self, source: &str) -> Result<String> {
        fail_if!(source.trim().is_empty(), "expected Lisp source after LISP/1 EVAL");
        let mut fork = self.image.clone();
        let value = fork.eval("<eval>", source)?;
        fail_if!(
            !fork.accepts("user/request", 3) || !fork.accepts("user/check", 0),
            "live evaluation must keep user/request and user/check callable"
        );
        fail_if!(fork.call_restricted("user/check", &[], &[])? != Value::boolean(true), "application check failed");
        let old = self.image.lookup(STATE).ok_or("missing state")?.to_json()?;
        let data = fork.lookup(STATE).ok_or("missing state")?.to_json()?;
        let state = Value::from_json(&data)?;
        if data != old {
            self.check_storage()?;
            let mut save = self.db.prepare_cached("UPDATE live SET state=? WHERE id=1 AND version=?")?;
            fail_if!(save.execute(params![data, self.version])? != 1, "externally changed database");
            fork.bind(STATE, state);
        }
        self.image = fork;
        self.live_edits = true;
        Ok(value.to_string())
    }

    fn snapshot(&self, name: &str) -> Result<String> {
        let path = storage::snapshot_path(&self.dir, name)?;
        storage::snapshot(&self.db, &path, storage::validate)?;
        Ok(path.display().to_string())
    }

    fn publish(&mut self, expected: i64, code: &str) -> Result<String> {
        let version = storage::next_version(self.version, expected)?;
        let candidate = build(code, version, self.image.lookup(STATE), self.interrupt())?;
        self.check_storage()?;
        storage::publish(&mut self.db, expected, version, code, None, |_| Ok(())).map_err(storage::local)?;
        self.image = candidate;
        self.version = version;
        self.source = code.to_owned();
        self.live_edits = false;
        eprintln!("event=publish version={version}");
        Ok(version.to_string())
    }

    pub fn handle(&mut self, request: Http, metrics: &Metrics) -> Reply {
        self.requests += 1;
        let reply = match self.request(request) {
            Ok(reply) => reply,
            Err(e) => {
                let reason = if e.is::<rusqlite::Error>() || e.is::<io::Error>() {
                    metrics.db_errors.inc();
                    "storage"
                } else if e.is::<lisp_rs::Error>() {
                    "evaluation"
                } else {
                    "contract"
                };
                // Avoid writing user-controlled error messages and request bodies to logs.
                eprintln!("event=request_failed version={} request={} reason={reason}", self.version, self.requests);
                Reply::text(500, "handler failed")
            }
        };
        if reply.status >= 500 {
            self.errors += 1;
        }
        reply
    }

    fn request(&mut self, request: Http) -> Result<Reply> {
        let (reply, update) = if self.live_edits {
            lisp_rs::app::evaluate_preserving_live(&mut self.image, &self.source, self.version, request)?
        } else {
            evaluate(&mut self.image, &self.source, self.version, request)?
        };
        let Some((candidate, data)) = update else { return Ok(reply.into()) };
        self.check_storage()?;
        let mut save = self.db.prepare_cached("UPDATE live SET state=? WHERE id=1 AND version=?")?;
        fail_if!(save.execute(params![data, self.version])? != 1, "externally changed database");
        self.image = candidate;
        Ok(reply.into())
    }
}
