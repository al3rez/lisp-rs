//! A Stripe-compatible payment double for running Bazaar without a Stripe
//! account. It serves the subset of the Stripe API that Bazaar calls, a hosted
//! "test checkout" page, and signed webhooks, so the real client, webhook
//! verification, reconciliation and refund paths all run unchanged. No money
//! moves and no card number is stored. Enable with `"payments": "mock"`.
use super::{Req, Resp, db::Result, field, pages::e, pages::money, random_token};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value as Json, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

pub struct Mock {
    db: Mutex<Connection>,
    key: String,
    webhook: String,
    hook_url: String,
    public: String,
    client: reqwest::Client,
}

fn secret(dir: &Path, name: &str, prefix: &str) -> Result<String> {
    let path = dir.join(name);
    if !path.try_exists()? {
        fs::write(&path, format!("{prefix}{}", random_token()?))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(fs::read_to_string(path)?.trim().to_owned())
}

fn now() -> i64 {
    super::db::now()
}

impl Mock {
    pub fn open(dir: &Path, port: u16, public: &str) -> Result<Arc<Self>> {
        if port == 0 {
            return Err("mock payments need a fixed port".into());
        }
        let path = dir.join("mock-stripe.sqlite3");
        let db = Connection::open(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS sessions(
                id TEXT PRIMARY KEY, idem TEXT UNIQUE, intent TEXT UNIQUE, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS refunds(
                id TEXT PRIMARY KEY, idem TEXT UNIQUE, intent TEXT NOT NULL UNIQUE);",
        )?;
        Ok(Arc::new(Self {
            db: Mutex::new(db),
            key: secret(dir, "mock-stripe.key", "sk_test_mock_")?,
            webhook: secret(dir, "mock-webhook.secret", "whsec_mock_")?,
            hook_url: format!("http://127.0.0.1:{port}/webhooks/stripe"),
            public: public.into(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
        }))
    }

    pub fn api_base(port: u16) -> String {
        format!("http://127.0.0.1:{port}/mock-stripe")
    }
    pub fn key(&self) -> String {
        self.key.clone()
    }
    pub fn webhook_secret(&self) -> String {
        self.webhook.clone()
    }
    pub fn pay_prefix(&self) -> String {
        format!("{}/mock-stripe/pay/", self.public)
    }

    fn load(db: &Connection, id: &str) -> Result<Option<Json>> {
        let body: Option<String> = db
            .query_row("SELECT body FROM sessions WHERE id=?", [id], |r| r.get(0))
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    fn save(db: &Connection, s: &Json) -> Result<()> {
        db.execute(
            "UPDATE sessions SET body=?, intent=? WHERE id=?",
            params![
                s.to_string(),
                s["payment_intent"].as_str(),
                s["id"].as_str()
            ],
        )?;
        Ok(())
    }

    /// Load a session, expiring it first if its deadline passed.
    fn current(&self, id: &str, events: &mut Vec<(String, Json)>) -> Result<Option<Json>> {
        let db = self.db.lock().map_err(|_| "mock lock poisoned")?;
        let Some(mut s) = Self::load(&db, id)? else {
            return Ok(None);
        };
        if s["status"] == "open" && now() > s["expires_at"].as_i64().unwrap_or(0) {
            s["status"] = "expired".into();
            Self::save(&db, &s)?;
            events.push(("checkout.session.expired".into(), s.clone()));
        }
        Ok(Some(s))
    }

    fn emit(self: &Arc<Self>, events: Vec<(String, Json)>) {
        for (kind, object) in events {
            let this = self.clone();
            tokio::spawn(async move {
                let Ok(id) = random_token() else { return };
                let body = json!({"id": format!("evt_mock_{}", &id[..24]), "object": "event",
                                  "type": kind, "data": {"object": object}})
                .to_string();
                for attempt in 0..4u64 {
                    tokio::time::sleep(Duration::from_millis(200 * attempt)).await;
                    let signature = sign(&this.webhook, body.as_bytes(), now());
                    let sent = this
                        .client
                        .post(&this.hook_url)
                        .header("stripe-signature", signature)
                        .header("content-type", "application/json")
                        .body(body.clone())
                        .send()
                        .await;
                    if sent.is_ok_and(|r| r.status().is_success()) {
                        return;
                    }
                }
                eprintln!("event=mock_webhook_undelivered type={kind}");
            });
        }
    }

    // ------------------------------------------------------------ API

    pub fn api(self: &Arc<Self>, r: &Req, rest: &[&str]) -> Resp {
        let auth = r.authorization.as_deref().unwrap_or("");
        if !super::same(auth, &format!("Bearer {}", self.key)) {
            return error(401, "Invalid API key provided");
        }
        let mut events = Vec::new();
        let result = self.api_inner(r, rest, &mut events);
        self.emit(events);
        match result {
            Ok(resp) => resp,
            Err(e) => {
                eprintln!("event=mock_error error={e}");
                error(500, "mock failure")
            }
        }
    }

    fn api_inner(&self, r: &Req, rest: &[&str], events: &mut Vec<(String, Json)>) -> Result<Resp> {
        let form = form_urlencoded::parse(&r.body)
            .into_owned()
            .collect::<Vec<(String, String)>>();
        let get = |k: &str| field(&form, k).to_owned();
        let idem = r.idempotency.clone();
        Ok(match (r.method.as_str(), rest) {
            ("POST", ["v1", "checkout", "sessions"]) => {
                let db = self.db.lock().map_err(|_| "mock lock poisoned")?;
                if let Some(key) = &idem {
                    let existing: Option<String> = db
                        .query_row("SELECT body FROM sessions WHERE idem=?", [key], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    if let Some(body) = existing {
                        return Ok(Resp::json(200, serde_json::from_str(&body)?));
                    }
                }
                let mut items = Vec::new();
                let mut subtotal: i64 = 0;
                for i in 0..100 {
                    let p = format!("line_items[{i}]");
                    let quantity = get(&format!("{p}[quantity]"));
                    if quantity.is_empty() {
                        break;
                    }
                    let (Ok(quantity), Ok(unit)) = (
                        quantity.parse::<i64>(),
                        get(&format!("{p}[price_data][unit_amount]")).parse::<i64>(),
                    ) else {
                        return Ok(error(400, "Invalid line item"));
                    };
                    subtotal = subtotal
                        .checked_add(unit.checked_mul(quantity).ok_or("overflow")?)
                        .ok_or("overflow")?;
                    items.push(
                        json!({"name": get(&format!("{p}[price_data][product_data][name]")),
                                      "quantity": quantity, "unit_amount": unit}),
                    );
                }
                let shipping: i64 =
                    get("shipping_options[0][shipping_rate_data][fixed_amount][amount]")
                        .parse()
                        .unwrap_or(0);
                if items.is_empty() || get("mode") != "payment" {
                    return Ok(error(400, "A payment session needs line items"));
                }
                let id = format!("cs_test_mock_{}", &random_token()?[..32]);
                let countries: Vec<String> = form
                    .iter()
                    .filter(|(k, _)| k == "shipping_address_collection[allowed_countries][]")
                    .map(|(_, v)| v.clone())
                    .collect();
                let session = json!({
                    "id": id, "object": "checkout.session", "mode": "payment",
                    "status": "open", "payment_status": "unpaid",
                    "amount_subtotal": subtotal, "amount_total": subtotal + shipping,
                    "currency": "usd", "url": format!("{}{id}", self.pay_prefix()),
                    "success_url": get("success_url"), "cancel_url": get("cancel_url"),
                    "expires_at": get("expires_at").parse::<i64>().unwrap_or(now() + 1800),
                    "client_reference_id": get("client_reference_id"),
                    "metadata": {"order": get("metadata[order]"), "store": get("metadata[store]")},
                    "description": get("payment_intent_data[description]"),
                    "shipping_cost": {"amount_total": shipping,
                        "display_name": get("shipping_options[0][shipping_rate_data][display_name]")},
                    "allowed_countries": countries,
                    "line_items_preview": items,
                    "payment_intent": null, "customer_details": null,
                });
                db.execute(
                    "INSERT INTO sessions(id, idem, body) VALUES(?,?,?)",
                    params![id, idem, session.to_string()],
                )?;
                Resp::json(200, session)
            }
            ("GET", ["v1", "checkout", "sessions", id]) => match self.current(id, events)? {
                Some(s) => Resp::json(200, s),
                None => error(404, "No such checkout.session"),
            },
            ("POST", ["v1", "checkout", "sessions", id, "expire"]) => {
                let Some(mut s) = self.current(id, events)? else {
                    return Ok(error(404, "No such checkout.session"));
                };
                if s["status"] != "open" {
                    return Ok(error(
                        400,
                        "Only Checkout Sessions with a status of open can be expired",
                    ));
                }
                s["status"] = "expired".into();
                Self::save(&*self.db.lock().map_err(|_| "mock lock poisoned")?, &s)?;
                events.push(("checkout.session.expired".into(), s.clone()));
                Resp::json(200, s)
            }
            ("POST", ["v1", "refunds"]) => {
                let intent = get("payment_intent");
                let db = self.db.lock().map_err(|_| "mock lock poisoned")?;
                let existing: Option<String> = db
                    .query_row("SELECT id FROM refunds WHERE intent=?", [&intent], |r| {
                        r.get(0)
                    })
                    .optional()?;
                if let Some(id) = existing {
                    // Same key: replay. Different key: Stripe refuses a second full refund.
                    let same_key: bool = db
                        .prepare("SELECT 1 FROM refunds WHERE id=? AND idem IS ?")?
                        .exists(params![id, idem])?;
                    return Ok(if same_key {
                        Resp::json(
                            200,
                            json!({"id": id, "object": "refund", "status": "succeeded", "payment_intent": intent}),
                        )
                    } else {
                        error(400, "Charge has already been refunded")
                    });
                }
                let paid = db
                    .prepare("SELECT 1 FROM sessions WHERE intent=?")?
                    .exists([&intent])?;
                if !paid {
                    return Ok(error(404, "No such payment_intent"));
                }
                let id = format!("re_mock_{}", &random_token()?[..24]);
                db.execute(
                    "INSERT INTO refunds VALUES(?,?,?)",
                    params![id, idem, intent],
                )?;
                events.push((
                    "charge.refunded".into(),
                    json!({"object": "charge", "payment_intent": intent, "refunded": true}),
                ));
                Resp::json(
                    200,
                    json!({"id": id, "object": "refund", "status": "succeeded", "payment_intent": intent}),
                )
            }
            _ => error(404, "Unrecognized request URL"),
        })
    }

    // ------------------------------------------------------------ hosted page

    pub fn page(self: &Arc<Self>, r: &Req, id: &str) -> Resp {
        let mut events = Vec::new();
        let result = self.page_inner(r, id, &mut events);
        self.emit(events);
        result.unwrap_or_else(|e| Resp::failed("mock-checkout", &e))
    }

    fn page_inner(&self, r: &Req, id: &str, events: &mut Vec<(String, Json)>) -> Result<Resp> {
        if !super::stripe::valid_id(id, "cs_test_mock_") {
            return Ok(Resp::not_found());
        }
        let Some(s) = self.current(id, events)? else {
            return Ok(Resp::not_found());
        };
        if s["status"] != "open" {
            let message = if s["status"] == "complete" {
                "This checkout is already paid."
            } else {
                "This checkout expired. Return to the store and check out again."
            };
            return Ok(Resp::html(
                410,
                checkout_page(&s, &r.form, Some(message), false),
            ));
        }
        if r.method != "POST" {
            return Ok(Resp::html(200, checkout_page(&s, &[], None, true)));
        }
        let f = &r.form;
        let text =
            |k: &str, max: usize| super::clean(field(f, k), max, false).filter(|v| !v.is_empty());
        let card: String = field(f, "card")
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        let country = field(f, "country");
        let countries: Vec<&str> = s["allowed_countries"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c.as_str()).collect())
            .unwrap_or_default();
        let fail = |message: &str| Ok(Resp::html(422, checkout_page(&s, f, Some(message), true)));
        let email = field(f, "email").trim().to_lowercase();
        if email.len() > 254
            || !email
                .split_once('@')
                .is_some_and(|(a, b)| !a.is_empty() && b.contains('.'))
        {
            return fail("Enter a valid email address.");
        }
        let (Some(name), Some(line1), Some(city), Some(postal)) = (
            text("name", 80),
            text("line1", 120),
            text("city", 60),
            text("postal", 16),
        ) else {
            return fail("Fill in your name and shipping address.");
        };
        if !countries.contains(&country) {
            return fail("Choose a country we ship to.");
        }
        match card.as_str() {
            "4242424242424242" => {}
            "4000000000000002" => return fail("Your card was declined. Try 4242 4242 4242 4242."),
            _ => return fail("This is a test checkout. Use the card number 4242 4242 4242 4242."),
        }
        let intent = format!("pi_mock_{}", &random_token()?[..24]);
        let mut paid = s.clone();
        paid["status"] = "complete".into();
        paid["payment_status"] = "paid".into();
        paid["payment_intent"] = intent.into();
        paid["customer_details"] = json!({"email": email, "name": name});
        paid["collected_information"] = json!({"shipping_details": {"name": name, "address": {
            "line1": line1, "city": city, "postal_code": postal, "country": country,
            "line2": null, "state": null}}});
        {
            let db = self.db.lock().map_err(|_| "mock lock poisoned")?;
            // Re-check under the lock so a racing expiry cannot be overwritten.
            match Self::load(&db, id)? {
                Some(fresh) if fresh["status"] == "open" => Self::save(&db, &paid)?,
                _ => return fail("This checkout is no longer open."),
            }
        }
        events.push(("checkout.session.completed".into(), paid.clone()));
        let success = paid["success_url"]
            .as_str()
            .unwrap_or("")
            .replace("{CHECKOUT_SESSION_ID}", id);
        if !success.starts_with(&format!("{}/", self.public)) {
            return Ok(Resp::text(400, "invalid return URL"));
        }
        Ok(Resp::redirect(success))
    }
}

fn error(status: u16, message: &str) -> Resp {
    Resp::json(
        status,
        json!({"error": {"message": message, "type": "invalid_request_error"}}),
    )
}

pub fn sign(secret: &str, body: &[u8], t: i64) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(t.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!(
        "t={t},v1={}",
        super::hex_encode(&mac.finalize().into_bytes())
    )
}

fn checkout_page(s: &Json, form: &[(String, String)], message: Option<&str>, open: bool) -> String {
    use std::fmt::Write;
    let mut items = String::new();
    for i in s["line_items_preview"].as_array().into_iter().flatten() {
        let q = i["quantity"].as_i64().unwrap_or(0);
        let _ = write!(
            items,
            "<tr><td>{} × {q}</td><td class=num>{}</td></tr>",
            e(i["name"].as_str().unwrap_or("")),
            money(i["unit_amount"].as_i64().unwrap_or(0) * q)
        );
    }
    let shipping = s["shipping_cost"]["amount_total"].as_i64().unwrap_or(0);
    let total = s["amount_total"].as_i64().unwrap_or(0);
    let id = e(s["id"].as_str().unwrap_or(""));
    let back = e(s["cancel_url"].as_str().unwrap_or("/"));
    let value = |k: &str| e(field(form, k));
    let mut countries = String::new();
    for c in s["allowed_countries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str())
    {
        let selected =
            if field(form, "country") == c || (field(form, "country").is_empty() && c == "US") {
                " selected"
            } else {
                ""
            };
        let _ = write!(countries, "<option{selected}>{}</option>", e(c));
    }
    let alert = message
        .map(|m| format!("<p class=error role=alert>{}</p>", e(m)))
        .unwrap_or_default();
    let body = if open {
        format!(
            "<form method=post action=/mock-stripe/pay/{id} class=stack>\
             <label>Email<input name=email type=email required autocomplete=email value=\"{}\"></label>\
             <label>Full name<input name=name required maxlength=80 autocomplete=name value=\"{}\"></label>\
             <label>Address<input name=line1 required maxlength=120 autocomplete=address-line1 value=\"{}\"></label>\
             <label>City<input name=city required maxlength=60 autocomplete=address-level2 value=\"{}\"></label>\
             <label>Postal code<input name=postal required maxlength=16 autocomplete=postal-code value=\"{}\"></label>\
             <label>Country<select name=country>{countries}</select></label>\
             <label>Card number<span class=hint>Test card 4242 4242 4242 4242 succeeds. \
             4000 0000 0000 0002 is declined. Use test numbers only.</span>\
             <input name=card required inputmode=numeric autocomplete=off placeholder=\"4242 4242 4242 4242\"></label>\
             <button class=primary>Pay {}</button></form>\
             <p><a href=\"{back}\">← Back to the store</a></p>",
            value("email"),
            value("name"),
            value("line1"),
            value("city"),
            value("postal"),
            money(total)
        )
    } else {
        format!("<p><a href=\"{back}\">← Back to the store</a></p>")
    };
    format!(
        "<!doctype html><html lang=en><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>Test checkout</title><link rel=stylesheet href=/assets/admin.css><body>\
         <main class=checkout><section><p class=flash><strong>Test checkout.</strong> This is a payment simulator. \
         No real card is charged and card numbers are not stored.</p>\
         <h1>{}</h1><table><tbody>{items}<tr><td>Shipping</td><td class=num>{}</td></tr>\
         <tr><td><strong>Total</strong></td><td class=num><strong>{}</strong></td></tr></tbody></table>\
         </section><section><h2>Checkout</h2>{alert}{body}</section></main></body></html>",
        e(s["description"].as_str().unwrap_or("Checkout")),
        if shipping == 0 {
            "Free".into()
        } else {
            money(shipping)
        },
        money(total)
    )
}
