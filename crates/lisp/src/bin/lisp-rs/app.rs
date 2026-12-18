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
pub(super) const STATE: &str = "user/state";
const ENTRY: &str = "user/request";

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

pub(super) fn build(source: &str, version: i64, state: Option<&Value>, interrupt: Interrupt) -> Result<Image> {
    let mut image = Image::with_interrupt(interrupt);
    if let Some(data) = state {
        image.bind(STATE, data.clone());
    }
    image.eval_strict(&format!("<release:{version}>"), source)?;
    if !image.accepts(ENTRY, 3) || !image.accepts("user/check", 0) {
        return Err("expected (defn request (method path body) ...) and (defn check () ...)".into());
    }
    let next = image.lookup(STATE).ok_or("missing (defonce state ...)")?;
    fail_if!(state.is_some_and(|old| next != old), "release attempted to replace persisted state");
    next.to_json()?;
    checked(image)
}

fn checked(mut image: Image) -> Result<Image> {
    fail_if!(
        image.call_restricted("user/check", &[], &[])? != Value::boolean(true),
        "release check did not return true"
    );
    Ok(image)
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
        match storage::command(&self.db, batch).map_err(storage::local)? {
            Probe => self.probe(),
            Status => {
                let oldest = self.db.query_row("SELECT MIN(version) FROM releases", [], |r| r.get::<_, i64>(0))?;
                Ok(serde_json::json!({
                    "version": self.version, "oldest": oldest,
                    "requests": self.requests, "errors": self.errors,
                })
                .to_string())
            }
            Publish(expected, code) => self.publish(expected, &code),
            Snapshot(name) => self.snapshot(name),
        }
    }

    fn snapshot(&self, name: &str) -> Result<String> {
        let path = storage::snapshot_path(&self.dir, name)?;
        storage::snapshot(&self.db, &path, storage::validate)?;
        Ok(path.display().to_string())
    }

    fn publish(&mut self, expected: i64, code: &str) -> Result<String> {
        let version = storage::next_version(self.version, expected).map_err(storage::local)?;
        let candidate = build(code, version, self.image.lookup(STATE), self.interrupt())?;
        self.check_storage()?;
        storage::publish(&mut self.db, expected, version, code, None).map_err(storage::local)?;
        self.image = candidate;
        self.version = version;
        self.source = code.to_owned();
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
        let (reply, update) = evaluate(&mut self.image, &self.source, self.version, request)?;
        let Some((candidate, data)) = update else { return Ok(reply) };
        self.check_storage()?;
        let mut save = self.db.prepare_cached("UPDATE live SET state=? WHERE id=1 AND version=?")?;
        fail_if!(save.execute(params![data, self.version])? != 1, "externally changed database");
        self.image = candidate;
        Ok(reply)
    }
}

// Both persistence backends validate the same candidate before committing.
// A caller must discard it on conflict, rejection or an ambiguous commit.
pub(super) type Evaluation = (Reply, Option<(Image, String)>);
pub(super) fn evaluate(image: &mut Image, source: &str, version: i64, request: Http) -> Result<Evaluation> {
    let body = match request.body.as_str() {
        "" => Value::nil(),
        json => match Value::from_json(json) {
            Ok(value) => value,
            Err(_) => return Ok((Reply::text(400, "invalid JSON"), None)),
        },
    };
    let args = [Value::string(&request.method), Value::string(&request.path), body];
    if request.method == "GET" {
        let value = image.call_restricted(ENTRY, &args, &[])?;
        return Ok((Reply::decode(value)?, None));
    }

    let mut fork = image.clone();
    let reply = Reply::decode(fork.call_restricted(ENTRY, &args, &[STATE])?)?;
    if !(200..300).contains(&reply.status) || fork.lookup(STATE) == image.lookup(STATE) {
        return Ok((reply, None));
    }
    let data = fork.lookup(STATE).ok_or("missing state")?.to_json()?;
    let state = Value::from_json(&data)?;
    // Only initializer execution can capture a value from the previous boot.
    // Always validate the canonical JSON state before the SQLite commit.
    let candidate = if fork.used_during_load(STATE) {
        build(source, version, Some(&state), image.interrupt())?
    } else {
        fork.bind(STATE, state);
        checked(fork)?
    };
    Ok((reply, Some((candidate, data))))
}
