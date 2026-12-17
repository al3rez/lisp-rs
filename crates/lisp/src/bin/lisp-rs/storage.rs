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
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn stage(dir: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(".image-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(dir.canonicalize()?)
}

fn install(staged: &Path, dest: &Path) -> io::Result<()> {
    fs::set_permissions(staged, fs::Permissions::from_mode(0o600))?;
    File::open(staged)?.sync_all()?;
    fs::hard_link(staged, dest)?;
    File::open(parent(dest))?.sync_all()
}

fn existing(file: &Path, mode: OpenFlags) -> Result<Connection> {
    let db = Connection::open_with_flags(file, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_millis(500))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
    Ok(db)
}

fn load(db: &Connection) -> Result<Loaded> {
    let schema: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if schema != 1 {
        return Err(format!("unsupported database version {schema}").into());
    }
    let integrity: String = db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if integrity != "ok" || db.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err("database integrity check failed".into());
    }
    let (version, source, encoded): (i64, String, String) = db.query_row(
        "SELECT version,source,state FROM live JOIN releases USING(version) WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let (first, last, count): (i64, i64, i64) = db.query_row(
        "SELECT MIN(version),MAX(version),COUNT(*) FROM releases",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if version < 1 || last != version || count != version.min(32) || first != version - count + 1 {
        return Err("inconsistent release history".into());
    }
    let data = Value::from_json(&encoded)?;
    let image = build(&source, version, Some(&data), Interrupt::default())?;
    Ok(Loaded {
        version,
        source,
        image,
    })
}

fn init(file: &Path, source: &str) -> Result<()> {
    let image = build(source, 1, None, Interrupt::default())?;
    let state = image.lookup(STATE).ok_or("missing state")?.to_json()?;
    let mut db = Connection::open(file)?;
    let tx = db.transaction()?;
    tx.execute_batch("
        PRAGMA user_version=1;
        CREATE TABLE releases(
            version INTEGER PRIMARY KEY, source TEXT NOT NULL,
            created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE live(
            id INTEGER PRIMARY KEY CHECK(id=1), version INTEGER NOT NULL REFERENCES releases(version),
            state TEXT NOT NULL);
    ")?;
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
            || [
                "write.token",
                "image.sqlite3-wal",
                "image.sqlite3-shm",
                "image.sqlite3-journal",
            ]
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
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    if mode != "wal" {
        return Err("SQLite WAL unavailable".into());
    }
    db.execute_batch("PRAGMA synchronous=FULL;")?;
    Ok((db, loaded))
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
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for b in hash.finalize() {
        write!(hex, "{b:02x}")?;
    }
    Ok(hex)
}

fn validate(file: &Path) -> Result<i64> {
    let db = existing(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(load(&db)?.version)
}

/// VACUUM INTO captures a consistent view, including committed WAL pages.
/// Validate the isolated copy without consulting the source WAL again.
pub fn snapshot(db: &Connection, output: &Path) -> Result<(i64, String)> {
    let dir = parent(output);
    private_dir(dir)?;
    if output.try_exists()? {
        return Err("snapshot already exists".into());
    }
    let tmp = stage(dir)?;
    let file = tmp.path().join("backup.sqlite3");
    db.execute(
        "VACUUM INTO ?",
        [file.to_str().ok_or("non UTF-8 directory")?],
    )?;
    let version = validate(&file)?;
    let digest = checksum(&file)?;
    install(&file, output)?;
    Ok((version, digest))
}

pub fn backup(dir: &Path, output: &Path) -> Result<()> {
    private_dir(dir)?;
    let db = existing(
        &dir.canonicalize()?.join("image.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (version, sha256) = snapshot(&db, output)?;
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
    if !input.metadata()?.is_file() {
        return Err("expected a backup file".into());
    }
    io::copy(&mut input, &mut File::create(&staged)?)?;
    if !checksum(&staged)?.eq_ignore_ascii_case(expected) {
        return Err("backup checksum mismatch".into());
    }
    let version = validate(&staged)?;
    if let Some(path) = dest {
        fs::DirBuilder::new().mode(0o700).create(path)?;
        if let Err(e) = install(&staged, &path.join("image.sqlite3")) {
            let _ = fs::remove_dir(path); // only succeeds if still empty
            return Err(e.into());
        }
        File::open(parent(path))?.sync_all()?;
    }
    println!(
        "{}",
        serde_json::json!({"version":version,"sha256":expected})
    );
    Ok(())
}
