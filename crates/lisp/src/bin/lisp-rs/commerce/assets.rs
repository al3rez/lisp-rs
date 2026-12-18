//! Fingerprint immutable files once, and theme CSS once per release.
//! Store and control pages never enter the public asset cache.
use super::{Bytes, HeaderMap, Image, Resp, Uri, Value, classic::PHOTOS};
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::Write, sync::LazyLock};

pub(super) struct Asset {
    pub url: String,
    mime: &'static str,
    plain: Bytes,
    gzip: Option<Bytes>,
}

impl Asset {
    fn new(path: &str, mime: &'static str, plain: Bytes) -> Self {
        let hash = hex::encode(&Sha256::digest(&plain)[..16]);
        Self { url: format!("{path}?v={hash}"), mime, plain, gzip: None }
    }

    pub fn css(path: &str, source: String) -> Self {
        let mut css = Self::new(path, "text/css; charset=utf-8", source.into());
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&css.plain).expect("in-memory CSS");
        css.gzip = Some(encoder.finish().expect("in-memory gzip").into());
        css
    }

    pub fn reply(&self, uri: &Uri, headers: &HeaderMap) -> Resp {
        let versioned = uri.query() == self.url.split_once('?').map(|(_, v)| v);
        let cache = if self.url.starts_with("/admin/") {
            "private, no-store"
        } else if versioned {
            "public, max-age=31536000, immutable"
        } else if uri.query().is_some() {
            "no-store"
        } else {
            "public, max-age=300"
        };
        let encoded = self.gzip.as_ref().filter(|_| accepts_gzip(headers));
        Resp {
            cache: Some(cache),
            gzip: encoded.is_some(),
            ..Resp::new(200, self.mime, encoded.unwrap_or(&self.plain).clone())
        }
    }
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut wildcard = false;
    for field in headers.get_all("accept-encoding") {
        for entry in field.to_str().unwrap_or_default().split(',') {
            let (coding, params) = entry.trim().split_once(';').unwrap_or((entry.trim(), "q=1"));
            let enabled = params
                .trim()
                .strip_prefix("q=")
                .and_then(|s| s.parse::<f32>().ok())
                .is_some_and(|q| q > 0.0 && q <= 1.0);
            if coding.trim().eq_ignore_ascii_case("gzip") {
                return enabled;
            }
            if coding.trim() == "*" {
                wildcard = enabled;
            }
        }
    }
    wildcard
}

pub(super) static FILES: LazyLock<HashMap<String, Asset>> = LazyLock::new(|| {
    macro_rules! file {
        ($path:literal) => {
            include_bytes!(concat!("../../../../../../examples/bazaar/", $path)).as_slice()
        };
    }
    let mut files = HashMap::new();
    for (path, mime, data) in [
        ("/classic/art.png", "image/png", file!("classic/reference.png")),
        ("/classic/books.png", "image/png", file!("classic/books.png")),
        ("/assets/fieldwork.webp", "image/webp", file!("assets/fieldwork.webp")),
        ("/assets/wares.webp", "image/webp", file!("assets/wares.webp")),
    ] {
        files.insert(path.to_owned(), Asset::new(path, mime, Bytes::from_static(data)));
    }
    for photo in PHOTOS.files() {
        let path = format!("/classic/{}", photo.path().display());
        files.insert(path.clone(), Asset::new(&path, "image/jpeg", Bytes::from_static(photo.contents())));
    }
    let css = include_str!("../../../../../../examples/bazaar/classic/classic.css")
        .replace("/classic/art.png", &files["/classic/art.png"].url)
        .replace("/classic/books.png", &files["/classic/books.png"].url);
    for (path, source) in [("/classic/style.css", css), ("/assets/admin.css", include_str!("admin.css").into())] {
        files.insert(path.into(), Asset::css(path, source));
    }
    files
});

pub(super) fn url(path: &str) -> &'static str {
    &FILES[path].url
}

pub(super) fn install(image: &mut Image) {
    for (name, path) in [
        ("assets/hero", "/assets/fieldwork.webp"),
        ("assets/wares", "/assets/wares.webp"),
        ("classic/art-url", "/classic/art.png"),
        ("classic/css-url", "/classic/style.css"),
    ] {
        image.bind(name, Value::string(url(path)));
    }
    let photos = PHOTOS
        .files()
        .map(|file| {
            let id = file.path().file_stem().unwrap().to_str().unwrap();
            (id.to_owned(), Value::string(url(&format!("/classic/{id}.jpg"))))
        })
        .collect();
    image.bind("classic/photos", Value::object(photos));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn negotiate_css_without_changing_the_contents() {
        let css = &FILES["/classic/style.css"];
        let uri = css.url.parse().unwrap();
        let mut headers = HeaderMap::new();
        assert_eq!(css.reply(&uri, &headers).body, css.plain);
        headers.insert("accept-encoding", "br, GZip".parse().unwrap());
        let reply = css.reply(&uri, &headers);
        assert!(reply.gzip && reply.body.len() < css.plain.len());
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(reply.body.as_ref()).read_to_end(&mut decoded).unwrap();
        assert_eq!(decoded, css.plain);
        headers.insert("accept-encoding", "*;q=1, gzip;q=0".parse().unwrap());
        assert!(!css.reply(&uri, &headers).gzip);
        let design = Asset::css("/admin/design.css", "body{}".into());
        assert_eq!(design.reply(&design.url.parse().unwrap(), &headers).cache, Some("private, no-store"));
    }
}
