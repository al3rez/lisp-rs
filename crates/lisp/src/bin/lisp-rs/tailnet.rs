//! Explicit opt-in for a Tailscale Serve proxy on a trusted, single-user host.
//! This mode trusts Serve's identity headers on loopback. No browser input is
//! ever evaluated as source or used as a path. Load approved bundles at boot.
use super::{app::Result, read_source, server::Reply};
use hyper::HeaderMap;
use std::{collections::BTreeMap, io, path::Path};

pub struct Tailnet {
    host: String,
    login: String,
    templates: BTreeMap<String, String>,
}

impl Tailnet {
    pub fn load(dir: &Path) -> Result<Self> {
        super::app::private_dir(dir)?;
        let read = |name: &str| -> io::Result<String> {
            let file = dir.join(name);
            if !file.symlink_metadata()?.is_file() {
                return Err(io::Error::other("expected regular file"));
            }
            read_source(
                file.to_str()
                    .ok_or_else(|| io::Error::other("invalid path"))?,
            )
        };
        let config = lisp_rs::Value::from_json(&read("tailnet.json")?)?;
        let config = config.as_object().ok_or("expected tailnet settings")?;
        let field = |name: &str| {
            config
                .get(name)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
                .map(String::from)
                .ok_or("missing or invalid tailnet setting")
        };
        let host = field("host")?;
        let authority = host.parse::<hyper::http::uri::Authority>()?;
        if !authority.host().ends_with(".ts.net") || host.contains('@') {
            return Err("expected Tailscale DNS authority".into());
        }
        let login = field("login")?;
        let mut templates = BTreeMap::new();
        for value in config
            .get("templates")
            .and_then(|v| v.as_list())
            .ok_or("expected templates")?
        {
            let id = value.as_str().ok_or("expected template name")?;
            if id.is_empty()
                || id.len() > 32
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || templates.len() >= 8
            {
                return Err("invalid template list".into());
            }
            templates.insert(id.to_string(), read(&format!("{id}.lisp"))?);
        }
        Ok(Self {
            host,
            login,
            templates,
        })
    }

    pub fn authorize(&self, headers: &HeaderMap, method: &str, path: &str) -> bool {
        let matches = |key: &str, expected: &str| {
            let mut values = headers.get_all(key).iter();
            values
                .next()
                .is_some_and(|v| v.as_bytes() == expected.as_bytes())
                && values.next().is_none()
        };
        matches("host", &self.host)
            && matches("tailscale-user-login", &self.login)
            && matches("x-forwarded-proto", "https")
            && (method == "GET"
                || (method == "POST"
                    && matches("origin", &format!("https://{}", self.host))
                    && (path == "/edit"
                        || self
                            .templates
                            .contains_key(path.strip_prefix("/_image/").unwrap_or("")))))
    }

    pub fn publication(&self, path: &str, expected: &str) -> Option<String> {
        let code = self.templates.get(path.strip_prefix("/_image/")?)?;
        let version = expected.parse::<i64>().ok().filter(|v| *v > 0)?;
        Some(format!("LISP/1 PUBLISH {version}\n{code}"))
    }
    pub fn version(version: u64) -> Reply {
        Reply::text(200, &version.to_string())
    }
}
