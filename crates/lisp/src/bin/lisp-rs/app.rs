//! A durable single-writer application. Only the image owner touches SQLite.
//! Build replacements off to the side and make the database commit the
//! publication boundary. A crash after commit recovers the published version.
use super::metrics::Metrics;
use super::server::{Http, Reply};
use lisp_rs::{Image, Interrupt, Value};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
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
    if !meta.is_dir()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err(io::Error::other(
            "use a private directory owned by this user (mode 0700)",
        ));
    }
    Ok(())
}

fn token(dir: &Path) -> Result<String> {
    let path = dir.join("write.token");
    if !path.try_exists()? {
        let mut bytes = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        for b in bytes {
            write!(file, "{b:02x}")?;
        }
        file.as_file().sync_all()?;
        file.persist_noclobber(&path)?;
        File::open(dir)?.sync_all()?;
    }
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.len() != 64 {
        return Err("write.token must be a private file containing 64 hex digits".into());
    }
    let value = fs::read_to_string(path)?;
    if !value.bytes().all(|x| x.is_ascii_hexdigit()) {
        return Err("invalid write.token".into());
    }
    Ok(value)
}

pub(super) fn build(
    source: &str,
    version: i64,
    state: Option<&Value>,
    interrupt: Interrupt,
) -> Result<Image> {
    let mut image = Image::with_interrupt(interrupt);
    if let Some(data) = state {
        image.bind(STATE, data.clone());
    }
    image.eval_strict(&format!("<release:{version}>"), source)?;
    if !image.accepts(ENTRY, 3) || !image.accepts("user/check", 0) {
        return Err(
            "expected (defn request (method path body) ...) and (defn check () ...)".into(),
        );
    }
    let next = image.lookup(STATE).ok_or("missing (defonce state ...)")?;
    if state.is_some_and(|old| next != old) {
        return Err("release attempted to replace persisted state".into());
    }
    next.to_json()?;
    if image.call_restricted("user/check", &[], &[])? != Value::boolean(true) {
        return Err("release check did not return true".into());
    }
    Ok(image)
}

impl App {
    pub fn open(seed: &str, dir: &Path) -> Result<(Self, String)> {
        if seed == "-" && !dir.join("image.sqlite3").try_exists()? {
            return Err("missing database, restore the instance from a verified backup".into());
        }
        if !dir.try_exists()? {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        private_dir(dir)?;
        let dir = fs::canonicalize(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(dir.join("owner.lock"))?;
        lock.try_lock()
            .map_err(|_| "application directory already locked")?;
        let (
            db,
            super::storage::Loaded {
                version,
                image,
                source,
            },
        ) = super::storage::open(&dir, seed)?;
        let secret = token(&dir)?;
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
        if (file.dev(), file.ino()) != self.identity {
            return Err(io::Error::other("database identity changed").into());
        }
        Ok(())
    }

    fn probe(&mut self) -> Result<String> {
        self.check_storage()?;
        // SQLite can still take a writer lock on a completely full volume.
        let volume = rustix::fs::statvfs(&self.dir).map_err(io::Error::from)?;
        if volume.f_bavail == 0
            || volume
                .f_flag
                .contains(rustix::fs::StatVfsMountFlags::RDONLY)
        {
            return Err(io::Error::other("database volume is full or read-only").into());
        }
        let encoded = self.image.lookup(STATE).ok_or("missing state")?.to_json()?;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let matches = tx
            .prepare(
                "SELECT 1 FROM live JOIN releases USING(version)
              WHERE id=1 AND version=? AND source=? AND state=?",
            )?
            .exists(params![self.version, self.source, encoded])?;
        tx.rollback()?;
        if !matches {
            return Err("database and running image disagree".into());
        }
        if self.image.call_restricted("user/check", &[], &[])? != Value::boolean(true) {
            return Err("application check failed".into());
        }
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
                    metrics
                        .version
                        .store(self.version as u64, std::sync::atomic::Ordering::Relaxed);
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
        let (command, source) = batch.split_once('\n').unwrap_or((batch, ""));
        let words: Vec<_> = command.split_ascii_whitespace().collect();
        match words.as_slice() {
            ["LISP/1", "PROBE"] => self.probe(),
            ["LISP/1", "STATUS"] => {
                let oldest = self
                    .db
                    .query_row("SELECT MIN(version) FROM releases", [], |r| {
                        r.get::<_, i64>(0)
                    })?;
                Ok(serde_json::json!({
                    "version": self.version, "oldest": oldest,
                    "requests": self.requests, "errors": self.errors,
                })
                .to_string())
            }
            ["LISP/1", "PUBLISH", expected] => self.publish(expected.parse()?, source),
            ["LISP/1", "ROLLBACK", expected, target] => {
                let code: String = self.db.query_row(
                    "SELECT source FROM releases WHERE version=?",
                    [target.parse::<i64>()?],
                    |r| r.get(0),
                )?;
                self.publish(expected.parse()?, &code)
            }
            ["LISP/1", "SNAPSHOT", name] => self.snapshot(name),
            _ => Err(
                "expected LISP/1 STATUS, PROBE, METRICS, CANCEL, PUBLISH, ROLLBACK or SNAPSHOT"
                    .into(),
            ),
        }
    }

    fn snapshot(&self, name: &str) -> Result<String> {
        if name.is_empty()
            || name.len() > 64
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("invalid snapshot name".into());
        }
        let path = self.dir.join(format!("snapshot-{name}.sqlite3"));
        super::storage::snapshot(&self.db, &path)?;
        Ok(path.display().to_string())
    }

    fn publish(&mut self, expected: i64, code: &str) -> Result<String> {
        if expected != self.version {
            return Err(format!("stale release, current version is {}", self.version).into());
        }
        let version = self
            .version
            .checked_add(1)
            .ok_or("release counter exhausted")?;
        let candidate = build(code, version, self.image.lookup(STATE), self.interrupt())?;
        self.check_storage()?;
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO releases(version,source) VALUES(?,?)",
            params![version, code],
        )?;
        if tx.execute(
            "UPDATE live SET version=? WHERE id=1 AND version=?",
            params![version, expected],
        )? != 1
        {
            return Err("externally changed database".into());
        }
        tx.execute("DELETE FROM releases WHERE version <= ?", [version - 32])?;
        tx.commit()?;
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
                eprintln!(
                    "event=request_failed version={} request={} reason={reason}",
                    self.version, self.requests
                );
                Reply::text(500, "handler failed")
            }
        };
        if reply.status >= 500 {
            self.errors += 1;
        }
        reply
    }

    fn request(&mut self, request: Http) -> Result<Reply> {
        let write = request.method != "GET";
        let body = if request.body.is_empty() {
            Value::nil()
        } else {
            match Value::from_json(&request.body) {
                Ok(value) => value,
                Err(_) => return Ok(Reply::text(400, "invalid JSON")),
            }
        };
        let args = [
            Value::string(&request.method),
            Value::string(&request.path),
            body,
        ];
        if !write {
            return Ok(Reply::decode(self.image.call_restricted(
                ENTRY,
                &args,
                &[],
            )?)?);
        }
        // Immutable code and data are shared. Discard the fork on any error,
        // invalid response, non-success status, or persistence failure.
        let mut fork = self.image.clone();
        let value = fork.call_restricted(ENTRY, &args, &[STATE])?;
        let reply = Reply::decode(value)?;
        if (200..300).contains(&reply.status) && fork.lookup(STATE) != self.image.lookup(STATE) {
            let data = fork.lookup(STATE).ok_or("missing state")?.to_json()?;
            // Use the exact recovery path. A successful handler must never
            // commit a state that prevents the next boot or fails its check.
            let recovered = build(
                &self.source,
                self.version,
                Some(&Value::from_json(&data)?),
                self.interrupt(),
            )?;
            self.check_storage()?;
            if self.db.execute(
                "UPDATE live SET state=? WHERE id=1 AND version=?",
                params![data, self.version],
            )? != 1
            {
                return Err("externally changed database".into());
            }
            self.image = recovered;
        }
        Ok(reply)
    }
}
