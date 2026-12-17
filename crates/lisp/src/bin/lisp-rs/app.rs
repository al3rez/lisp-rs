//! A durable single-writer application. Only the image owner touches SQLite.
//! Build replacements off to the side and make the database commit the
//! publication boundary. A crash after commit recovers the published version.
use super::server::{Http, Reply};
use lisp_rs::{Image, Interrupt, Value};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const STATE: &str = "user/state";
const ENTRY: &str = "user/request";

pub struct App {
    db: Connection,
    dir: PathBuf,
    _lock: File,
    image: Image,
    version: i64,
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
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        for b in bytes {
            write!(file, "{b:02x}")?;
        }
        file.sync_all()?;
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

fn build(source: &str, version: i64, state: Option<&Value>, interrupt: Interrupt) -> Result<Image> {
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
        let secret = token(&dir)?;
        let file = dir.join("image.sqlite3");
        let mut db = Connection::open(&file)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        let schema: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if schema > 1 {
            return Err(format!("unsupported database version {schema}").into());
        }
        db.busy_timeout(std::time::Duration::from_millis(500))?;
        db.execute_batch("
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=FULL;
            PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS releases(
                version INTEGER PRIMARY KEY, source TEXT NOT NULL,
                created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
            CREATE TABLE IF NOT EXISTS live(
                id INTEGER PRIMARY KEY CHECK(id=1), version INTEGER NOT NULL REFERENCES releases(version),
                state TEXT NOT NULL);
        ")?;
        if schema == 0 {
            db.pragma_update(None, "user_version", 1)?;
        }
        let integrity: String = db.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if integrity != "ok" {
            return Err("database integrity check failed".into());
        }
        let saved = db
            .query_row(
                "SELECT version,source,state FROM live JOIN releases USING(version) WHERE id=1",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let (version, image, source) = if let Some((version, code, encoded)) = saved {
            let state = Value::from_json(&encoded)?;
            (
                version,
                build(&code, version, Some(&state), Interrupt::default())?,
                code,
            )
        } else {
            if seed == "-" {
                return Err("empty database requires a seed file".into());
            }
            let source = super::read_source(seed)?;
            let image = build(&source, 1, None, Interrupt::default())?;
            let data = image.lookup(STATE).unwrap().to_json()?;
            let image = build(
                &source,
                1,
                Some(&Value::from_json(&data)?),
                Interrupt::default(),
            )?;
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO releases(version,source) VALUES(1,?)",
                [&source],
            )?;
            tx.execute("INSERT INTO live VALUES(1,1,?)", [data])?;
            tx.commit()?;
            (1, image, source)
        };
        Ok((
            Self {
                db,
                dir,
                _lock: lock,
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

    pub fn control(&mut self, batch: &str) -> Result<String> {
        let (command, source) = batch.split_once('\n').unwrap_or((batch, ""));
        let words: Vec<_> = command.split_ascii_whitespace().collect();
        match words.as_slice() {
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
            _ => Err("expected LISP/1 STATUS, PUBLISH, ROLLBACK or SNAPSHOT".into()),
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
        if path.try_exists()? {
            return Err("snapshot already exists".into());
        }
        let tmp = self.dir.join(format!(".snapshot-{name}.tmp"));
        self.db.execute(
            "VACUUM INTO ?",
            [tmp.to_str().ok_or("non UTF-8 directory")?],
        )?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        File::open(&tmp)?.sync_all()?;
        fs::rename(tmp, &path)?;
        File::open(&self.dir)?.sync_all()?;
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

    pub fn handle(&mut self, request: Http) -> Reply {
        self.requests += 1;
        let reply = match self.request(request) {
            Ok(reply) => reply,
            Err(_) => {
                // Avoid writing user-controlled error messages and request bodies to logs.
                eprintln!(
                    "event=request_failed version={} request={}",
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
