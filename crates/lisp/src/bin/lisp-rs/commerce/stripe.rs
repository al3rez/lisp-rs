//! Stripe-hosted Checkout. Card data never reaches this server. Every write
//! carries an idempotency key so retries after a timeout cannot double charge
//! or double refund. Payment state is read back from Stripe, never trusted
//! from a browser redirect.
use super::db::Result;
use serde_json::Value as Json;
use std::time::Duration;

pub struct Stripe {
    client: reqwest::Client,
    base: String,
    key: String,
    webhook: Option<String>,
}

pub fn valid_id(id: &str, prefix: &str) -> bool {
    id.starts_with(prefix)
        && id.len() <= 255
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Stripe {
    pub fn new(base: &str, key: String, webhook: Option<String>) -> Result<Self> {
        if !(key.starts_with("sk_test_") || key.starts_with("rk_test_")) {
            return Err("only Stripe test-mode keys (sk_test_ or rk_test_) are accepted".into());
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .connect_timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base: base.trim_end_matches('/').into(),
            key,
            webhook,
        })
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Json> {
        let response = request.bearer_auth(&self.key).send().await?;
        let status = response.status();
        let body = response.bytes().await?;
        if body.len() > 1 << 20 {
            return Err("oversized Stripe response".into());
        }
        let value: Json = serde_json::from_slice(&body)?;
        if !status.is_success() {
            let message = value["error"]["message"]
                .as_str()
                .unwrap_or("request failed");
            return Err(format!("Stripe {status}: {message}").into());
        }
        Ok(value)
    }

    fn post(
        &self,
        path: &str,
        form: &[(String, String)],
        key: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let mut request = self
            .client
            .post(format!("{}{path}", self.base))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        request
    }

    pub async fn create_session(&self, form: &[(String, String)], key: &str) -> Result<Json> {
        self.send(self.post("/v1/checkout/sessions", form, Some(key)))
            .await
    }

    pub async fn session(&self, id: &str) -> Result<Json> {
        if !valid_id(id, "cs_") {
            return Err("invalid session id".into());
        }
        self.send(
            self.client
                .get(format!("{}/v1/checkout/sessions/{id}", self.base)),
        )
        .await
    }

    pub async fn expire(&self, id: &str) -> Result<Json> {
        if !valid_id(id, "cs_") {
            return Err("invalid session id".into());
        }
        self.send(self.post(&format!("/v1/checkout/sessions/{id}/expire"), &[], None))
            .await
    }

    pub async fn refund(&self, intent: &str, key: &str) -> Result<Json> {
        if !valid_id(intent, "pi_") {
            return Err("invalid payment intent".into());
        }
        self.send(self.post(
            "/v1/refunds",
            &[("payment_intent".into(), intent.into())],
            Some(key),
        ))
        .await
    }

    pub fn has_webhook(&self) -> bool {
        self.webhook.is_some()
    }

    /// Verify a `Stripe-Signature` header (v1 scheme, five minute tolerance).
    pub fn verify(&self, header: &str, body: &[u8], now: i64) -> bool {
        let Some(secret) = &self.webhook else {
            return false;
        };
        verify(secret, header, body, now)
    }
}

pub fn verify(secret: &str, header: &str, body: &[u8], now: i64) -> bool {
    use hmac::Mac;
    let mut timestamp = None;
    let mut signatures = Vec::new();
    for part in header.split(',') {
        match part.split_once('=') {
            Some(("t", t)) => timestamp = t.parse::<i64>().ok(),
            Some(("v1", s)) => signatures.extend(hex(s)),
            _ => {}
        }
    }
    let Some(t) = timestamp else {
        return false;
    };
    if now.abs_diff(t) > 300 {
        return false;
    }
    let expected = signature(secret, body, t);
    signatures
        .iter()
        .any(|sig| expected.clone().verify_slice(sig).is_ok())
}

fn signature(secret: &str, body: &[u8], t: i64) -> hmac::Hmac<sha2::Sha256> {
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = Hmac::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(t.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    mac
}

pub fn sign(secret: &str, body: &[u8], t: i64) -> String {
    use hmac::Mac;
    let digest = signature(secret, body, t).finalize().into_bytes();
    format!("t={t},v1={}", super::hex_encode(&digest))
}

fn hex(s: &str) -> Option<Vec<u8>> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Shipping address and email from a completed Checkout Session, whichever
/// API version shape the account uses.
pub fn customer(session: &Json) -> (String, String) {
    let email = session["customer_details"]["email"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let shipping = if session["collected_information"]["shipping_details"].is_object() {
        &session["collected_information"]["shipping_details"]
    } else {
        &session["shipping_details"]
    };
    let a = &shipping["address"];
    let parts = [
        shipping["name"].as_str(),
        a["line1"].as_str(),
        a["line2"].as_str(),
        a["city"].as_str(),
        a["state"].as_str(),
        a["postal_code"].as_str(),
        a["country"].as_str(),
    ];
    let ship_to = parts
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    (email, ship_to.chars().take(400).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_bind_secret_body_and_time() {
        let header = sign("whsec_a", b"{\"id\":1}", 1000);
        assert!(verify("whsec_a", &header, b"{\"id\":1}", 1100));
        assert!(!verify("whsec_b", &header, b"{\"id\":1}", 1100));
        assert!(!verify("whsec_a", &header, b"{\"id\":2}", 1100));
        assert!(!verify("whsec_a", &header, b"{\"id\":1}", 1400));
        assert!(!verify("whsec_a", "t=1000", b"{\"id\":1}", 1000));
        assert!(!verify("whsec_a", "garbage", b"", 0));
        assert!(!verify("whsec_a", &header, b"", i64::MIN));
        let malformed = format!("t=1000,v1=aé{}", "0".repeat(61));
        assert!(!verify("whsec_a", &malformed, b"", 1000));
    }

    #[test]
    fn ids_are_checked_before_use_in_urls() {
        assert!(valid_id("cs_test_a1B2", "cs_"));
        assert!(!valid_id("cs_../v1/refunds", "cs_"));
        assert!(!valid_id("pi_123", "cs_"));
    }
}
