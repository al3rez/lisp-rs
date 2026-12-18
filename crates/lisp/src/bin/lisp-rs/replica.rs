//! One independent worker per process. A linearizable read supplies an
//! immutable request snapshot. Only a successful etcd revision comparison
//! may commit its replacement. Never replay an ambiguous write.
use super::{
    app::{self, Result, STATE},
    metrics::Metrics,
    server::{Http, Reply},
    storage::{self, Loaded},
};
use base64::prelude::*;
use lisp_rs::{Interrupt, Value};
use serde_json::{Value as Json, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::atomic::Ordering, time::Duration};

const LIVE: &str = "/lisp-rs/v1/live";
const MAX_RECORD: usize = 512 * 1024;

struct Store {
    client: reqwest::Client,
    url: reqwest::Url,
}

fn revision(value: &Json) -> Result<i64> {
    let n = value.as_str().ok_or("missing etcd revision")?.parse::<i64>()?;
    fail_if!(n <= 0, "invalid etcd revision");
    Ok(n)
}

fn key(name: &str) -> String {
    BASE64_STANDARD.encode(name)
}

fn history(version: i64) -> String {
    format!("/lisp-rs/v1/releases/{version}")
}

impl Store {
    fn new(dir: &Path) -> Result<Self> {
        let url = reqwest::Url::parse(fs::read_to_string(dir.join("etcd.url"))?.trim())?;
        fail_if!(
            url.scheme() != "https"
                || url.path() != "/"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some(),
            "expected an HTTPS origin in etcd.url"
        );
        let identity = dir.join("client.pem");
        let meta = identity.symlink_metadata()?;
        fail_if!(!meta.is_file() || meta.permissions().mode() & 0o077 != 0, "expected private client.pem");
        let client = reqwest::Client::builder()
            .tls_certs_only([reqwest::Certificate::from_pem(&fs::read(dir.join("ca.pem"))?)?])
            .identity(reqwest::Identity::from_pem(&fs::read(identity)?)?)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_millis(750))
            .timeout(Duration::from_secs(2))
            .build()?;
        Ok(Self { client, url })
    }

    fn post(&self, method: &str, body: Json) -> Result<Json> {
        // Only the owning thread waits. HTTP and cancellation stay on the I/O workers.
        let future = async {
            let mut response = self
                .client
                .post(self.url.join(method)?)
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&body)?)
                .send()
                .await?
                .error_for_status()?;
            let mut bytes = Vec::new();
            while let Some(part) = response.chunk().await? {
                fail_if!(bytes.len() + part.len() > 1024 * 1024, "etcd response too large");
                bytes.extend_from_slice(&part);
            }
            let result: Json = serde_json::from_slice(&bytes)?;
            revision(&result["header"]["revision"])?;
            Ok(result)
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => tokio::task::block_in_place(|| rt.block_on(future)),
            Err(_) => tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(future),
        }
    }

    fn get(&self, name: &str) -> Result<(i64, String)> {
        let reply = self.post("v3/kv/range", json!({"key":key(name),"serializable":false}))?;
        let item = &reply["kvs"][0];
        let rev = revision(&item["mod_revision"])?;
        let bytes = BASE64_STANDARD.decode(item["value"].as_str().ok_or("missing etcd value")?)?;
        fail_if!(bytes.len() > MAX_RECORD, "oversized record");
        Ok((rev, String::from_utf8(bytes)?))
    }

    fn commit(&self, expected: i64, version: i64, state: &str, source: &str, release: bool) -> Result<Option<i64>> {
        // Canonical JSON escapes newlines. The source occupies the remaining bytes.
        let record = format!("{version}\n{state}\n{source}");
        fail_if!(record.len() > MAX_RECORD, "replica image exceeds 512 KiB");
        let put =
            |name: &str, value: &str| json!({"request_put":{"key":key(name),"value":BASE64_STANDARD.encode(value)}});
        let mut ops = vec![put(LIVE, &record)];
        if release {
            ops.push(put(&history(version), source));
            if version > 32 {
                ops.push(json!({"request_delete_range":{"key":key(&history(version-32))}}));
            }
        }
        let result = self.post(
            "v3/kv/txn",
            json!({
                "compare":[{"key":key(LIVE),"target":"MOD","result":"EQUAL","mod_revision":expected.to_string()}],
                "success":ops
            }),
        )?;
        // protobuf omits false fields in JSON.
        Ok((result["succeeded"] == true).then_some(revision(&result["header"]["revision"])?))
    }
}

pub struct Replica {
    _lock: fs::File,
    store: Store,
    loaded: Loaded,
    rev: i64,
}

fn decode(record: &str, interrupt: Interrupt) -> Result<Loaded> {
    let (version, rest) = record.split_once('\n').ok_or("invalid replica image")?;
    let version = version.parse::<i64>()?;
    fail_if!(version <= 0, "invalid version");
    let (state, source) = rest.split_once('\n').ok_or("missing source")?;
    let image = app::build(source, version, Some(&Value::from_json(state)?), interrupt)?;
    Ok(Loaded { version, source: source.into(), image })
}

impl Replica {
    pub fn open(seed: &str, dir: &Path) -> Result<(Self, String)> {
        let (dir, lock) = app::lock_instance(dir)?;
        fail_if!(!dir.join("write.token").exists(), "provision the shared write.token first");
        let token = app::token(&dir, "write.token", "").map_err(storage::local)?;
        let store = Store::new(&dir)?;
        if seed != "-" {
            let source = super::read_source(seed)?;
            let initial = app::build(&source, 1, None, Interrupt::default())?;
            let data = initial.lookup(STATE).ok_or("missing state")?.to_json()?;
            app::build(&source, 1, Some(&Value::from_json(&data)?), Interrupt::default())?;
            fail_if!(store.commit(0, 1, &data, &source, true)?.is_none(), "already initialized, join with -");
        }
        let (rev, record) = store.get(LIVE)?;
        let loaded = decode(&record, Interrupt::default())?;
        Ok((Self { _lock: lock, store, loaded, rev }, token))
    }

    pub fn version(&self) -> i64 {
        self.loaded.version
    }
    pub fn interrupt(&self) -> Interrupt {
        self.loaded.image.interrupt()
    }

    fn refresh(&mut self, metrics: &Metrics) -> Result<()> {
        let (rev, record) = self.store.get(LIVE)?;
        fail_if!(rev < self.rev, "replica revision regressed");
        if rev != self.rev {
            self.loaded = decode(&record, self.interrupt())?;
            self.rev = rev;
        }
        metrics.version.store(self.version() as u64, Ordering::Relaxed);
        Ok(())
    }

    pub fn handle(&mut self, request: Http, metrics: &Metrics) -> Reply {
        if self.refresh(metrics).is_err() {
            metrics.db_errors.inc();
            return Reply::text(503, "quorum unavailable");
        }
        if request.method == "GET" && request.path == "/_ready" {
            return Reply::text(200, "ready");
        }
        let Loaded { image, source, version } = &mut self.loaded;
        let Ok((reply, update)) = app::evaluate(image, source, *version, request) else {
            return Reply::text(500, "handler failed");
        };
        if let Some((candidate, data)) = update {
            match self.store.commit(self.rev, *version, &data, source, false) {
                Ok(Some(rev)) => {
                    self.rev = rev;
                    *image = candidate;
                }
                Ok(None) => return Reply::text(409, "snapshot changed"),
                Err(_) => {
                    metrics.db_errors.inc();
                    return Reply::text(503, "commit unconfirmed, check state before retrying");
                }
            }
        }
        reply.into()
    }

    pub fn control(&mut self, batch: &str, metrics: &Metrics) -> Result<String> {
        self.refresh(metrics)?;
        let (line, source) = batch.split_once('\n').unwrap_or((batch, ""));
        let rollback;
        let (expected, source) = match line.split_ascii_whitespace().collect::<Vec<_>>().as_slice() {
            ["LISP/1", "PROBE" | "STATUS"] => {
                return Ok(json!({"ready":true,"version":self.version(),"revision":self.rev}).to_string());
            }
            ["LISP/1", "PUBLISH", v] => (v.parse()?, source),
            ["LISP/1", "ROLLBACK", v, target] => {
                rollback = self.store.get(&history(target.parse()?))?.1;
                (v.parse()?, rollback.as_str())
            }
            _ => return Err("expected STATUS, PROBE, PUBLISH or ROLLBACK".into()),
        };
        let version = storage::next_version(self.version(), expected).map_err(storage::local)?;
        let state = self.loaded.image.lookup(STATE).ok_or("missing state")?;
        let image = app::build(source, version, Some(state), self.interrupt())?;
        let rev = self.store.commit(self.rev, version, &state.to_json()?, source, true)?.ok_or("stale snapshot")?;
        self.loaded = Loaded { image, source: source.into(), version };
        self.rev = rev;
        metrics.version.store(version as u64, Ordering::Relaxed);
        metrics.published.inc();
        Ok(version.to_string())
    }
}
