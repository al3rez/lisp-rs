//! Publish only complete files. Staging happens on the destination filesystem.
//! A hard link installs the verified bytes without overwriting any existing path.
use super::app::{Result, STATE, build, private_dir};
use lisp_rs::{Image, Interrupt, Value};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    time::Duration,
};

pub struct Loaded {
    pub version: i64,
    pub source: String,
    pub image: Image,
}

fn parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

pub(super) fn stage(dir: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(".image-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(dir.canonicalize()?)
}

pub(super) fn install(staged: &Path, dest: &Path) -> io::Result<()> {
    fs::set_permissions(staged, fs::Permissions::from_mode(0o600))?;
    File::open(staged)?.sync_all()?;
    fs::hard_link(staged, dest)?;
    File::open(parent(dest))?.sync_all()
}

type DbError = Box<dyn std::error::Error + Send + Sync>;
pub type DbResult<T> = std::result::Result<T, DbError>;

// The single-threaded image also reports Lisp errors with Rc-backed spans.
pub fn local(error: DbError) -> Box<dyn std::error::Error> {
    error
}

// A rollback publishes historical source as a new release, with the same
// stale-version guard, build checks and transaction as a normal publication.
pub enum Command<'a> {
    Probe,
    Status,
    Snapshot(&'a str),
    Publish(i64, std::borrow::Cow<'a, str>),
}

pub fn command<'a>(db: &Connection, batch: &'a str) -> DbResult<Command<'a>> {
    use Command::*;
    let (command, source) = batch.split_once('\n').unwrap_or((batch, ""));
    Ok(match command.split_ascii_whitespace().collect::<Vec<_>>().as_slice() {
        ["LISP/1", "PROBE"] => Probe,
        ["LISP/1", "STATUS"] => Status,
        ["LISP/1", "SNAPSHOT", name] => Snapshot(name),
        ["LISP/1", "PUBLISH", expected] => Publish(expected.parse()?, source.into()),
        ["LISP/1", "ROLLBACK", expected, target] => {
            let code: String =
                db.query_row("SELECT source FROM releases WHERE version=?", [target.parse::<i64>()?], |r| r.get(0))?;
            Publish(expected.parse()?, code.into())
        }
        _ => return Err("expected LISP/1 STATUS, PROBE, PUBLISH, ROLLBACK or SNAPSHOT".into()),
    })
}

pub fn next_version(current: i64, expected: i64) -> DbResult<i64> {
    fail_if!(expected != current, format!("stale release, current version is {current}"));
    current.checked_add(1).ok_or_else(|| "release counter exhausted".into())
}

pub fn check_volume(dir: &Path) -> io::Result<()> {
    let volume = rustix::fs::statvfs(dir)?;
    fail_if!(
        volume.f_bavail == 0 || volume.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY),
        io::Error::other("database volume is full or read-only")
    );
    Ok(())
}

pub fn existing(file: &Path, mode: OpenFlags) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(file, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_millis(500))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
    Ok(db)
}

pub fn check(db: &Connection, expected: i64) -> DbResult<()> {
    let schema: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    fail_if!(schema != expected, format!("unsupported database version {schema}"));
    let integrity: String = db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    fail_if!(
        integrity != "ok" || db.prepare("PRAGMA foreign_key_check")?.exists([])?,
        "database integrity check failed"
    );
    Ok(())
}

// Both services retain the same 32-version release history. Bazaar uses
// Unix seconds while the application schema defaults to CURRENT_TIMESTAMP.
pub fn publish(db: &mut Connection, expected: i64, version: i64, source: &str, created: Option<i64>) -> DbResult<()> {
    let tx = db.transaction()?;
    if let Some(now) = created {
        tx.execute(
            "INSERT INTO releases(version,source,created) VALUES(?,?,?)",
            rusqlite::params![version, source, now],
        )?;
    } else {
        tx.execute("INSERT INTO releases(version,source) VALUES(?,?)", (version, source))?;
    }
    if tx.execute("UPDATE live SET version=? WHERE id=1 AND version=?", [version, expected])? != 1 {
        return Err("stale release: externally changed database".into());
    }
    tx.execute("DELETE FROM releases WHERE version <= ?", [version - 32])?;
    tx.commit()?;
    Ok(())
}

fn load(db: &Connection) -> Result<Loaded> {
    check(db, 1).map_err(local)?;
    let (version, source, encoded): (i64, String, String) =
        db.query_row("SELECT version,source,state FROM live JOIN releases USING(version) WHERE id=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let (first, last, count): (i64, i64, i64) =
        db.query_row("SELECT MIN(version),MAX(version),COUNT(*) FROM releases", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if version < 1 || last != version || count != version.min(32) || first != version - count + 1 {
        return Err("inconsistent release history".into());
    }
    let data = Value::from_json(&encoded)?;
    let image = build(&source, version, Some(&data), Interrupt::default())?;
    Ok(Loaded { version, source, image })
}

fn init(file: &Path, source: &str) -> Result<()> {
    let image = build(source, 1, None, Interrupt::default())?;
    let state = image.lookup(STATE).ok_or("missing state")?.to_json()?;
    let mut db = Connection::open(file)?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "
        PRAGMA user_version=1;
        CREATE TABLE releases(
            version INTEGER PRIMARY KEY, source TEXT NOT NULL,
            created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE live(
            id INTEGER PRIMARY KEY CHECK(id=1), version INTEGER NOT NULL REFERENCES releases(version),
            state TEXT NOT NULL);
    ",
    )?;
    tx.execute("INSERT INTO releases(version,source) VALUES(1,?)", [source])?;
    tx.execute("INSERT INTO live VALUES(1,1,?)", [state])?;
    tx.commit()?;
    load(&db)?;
    Ok(())
}

pub fn open(dir: &Path, seed: &str) -> Result<(Connection, Loaded)> {
    let file = dir.join("image.sqlite3");
    if !file.try_exists()? {
        if seed == "-"
            || ["write.token", "image.sqlite3-wal", "image.sqlite3-shm", "image.sqlite3-journal"]
                .iter()
                .any(|name| dir.join(name).symlink_metadata().is_ok())
        {
            return Err("missing database, restore the instance from a verified backup".into());
        }
        let tmp = stage(dir)?;
        let staged = tmp.path().join("seed.sqlite3");
        init(&staged, &super::read_source(seed)?)?;
        install(&staged, &file)?;
    }
    let db = existing(&file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let loaded = load(&db)?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    enable_wal(&db).map_err(local)?;
    Ok((db, loaded))
}

pub fn enable_wal(db: &Connection) -> DbResult<()> {
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    fail_if!(mode != "wal", "SQLite WAL unavailable");
    db.execute_batch("PRAGMA synchronous=FULL;")?;
    Ok(())
}

fn checksum(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

pub fn snapshot_path(dir: &Path, name: &str) -> std::result::Result<std::path::PathBuf, &'static str> {
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("invalid snapshot name");
    }
    Ok(dir.join(format!("snapshot-{name}.sqlite3")))
}

pub fn validate(file: &Path) -> Result<i64> {
    let db = existing(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(load(&db)?.version)
}

/// VACUUM INTO captures a consistent view, including committed WAL pages.
/// Validate the isolated copy without consulting the source WAL again.
pub fn snapshot(db: &Connection, output: &Path, validate: impl FnOnce(&Path) -> Result<i64>) -> Result<(i64, String)> {
    let dir = parent(output);
    private_dir(dir)?;
    fail_if!(output.try_exists()?, "snapshot already exists");
    let tmp = stage(dir)?;
    let file = tmp.path().join("backup.sqlite3");
    db.execute("VACUUM INTO ?", [file.to_str().ok_or("non UTF-8 directory")?])?;
    let version = validate(&file)?;
    let digest = checksum(&file)?;
    install(&file, output)?;
    Ok((version, digest))
}

pub fn backup(dir: &Path, output: &Path) -> Result<()> {
    private_dir(dir)?;
    let db = existing(&dir.canonicalize()?.join("image.sqlite3"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (version, sha256) = snapshot(&db, output, validate)?;
    println!("{}", serde_json::json!({"version":version,"sha256":sha256}));
    Ok(())
}

/// Never execute release code from an archive before verifying the operator's
/// expected digest. Open only our staged copy, with no adjacent journal files.
pub fn restore(archive: &Path, expected: &str, dest: Option<&Path>) -> Result<()> {
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected the 64-character SHA-256 digest from a trusted backup record".into());
    }
    if let Some(path) = dest
        && path.try_exists()?
    {
        return Err("restore requires a new directory".into());
    }
    let tmp = match dest {
        Some(path) => stage(parent(path))?,
        None => stage(&std::env::temp_dir())?,
    };
    let staged = tmp.path().join("copy.sqlite3");
    let mut input = File::open(archive)?;
    fail_if!(!input.metadata()?.is_file(), "expected a backup file");
    io::copy(&mut input, &mut File::create(&staged)?)?;
    fail_if!(!checksum(&staged)?.eq_ignore_ascii_case(expected), "backup checksum mismatch");
    let version = validate(&staged)?;
    if let Some(path) = dest {
        fs::DirBuilder::new().mode(0o700).create(path)?;
        if let Err(e) = install(&staged, &path.join("image.sqlite3")) {
            let _ = fs::remove_dir(path); // only succeeds if still empty
            return Err(e.into());
        }
        File::open(parent(path))?.sync_all()?;
    }
    println!("{}", serde_json::json!({"version":version,"sha256":expected}));
    Ok(())
}
