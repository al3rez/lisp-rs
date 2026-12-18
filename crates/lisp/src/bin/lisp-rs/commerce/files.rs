//! Bazaar and its mock processor use separate connections to one durable file.
use super::{Connection, OpenFlags, Result, build, db, storage};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub(super) struct Database {
    path: PathBuf,
    identity: (u64, u64),
}

fn identity(file: &Path) -> Result<Option<(u64, u64)>> {
    let meta = match file.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    fail_if!(
        !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o077 != 0,
        "expected a private regular database file with one link"
    );
    Ok(Some((meta.dev(), meta.ino())))
}

fn inspect(path: &Path) -> Result<Option<(u64, u64)>> {
    let id = identity(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let side = identity(Path::new(&name))?;
        fail_if!(id.is_none() && side.is_some(), "database missing with stale SQLite sidecars");
    }
    Ok(id)
}

impl Database {
    pub fn check(&self) -> Result<()> {
        fail_if!(inspect(&self.path)? != Some(self.identity), "database identity changed");
        Ok(())
    }

    pub fn connect(&self) -> Result<Connection> {
        self.check()?;
        let db = storage::existing(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        self.check()?;
        Ok(db)
    }
}

pub fn legacy(dir: &Path) -> Result<Option<Connection>> {
    let path = dir.join("mock-stripe.sqlite3");
    if inspect(&path)?.is_none() {
        return Ok(None);
    }
    let db = storage::existing(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    storage::check(&db, 0)?;
    Ok(Some(db))
}

pub fn open(dir: &Path, seed: &str) -> Result<(Database, Connection)> {
    let path = dir.join("bazaar.sqlite3");
    let marker = dir.join("bazaar.initialized");
    let initialized = identity(&marker)?.is_some();
    if inspect(&path)?.is_none() {
        fail_if!(
            seed == "-"
                || initialized
                || legacy(dir)?.is_some()
                || dir.join("mock-stripe.key").symlink_metadata().is_ok()
                || dir.join("mock-webhook.secret").symlink_metadata().is_ok(),
            "missing database, restore the instance from a verified backup"
        );
        let source = crate::read_source(seed)?;
        build(&source, 1)?;
        let tmp = storage::stage(dir)?;
        let staged = tmp.path().join("seed.sqlite3");
        {
            let mut db = storage::existing(&staged, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
            db::create(&mut db, &source)?;
            db::upgrade(&mut db)?;
            db::check(&db)?;
        }
        storage::install(&staged, &path)?;
    }
    let identity = inspect(&path)?.ok_or("missing database")?;
    let file = Database { path, identity };
    let db = file.connect()?;
    if !initialized {
        let marker_file = tempfile::NamedTempFile::new_in(dir)?;
        marker_file.as_file().sync_all()?;
        marker_file.persist_noclobber(marker)?;
        fs::File::open(dir)?.sync_all()?;
    }
    Ok((file, db))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    const SEED: &str = "../../examples/bazaar/theme.lisp";

    #[test]
    fn stale_or_linked_files_never_initialize_an_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("bazaar.sqlite3");
        for suffix in ["-wal", "-shm", "-journal"] {
            let side = root.join(format!("bazaar.sqlite3{suffix}"));
            tempfile::NamedTempFile::new_in(root).unwrap().persist(&side).unwrap();
            assert!(open(root, SEED).is_err());
            assert!(!path.exists());
            fs::remove_file(side).unwrap();
        }
        let target = tempfile::NamedTempFile::new_in(root).unwrap();
        for name in ["bazaar.sqlite3", "mock-stripe.sqlite3"] {
            symlink(target.path(), root.join(name)).unwrap();
            assert!(open(root, SEED).is_err());
            fs::remove_file(root.join(name)).unwrap();
            fs::hard_link(target.path(), root.join(name)).unwrap();
            assert!(open(root, SEED).is_err());
            fs::remove_file(root.join(name)).unwrap();
        }
        assert_eq!(target.as_file().metadata().unwrap().len(), 0);
    }

    #[test]
    fn replaced_or_missing_store_fails_closed_and_owner_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let (root, _owner) = crate::app::lock_instance(dir.path()).unwrap();
        assert!(crate::app::lock_instance(&root).is_err());
        let (file, db) = open(&root, SEED).unwrap();
        let path = root.join("bazaar.sqlite3");
        let side = root.join("bazaar.sqlite3-wal");
        symlink(&path, &side).unwrap();
        assert!(file.check().is_err());
        fs::remove_file(side).unwrap();
        file.check().unwrap();
        fs::rename(&path, root.join("original")).unwrap();
        assert!(file.check().is_err());
        assert!(open(&root, SEED).is_err());
        tempfile::NamedTempFile::new_in(&root).unwrap().persist(path).unwrap();
        assert!(file.connect().is_err());
        drop(db);
    }
}
