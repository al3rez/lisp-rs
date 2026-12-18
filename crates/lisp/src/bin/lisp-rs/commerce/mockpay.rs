//! A Stripe-compatible payment double for running Bazaar without a Stripe
//! account. It serves the subset of the Stripe API that Bazaar calls, a hosted
//! "test checkout" page, and signed webhooks, so the real client, webhook
//! verification, reconciliation and refund paths all run unchanged. No money
//! moves and no card number is stored. Enable with `"payments": "mock"`.
use super::{
    Req, Resp,
    db::{Result, now},
    field,
    pages::e,
    pages::money,
    random_token,
    stripe::sign,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value as Json, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

enum Change<'a> {
    Read,
    Expire,
    Pay(&'a Json),
}

pub struct Mock {
    file: super::files::Database,
    db: Mutex<Connection>,
    key: String,
    webhook: String,
    hook_url: String,
    public: String,
    client: reqwest::Client,
}

pub(super) fn validate(db: &Connection) -> Result<()> {
    fail_if!(
        db.prepare(
            "SELECT 1 FROM orders o LEFT JOIN mock_sessions s ON s.id=o.session
        WHERE o.session GLOB 'cs_test_mock_*' AND (s.id IS NULL OR
        json_extract(s.body,'$.metadata.order') IS NOT o.token OR
        json_extract(s.body,'$.id') IS NOT o.session OR
        json_extract(s.body,'$.amount_total') IS NOT o.total OR
        json_extract(s.body,'$.payment_intent') IS NOT s.intent OR
        (o.status IN ('paid','refunded') AND (o.payment_intent IS NULL OR
            s.intent IS NOT o.payment_intent OR json_extract(s.body,'$.status') IS NOT 'complete')) OR
        (o.status='expired' AND json_extract(s.body,'$.status') IS NOT 'expired') OR
        (o.status='refunded' AND NOT EXISTS (SELECT 1 FROM mock_refunds WHERE intent=o.payment_intent)))"
        )?
        .exists([])?,
        "mock checkout history does not match orders"
    );
    Ok(())
}

impl Mock {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        let db = self.db.lock().map_err(|_| "mock lock poisoned")?;
        self.file.check()?;
        Ok(db)
    }

    pub fn open(dir: &Path, port: u16, public: &str, file: super::files::Database) -> Result<Arc<Self>> {
        fail_if!(port == 0, "mock payments need a fixed port");
        let mut db = file.connect()?;
        super::storage::enable_wal(&db)?;
        let configured: Option<String> =
            db.query_row("SELECT binding FROM mock_config WHERE id=1", [], |r| r.get(0)).optional()?;
        let legacy = if configured.is_none() { super::files::legacy(dir)? } else { None };
        let known = db
            .prepare(
                "SELECT 1 FROM orders WHERE session GLOB 'cs_test_mock_*'
            UNION ALL SELECT 1 FROM mock_sessions UNION ALL SELECT 1 FROM mock_refunds",
            )?
            .exists([])?;
        fail_if!(configured.is_none() && legacy.is_none() && known, "missing legacy mock processor data");
        if configured.is_some() || legacy.is_some() {
            fail_if!(
                !dir.join("mock-stripe.key").is_file() || !dir.join("mock-webhook.secret").is_file(),
                "restore mock credentials before reopening the store"
            );
        }
        let key = crate::app::token(dir, "mock-stripe.key", "sk_test_mock_")?;
        let webhook = crate::app::token(dir, "mock-webhook.secret", "whsec_mock_")?;
        let binding = super::sha256(&format!("{key}\n{webhook}\n{public}"));
        if let Some(saved) = configured {
            fail_if!(!super::same(&saved, &binding), "mock origin or credentials changed");
            validate(&db)?;
        } else {
            // Copy the legacy simulator once. A crash leaves both tables and the
            // completion marker uncommitted. Never re-import over a restored snapshot.
            let tx = db.transaction()?;
            if let Some(old) = legacy {
                for (select, insert) in [
                    (
                        "SELECT id,idem,intent,body FROM sessions",
                        "INSERT INTO mock_sessions(id,idem,intent,body) VALUES(?,?,?,?)",
                    ),
                    ("SELECT id,idem,intent FROM refunds", "INSERT INTO mock_refunds(id,idem,intent) VALUES(?,?,?)"),
                ] {
                    let mut source = old.prepare(select)?;
                    let mut dest = tx.prepare(insert)?;
                    let mut rows = source.query([])?;
                    while let Some(row) = rows.next()? {
                        let values = (0..row.as_ref().column_count())
                            .map(|i| row.get_ref(i))
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        dest.execute(rusqlite::params_from_iter(values))?;
                    }
                }
            }
            tx.execute("INSERT INTO mock_config VALUES(1,?)", [binding])?;
            validate(&tx)?;
            tx.commit()?;
        }
        Ok(Arc::new(Self {
            db: Mutex::new(db),
            file,
            key,
            webhook,
            hook_url: format!("http://127.0.0.1:{port}/webhooks/stripe"),
            public: public.into(),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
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
        let body: Option<String> =
            db.query_row("SELECT body FROM mock_sessions WHERE id=?", [id], |r| r.get(0)).optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    fn save(db: &Connection, s: &Json) -> Result<()> {
        let changed = db.execute(
            "UPDATE mock_sessions SET body=?, intent=? WHERE id=?",
            params![s.to_string(), s["payment_intent"].as_str(), s["id"].as_str()],
        )?;
        fail_if!(changed != 1, "missing mock session");
        Ok(())
    }

    // Load, verify deadline and commit a single terminal transition while
    // holding one lock. Only its winner emits an event.
    fn change(&self, id: &str, change: Change<'_>, events: &mut Vec<(String, Json)>) -> Result<Option<(Json, bool)>> {
        let db = self.lock()?;
        let Some(mut session) = Self::load(&db, id)? else { return Ok(None) };
        if session["status"] != "open" {
            return Ok(Some((session, false)));
        }
        let expired = now() >= session["expires_at"].as_i64().unwrap_or(0);
        let (event, won) = match change {
            Change::Read if !expired => return Ok(Some((session, false))),
            Change::Pay(paid) if !expired => {
                session = paid.clone();
                ("checkout.session.completed", true)
            }
            _ => {
                session["status"] = "expired".into();
                ("checkout.session.expired", matches!(change, Change::Expire) && !expired)
            }
        };
        Self::save(&db, &session)?;
        events.push((event.into(), session.clone()));
        Ok(Some((session, won)))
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
        let auth = r.header("authorization").unwrap_or("");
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
        let form = form_urlencoded::parse(&r.body).into_owned().collect::<Vec<(String, String)>>();
        let get = |k: &str| field(&form, k).to_owned();
        let idem = r.header("idempotency-key").map(String::from);
        Ok(match (r.method.as_str(), rest) {
            ("POST", ["v1", "checkout", "sessions"]) => {
                let db = self.lock()?;
                if let Some(key) = &idem {
                    let existing: Option<String> =
                        db.query_row("SELECT body FROM mock_sessions WHERE idem=?", [key], |r| r.get(0)).optional()?;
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
                    let (Ok(quantity), Ok(unit)) =
                        (quantity.parse::<i64>(), get(&format!("{p}[price_data][unit_amount]")).parse::<i64>())
                    else {
                        return Ok(error(400, "Invalid line item"));
                    };
                    subtotal = subtotal.checked_add(unit.checked_mul(quantity).ok_or("overflow")?).ok_or("overflow")?;
                    items.push(json!({"name": get(&format!("{p}[price_data][product_data][name]")),
                                      "quantity": quantity, "unit_amount": unit}));
                }
                let shipping: i64 =
                    get("shipping_options[0][shipping_rate_data][fixed_amount][amount]").parse().unwrap_or(0);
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
                    "INSERT INTO mock_sessions(id, idem, body) VALUES(?,?,?)",
                    params![id, idem, session.to_string()],
                )?;
                Resp::json(200, session)
            }
            ("GET", ["v1", "checkout", "sessions", id]) => match self.change(id, Change::Read, events)? {
                Some((s, _)) => Resp::json(200, s),
                None => error(404, "No such checkout.session"),
            },
            ("POST", ["v1", "checkout", "sessions", id, "expire"]) => {
                let Some((s, won)) = self.change(id, Change::Expire, events)? else {
                    return Ok(error(404, "No such checkout.session"));
                };
                if !won {
                    return Ok(error(400, "Only open sessions can be expired"));
                }
                Resp::json(200, s)
            }
            ("GET", ["v1", "refunds"]) => {
                let db = self.lock()?;
                let intent = r.query("payment_intent");
                let row: Option<(String, String)> = db
                    .query_row(
                        "SELECT r.id,s.body FROM mock_refunds r JOIN mock_sessions s USING(intent) WHERE r.intent=?",
                        [intent],
                        |row| row.try_into(),
                    )
                    .optional()?;
                let mut data = vec![];
                if let Some((id, body)) = row {
                    let session: Json = serde_json::from_str(&body)?;
                    data.push(json!({"id":id,"status":"succeeded","payment_intent":intent,
                        "currency":"usd","amount":session["amount_total"]}));
                }
                Resp::json(200, json!({"data":data,"has_more":false}))
            }
            ("POST", ["v1", "refunds"]) => {
                let intent = get("payment_intent");
                let db = self.lock()?;
                let existing: Option<String> =
                    db.query_row("SELECT id FROM mock_refunds WHERE intent=?", [&intent], |r| r.get(0)).optional()?;
                if let Some(id) = existing {
                    // Same key: replay. Different key: Stripe refuses a second full refund.
                    let same_key: bool =
                        db.prepare("SELECT 1 FROM mock_refunds WHERE id=? AND idem IS ?")?.exists(params![id, idem])?;
                    return Ok(if same_key {
                        Resp::json(
                            200,
                            json!({"id": id, "object": "refund", "status": "succeeded", "payment_intent": intent}),
                        )
                    } else {
                        error(400, "Charge has already been refunded")
                    });
                }
                let paid = db.prepare("SELECT 1 FROM mock_sessions WHERE intent=?")?.exists([&intent])?;
                if !paid {
                    return Ok(error(404, "No such payment_intent"));
                }
                let id = format!("re_mock_{}", &random_token()?[..24]);
                db.execute("INSERT INTO mock_refunds VALUES(?,?,?)", params![id, idem, intent])?;
                events.push((
                    "charge.refunded".into(),
                    json!({"object": "charge", "payment_intent": intent, "refunded": true}),
                ));
                Resp::json(200, json!({"id": id, "object": "refund", "status": "succeeded", "payment_intent": intent}))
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
        let Some((s, _)) = self.change(id, Change::Read, events)? else {
            return Ok(Resp::not_found());
        };
        if s["status"] != "open" {
            let message = if s["status"] == "complete" {
                "This checkout is already paid."
            } else {
                "This checkout expired. Return to the store and check out again."
            };
            return Ok(Resp::html(410, checkout_page(&s, &r.form, Some(message), false)));
        }
        if r.method != "POST" {
            return Ok(Resp::html(200, checkout_page(&s, &[], None, true)));
        }
        let f = &r.form;
        let text = |k: &str, max: usize| super::clean(field(f, k), max, false).filter(|v| !v.is_empty());
        let card: String = field(f, "card").chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        let country = field(f, "country");
        let countries: Vec<&str> = s["allowed_countries"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c.as_str()).collect())
            .unwrap_or_default();
        let fail = |message: &str| Ok(Resp::html(422, checkout_page(&s, f, Some(message), true)));
        let email = field(f, "email").trim().to_lowercase();
        if email.len() > 254 || !email.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.contains('.')) {
            return fail("Enter a valid email address.");
        }
        let (Some(name), Some(line1), Some(city), Some(postal)) =
            (text("name", 80), text("line1", 120), text("city", 60), text("postal", 16))
        else {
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
        if !matches!(self.change(id, Change::Pay(&paid), events)?, Some((_, true))) {
            return fail("This checkout is no longer open.");
        }
        let success = paid["success_url"].as_str().unwrap_or("").replace("{CHECKOUT_SESSION_ID}", id);
        if !success.starts_with(&format!("{}/", self.public)) {
            return Ok(Resp::text(400, "invalid return URL"));
        }
        Ok(Resp::redirect(success))
    }
}

fn error(status: u16, message: &str) -> Resp {
    Resp::json(status, json!({"error": {"message": message, "type": "invalid_request_error"}}))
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
    for c in s["allowed_countries"].as_array().into_iter().flatten().filter_map(|c| c.as_str()) {
        let selected = if field(form, "country") == c || (field(form, "country").is_empty() && c == "US") {
            " selected"
        } else {
            ""
        };
        let _ = write!(countries, "<option{selected}>{}</option>", e(c));
    }
    let alert = message.map(|m| format!("<p class=error role=alert>{}</p>", e(m))).unwrap_or_default();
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
        "<!doctype html><html lang=en><head><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>Test checkout</title><link rel=stylesheet href='{}'></head><body>\
         <main class=checkout><section><p class=flash><strong>Test checkout.</strong> This is a payment simulator. \
         No real card is charged and card numbers are not stored.</p>\
         <h1>{}</h1><table><tbody>{items}<tr><td>Shipping</td><td class=num>{}</td></tr>\
         <tr><td><strong>Total</strong></td><td class=num><strong>{}</strong></td></tr></tbody></table>\
         </section><section><h2>Checkout</h2>{alert}{body}</section></main></body></html>",
        super::assets::url("/assets/admin.css"),
        e(s["description"].as_str().unwrap_or("Checkout")),
        if shipping == 0 { "Free".into() } else { money(shipping) },
        money(total)
    )
}

#[cfg(test)]
mod tests {
    use super::super::files;
    use super::*;
    use std::{fs, sync::Barrier, thread};
    const SEED: &str = "../../examples/bazaar/theme.lisp";
    const ORIGIN: &str = "http://127.0.0.1:19099";

    #[test]
    fn terminal_transitions_have_one_winner_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (file, db) = files::open(&root, SEED).unwrap();
        let open = || Mock::open(&root, 19099, ORIGIN, file.clone()).unwrap();
        let mock = open();
        for (id, deadline) in [("paid", now() + 60), ("expired", now() + 60), ("deadline", now()), ("race", now() + 60)]
        {
            let session = json!({"id":id,"status":"open","expires_at":deadline});
            db.execute("INSERT INTO mock_sessions(id,body) VALUES(?,?)", params![id, session.to_string()]).unwrap();
            let intent = format!("pi_{id}");
            let paid = json!({"id":id,"status":"complete","payment_intent":intent});
            let barrier = Barrier::new(2);
            let run = |pay: bool| {
                let mut events = vec![];
                let first = match id {
                    "paid" | "deadline" => pay,
                    "expired" => !pay,
                    _ => false,
                };
                if !first {
                    barrier.wait();
                }
                let change = if pay { Change::Pay(&paid) } else { Change::Expire };
                mock.change(id, change, &mut events).unwrap();
                if first {
                    barrier.wait();
                }
                events
            };
            let events = thread::scope(|scope| {
                let a = scope.spawn(|| run(true));
                let mut events = run(false);
                events.extend(a.join().unwrap());
                events
            });
            assert_eq!(events.len(), 1);
            let s = Mock::load(&db, id).unwrap().unwrap();
            assert_eq!(events[0].1, s);
            if id != "race" {
                assert_eq!(s["status"], if id == "paid" { "complete" } else { "expired" });
            }
            if s["status"] == "complete" {
                assert_eq!(s["payment_intent"], intent);
                assert_eq!(events[0].0, "checkout.session.completed");
            } else {
                assert!(s["payment_intent"].is_null());
                assert_eq!(events[0].0, "checkout.session.expired");
            }
        }
        drop(mock);
        drop(db);
        let reopened = open();
        let db = reopened.lock().unwrap();
        assert_eq!(Mock::load(&db, "paid").unwrap().unwrap()["payment_intent"], "pi_paid");
        assert_eq!(Mock::load(&db, "expired").unwrap().unwrap()["status"], "expired");
    }

    #[test]
    fn legacy_processor_is_imported_once_and_lost_keys_are_not_regenerated() {
        let dir = tempfile::tempdir().unwrap();
        let root = &dir.path().canonicalize().unwrap();
        let (file, db) = files::open(root, SEED).unwrap();
        let old = root.join("mock-stripe.sqlite3");
        tempfile::NamedTempFile::new_in(root).unwrap().persist(&old).unwrap();
        let legacy = Connection::open(&old).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE sessions(id TEXT PRIMARY KEY,idem TEXT UNIQUE,intent TEXT UNIQUE,body TEXT NOT NULL);
            CREATE TABLE refunds(id TEXT PRIMARY KEY,idem TEXT UNIQUE,intent TEXT NOT NULL UNIQUE);
            INSERT INTO refunds VALUES('re_a','b','pi_a');",
            )
            .unwrap();
        let session = json!({"id":"cs_test_mock_a","payment_intent":"pi_a","status":"complete",
            "amount_total":100,"metadata":{"order":"token"}});
        legacy.execute("INSERT INTO sessions VALUES('cs_test_mock_a','a','pi_a',?)", [session.to_string()]).unwrap();
        drop(legacy);
        db.execute_batch(
            "INSERT INTO merchants VALUES(1,'a','x',0);
            INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'a','a','','');
            INSERT INTO orders(store,number,token,status,subtotal,shipping,total,created,expires,session,payment_intent)
            VALUES(1,1,'token','refunded',100,0,100,0,1,'cs_test_mock_a','pi_a');",
        )
        .unwrap();
        let open = || Mock::open(root, 19099, ORIGIN, file.clone());
        assert!(open().is_err());
        crate::app::token(root, "mock-stripe.key", "sk_test_mock_").unwrap();
        crate::app::token(root, "mock-webhook.secret", "whsec_mock_").unwrap();
        drop(open().unwrap());
        fs::remove_file(old).unwrap();
        drop(open().unwrap());
        assert!(
            db.prepare("SELECT 1 FROM mock_sessions JOIN mock_refunds USING(intent) WHERE intent='pi_a'")
                .unwrap()
                .exists([])
                .unwrap()
        );
        assert!(Mock::open(root, 19099, "https://other.example", file.clone()).is_err());
        let key = root.join("mock-stripe.key");
        fs::remove_file(&key).unwrap();
        assert!(open().is_err());
        assert!(!key.exists());
        crate::app::token(root, "mock-stripe.key", "sk_test_mock_").unwrap();
        assert!(open().is_err());
    }
}
