//! Shopper routes, stock reservations and payment reconciliation.
use super::catalog::{Browse, Saved};
use super::{
    Core, Ctx, Json, PageKey, Req, Resp, Result, cart, cart_key, db, field, merchant, payments, random_token, stripe,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};

fn notice(code: &str) -> Option<&'static str> {
    Some(match code {
        "added" => "Added to your cart.",
        "updated" => "Cart updated.",
        "cancelled" => "Checkout cancelled. Your cart is saved.",
        _ => return None,
    })
}

fn cart_view(c: &mut Core, store: &Json, cart: Option<&str>, message: Option<&str>) -> Result<Json> {
    let id = store["id"].as_i64().unwrap_or(0);
    let mut lines = match cart {
        Some(token) => db::cart_lines(&c.db, &cart_key(token, id), id)?,
        None => vec![],
    };
    let quote = merchant::price(c.release.renderer.as_mut(), c.programs.get(&c.db, id)?, store, &mut lines)?;
    let review = merchant::review(id, &lines, &quote)?;
    let merchant::Quote { subtotal, savings, shipping } = quote;
    Ok(json!({
        "review": review,
        "lines": lines.iter().map(|l| json!({
            "variant": l.variant, "title": l.title, "handle":l.handle,"art":l.art, "price": l.price,
            "quantity": l.quantity, "line": l.price * l.quantity,
        })).collect::<Vec<_>>(),
        "subtotal": subtotal,
        "savings": savings,
        "shipping": shipping,
        "total": subtotal + shipping,
        "notice": message,
    }))
}

pub(super) async fn storefront(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let mut cookie = ctx.get_cookie(&r, "bz_cart");
    let post = r.method == "POST";
    let parts = r.parts(1);
    let Some((&slug, rest)) = parts.split_first() else {
        return Resp::not_found();
    };
    match (post, rest) {
        (true, ["checkout"]) => {
            // A nonempty submission must never fall back to legacy checkout.
            reject_if!(!r.body.is_empty() && r.form.is_empty(), 415, "Expected a checkout form.");
            reject_if!(
                r.query.iter().any(|(k, _)| matches!(k.as_str(), "total" | "review")),
                422,
                "Use the checkout form."
            );
            let Ok(review) = super::checkout::Review::parse(&r.form) else {
                return Resp::text(422, "Invalid checkout confirmation.");
            };
            return checkout(slug.into(), cookie, review, ctx).await;
        }
        (false, ["order", token]) => return order_page(slug.into(), token.to_string(), false, false, ctx).await,
        (_, ["cancelled", token]) => {
            reject_if!(post && field(&r.form, "confirm") != "1", 400, "confirm cancellation");
            return order_page(slug.into(), token.to_string(), true, post, ctx).await;
        }
        _ => {}
    }
    let new_cookie = if post && cookie.is_none() && !matches!(rest, ["save", _]) {
        let Ok(key) = random_token() else {
            return Resp::busy();
        };
        let header = ctx.set_cookie("bz_cart", &key, 30 * 86400);
        cookie = Some(key);
        Some(header)
    } else {
        None
    };
    let catalog = !post && matches!(rest, [] | ["p", _] | ["cart"]) && r.query("q").is_empty();
    let sender = ctx.clone();
    let mut resp = ctx
        .with("storefront", move |c| {
            let saved = r.cookie(&sender.cookie_name("bz_saved"));
            let key = if catalog {
                // Writes here change total_changes. Other connections change data_version.
                let external: i64 = c.db.prepare_cached("PRAGMA data_version")?.query_row([], |r| r.get(0))?;
                let request = (r.uri.path(), &r.query, &cookie, saved);
                let inputs = serde_json::to_vec(&(request, c.db.total_changes(), external))?;
                Some(PageKey::Store(Sha256::digest(inputs).into()))
            } else {
                None
            };
            c.catalog_page(key, |core| shop(core, &r, &sender, cookie.as_deref(), Saved::read(saved)))
        })
        .await;
    resp.cookies.extend(new_cookie);
    resp
}

fn shop(c: &mut Core, r: &Req, ctx: &Ctx, cookie: Option<&str>, mut saved: Saved) -> Result<Resp> {
    let parts = r.parts(1);
    let [slug, rest @ ..] = parts.as_slice() else {
        return Ok(Resp::not_found());
    };
    let Some(store) = db::store_by_slug(&c.db, slug)? else {
        return Ok(Resp::not_found());
    };
    let id = store["id"].as_i64().ok_or("missing store")?;
    let base = format!("/s/{slug}");
    let page = |c: &mut Core, status, view: &str, data| c.render(status, view, &store, data, cookie);
    let post = r.method == "POST";
    if store["published"] != true {
        return if post && matches!(rest, ["save", _]) {
            Ok(Resp::not_found())
        } else {
            page(c, 200, "closed", json!({}))
        };
    }
    let browse = Browse::read(&r.query, slug);
    match (post, rest) {
        (true, ["save", handle]) => {
            let Some(p) = db::product_by_handle(&c.db, id, handle)? else {
                return Ok(Resp::not_found());
            };
            let id = p["id"].as_i64().ok_or("missing product")?;
            let Some(list) = saved.update(id, field(&r.form, "save") == "1") else {
                return Ok(Resp::text(422, "Remove a saved item before saving more than 100."));
            };
            let target = if field(&r.form, "return") == "product" {
                format!("{base}/p/{handle}")
            } else {
                format!("{base}{}#collection", browse.suffix())
            };
            Ok(Resp::redirect(target).cookie(ctx.set_cookie("bz_saved", &list, 86400 * 90)))
        }
        (false, [] | [""]) => {
            let products = db::products(&c.db, id, true)?;
            let data = if c.release.program.design && c.release.renderer.is_some() {
                let query = ["q", "category", "sort", "view", "page"].map(|key| (key, r.query(key)));
                let ids = saved.for_products(&products);
                Json::Array(vec![Json::Array(products), json!(query), ids.into()])
            } else {
                browse.data(products, &saved)
            };
            page(c, 200, "home", data)
        }
        (false, ["theme.css"]) => c.release.theme.stylesheet(&c.db, &r.uri, &r.headers),
        (false, ["p", handle]) => match db::product_by_handle(&c.db, id, handle)? {
            Some(mut p) => {
                saved.mark(&mut p);
                page(c, 200, "product", json!({ "product": p }))
            }
            None => page(c, 404, "missing", json!({})),
        },
        (false, ["cart"]) => {
            let data = cart_view(c, &store, cookie, notice(r.query("m")))?;
            page(c, 200, "cart", data)
        }
        (true, ["cart", "add"] | ["cart"]) => {
            let action = if rest.len() == 2 { cart::ADD } else { cart::EDIT };
            let items = match cart::parse(action, &r.form) {
                Ok(items) => items,
                Err(message) => return Ok(Resp::text(422, message)),
            };
            let key = cart_key(cookie.ok_or("missing cart cookie")?, id);
            if !db::edit_cart(&mut c.db, c.release.renderer.as_mut(), &key, id, action, &items)? {
                return page(c, 404, "missing", json!({}));
            }
            let notice = if action == cart::ADD { "added" } else { "updated" };
            Ok(Resp::redirect(format!("{base}/cart?m={notice}")))
        }
        _ => page(c, 404, "missing", json!({})),
    }
}

fn pending_page(c: &Core, key: &str, store: &Json, mock: bool) -> Result<Option<Resp>> {
    let Some((token, attached, id)) = db::pending_cart(&c.db, key)? else { return Ok(None) };
    let slug = store["slug"].as_str().ok_or("missing store slug")?;
    let resume = id.as_deref().filter(|id| mock && stripe::valid_id(id, "cs_test_mock_"));
    Ok(Some(Resp::html(409, super::pages::pending_checkout(slug, &token, attached, resume))))
}

async fn checkout(slug: String, cookie: Option<String>, review: super::checkout::Review, ctx: &Arc<Ctx>) -> Resp {
    let Some(cookie) = cookie else {
        return Resp::redirect(format!("/s/{slug}/cart"));
    };
    let Ok(token) = random_token() else {
        return Resp::busy();
    };
    let payments = ctx.stripe.is_some();
    let mock = ctx.mock.is_some();
    let public = ctx.config.public.clone();
    let (slug2, cookie2) = (slug, cookie.clone());
    // Step 1: reserve stock and record a pending order.
    let started = on_owner!(ctx, "checkout", move |c| -> Result<_> {
        let Some(store) = db::store_by_slug(&c.db, &slug2)? else {
            return Ok(Err(Resp::not_found()));
        };
        let blocked = if !payments {
            Some("Checkout isn't available for this store yet.")
        } else if !store["published"].as_bool().unwrap_or(false) {
            Some("This store isn't open yet.")
        } else {
            None
        };
        let key = cart_key(&cookie2, store["id"].as_i64().unwrap_or(0));
        let outcome = match blocked {
            Some(message) => Err(message.to_string()),
            None => {
                // The image owner serializes the check and reservation. Keep the
                // cart claimed even while awaiting the provider's first response.
                if let Some(response) = pending_page(c, &key, &store, mock)? {
                    return Ok(Err(response));
                }
                let program = c.programs.get(&c.db, store["id"].as_i64().ok_or("missing store")?)?;
                db::begin_checkout(
                    &mut c.db,
                    &key,
                    &store,
                    &token,
                    |lines| merchant::plan(c.release.renderer.as_mut(), program, &store, lines, review.total),
                    review.basket.as_deref(),
                    &public,
                )?
            }
        };
        match outcome {
            Ok(pending) => Ok(Ok((store, pending))),
            Err(message) => {
                let data = cart_view(c, &store, Some(&cookie2), Some(&message))?;
                Ok(Err(c.render(409, "cart", &store, data, Some(&cookie2))?))
            }
        }
    });
    let (store, pending) = match started {
        Ok(value) => value,
        Err(response) => return response,
    };
    let stripe = ctx.stripe.as_ref().expect("checked above");
    let created = stripe.create_session(pending.body, &format!("bazaar-checkout-{}", pending.token)).await;
    let order = pending.order;
    match created {
        Ok(session)
            if session["id"].as_str().is_some_and(|id| stripe::valid_id(id, "cs_"))
                && session["url"].as_str().is_some_and(|u| match &ctx.mock {
                    Some(m) => u == format!("{}{}", m.pay_prefix(), session["id"].as_str().unwrap_or_default()),
                    None => u.starts_with("https://checkout.stripe.com/"),
                }) =>
        {
            let id = session["id"].as_str().unwrap_or("").to_owned();
            let url = session["url"].as_str().unwrap_or("").to_owned();
            let session_id = id.clone();
            let confirmed = ctx
                .owner
                .run(move |c| {
                    if mock {
                        return Ok(c
                            .db
                            .prepare(
                                "SELECT 1 FROM orders WHERE id=? AND session=? AND status='pending' AND expires>?",
                            )?
                            .exists(rusqlite::params![order, session_id, db::now()])?);
                    }
                    db::attach_session(&c.db, order, &session_id)
                })
                .await;
            if let Some(Ok(true)) = confirmed {
                eprintln!("event=checkout order={order}");
                return Resp::redirect(url);
            }
            // The URL must never leave the server unless this order owns it.
            if !mock && stripe.expire(&id).await.is_err() {
                eprintln!("event=unattached_session order={order}");
            }
            Resp::text(503, "Checkout unavailable. Please review your cart.")
        }
        other => {
            if let Err(e) = &other {
                eprintln!("event=checkout_failed order={order} error={e}");
            }
            if !mock
                && let Ok(session) = other
                && let Some(id) = session["id"].as_str()
            {
                let _ = stripe.expire(id).await;
            }
            // A timeout can hide an accepted request. Its fixed deadline also
            // bounds the lifetime of a session lost during process shutdown.
            ctx.with("checkout-release", move |c| {
                if mock && !db::abandon_mock(&mut c.db, order)? {
                    let key = cart_key(&cookie, store["id"].as_i64().ok_or("missing store")?);
                    if let Some(response) = pending_page(c, &key, &store, mock)? {
                        return Ok(response);
                    }
                }
                let data = cart_view(c, &store, Some(&cookie), Some("We couldn't start checkout. Please try again."))?;
                c.render(502, "cart", &store, data, Some(&cookie))
            })
            .await
        }
    }
}

fn decision(c: &mut Core, kind: &str, total: i64, facts: Json) -> Result<(&'static str, i64)> {
    let expected = payments::decide(kind, total, &facts)?;
    if let Some(worker) = c.release.renderer.as_mut() {
        let request = serde_json::to_string(&(kind, (total, facts)))?;
        worker.verify_payment(&request, &json!(expected))?;
    }
    Ok(expected)
}

/// Apply a Checkout Session read from Stripe (or from a verified webhook).
fn apply(c: &mut Core, session: &Json) -> Result<()> {
    let Some(id) = session["id"].as_str() else {
        return Ok(());
    };
    let pending: Option<(i64, i64)> = rusqlite::OptionalExtension::optional(c.db.query_row(
        "SELECT id,total FROM orders WHERE session=? AND status='pending'",
        [id],
        |r| r.try_into(),
    ))?;
    let Some((order, total)) = pending else { return Ok(()) };
    let (outcome, amount) = decision(c, "payment/session", total, payments::session_facts(session)?)?;
    match outcome {
        "paid" => {
            let (email, ship_to) = super::checkout::customer(session);
            let paid = db::Paid {
                amount,
                currency: session["currency"].as_str().unwrap_or(""),
                email: &email,
                ship_to: &ship_to,
                payment_intent: session["payment_intent"].as_str().unwrap_or(""),
            };
            match db::mark_paid(&c.db, c.release.renderer.as_mut(), id, &paid)? {
                Ok(true) => eprintln!("event=paid order={order}"),
                Ok(false) => {}
                Err(problem) => return Err(problem.into()),
            }
        }
        "expired" => {
            if db::expire(&mut c.db, order, Some(id))? {
                eprintln!("event=expired order={order}");
            }
        }
        "pending" => {}
        _ => return Err("unexpected session decision".into()),
    }
    Ok(())
}

/// Read the session from Stripe, optionally expiring it first if still open.
async fn sync(ctx: &Arc<Ctx>, session: String, expire_open: bool) -> Result<()> {
    let Some(stripe) = &ctx.stripe else {
        return Ok(());
    };
    let mut s = stripe.session(&session).await?;
    if expire_open && s["status"] == "open" {
        fail_if!(s["id"] != session, "provider session mismatch");
        s = match stripe.expire(&session).await {
            Ok(s) => s,
            // It may have completed in between; read it again.
            Err(_) => stripe.session(&session).await?,
        };
    }
    fail_if!(s["id"] != session, "provider session mismatch");
    ctx.owner.run(move |c| apply(c, &s)).await.ok_or("owner unavailable")??;
    Ok(())
}

async fn order_page(slug: String, token: String, cancel: bool, confirmed: bool, ctx: &Arc<Ctx>) -> Resp {
    reject_if!(!(token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())), 404, "Not found");
    let lookup = || {
        let (store, key) = (slug.clone(), token.clone());
        ctx.owner.run(move |c| db::checkout_for_store(&c.db, &store, &key))
    };
    let Some((status, session)) = (match lookup().await {
        Some(Ok(value)) => value,
        _ => return Resp::busy(),
    }) else {
        return Resp::not_found();
    };
    if cancel && !confirmed {
        let body = if status == "pending" {
            format!(
                "<h1>Cancel checkout?</h1><p>Your cart will be saved.</p><form method=post action='/s/{slug}/cancelled/{token}'><button name=confirm value=1>Cancel checkout</button></form><a href='/s/{slug}/cart'>Back to cart</a>"
            )
        } else {
            format!("<a href='/s/{slug}/order/{token}'>View order</a>")
        };
        return Resp::html(200, super::pages::public("Checkout", &body));
    }
    if status == "pending"
        && let Some(session) = session
        && let Err(e) = sync(ctx, session, cancel).await
    {
        eprintln!("event=sync_failed error={e}");
        if cancel {
            return Resp::busy();
        }
    }
    if cancel {
        return match lookup().await {
            Some(Ok(Some((status, _)))) if status == "expired" => Resp::redirect(format!("/s/{slug}/cart?m=cancelled")),
            Some(Ok(Some(_))) => Resp::redirect(format!("/s/{slug}/order/{token}")),
            _ => Resp::busy(),
        };
    }
    ctx.with("order", move |c| {
        let Some(store) = db::store_by_slug(&c.db, &slug)? else {
            return Ok(Resp::not_found());
        };
        match db::order_by_token(&c.db, &token)? {
            Some(o) if o["store"] == store["id"] => c.render(200, "order", &store, json!({ "order": o }), None),
            _ => c.render(404, "missing", &store, json!({}), None),
        }
    })
    .await
}

pub(super) async fn sync_refund(ctx: &Arc<Ctx>, intent: &str) -> Result<&'static str> {
    let stripe = ctx.stripe.as_ref().ok_or("payments disabled")?;
    // Serialize reads for the same payment, including webhook and admin races.
    let slot = Sha256::digest(intent.as_bytes())[0] as usize % ctx.refunds.len();
    let _guard = ctx.refunds[slot].lock().await;
    let key = intent.to_owned();
    let (revision, total) = ctx
        .owner
        .run(move |c| db::refund_version(&c.db, &key))
        .await
        .ok_or("owner unavailable")??
        .ok_or("refund before payment")?;
    let list = stripe.refunds(intent).await?;
    let facts = payments::refund_facts(&list, intent)?;
    let key = intent.to_owned();
    ctx.owner
        .run(move |c| -> Result<_> {
            let (state, amount) = decision(c, "payment/refunds", total, facts)?;
            fail_if!(!db::record_refund(&c.db, &key, revision, state, amount)?, "refund changed during refresh");
            Ok(state)
        })
        .await
        .ok_or("owner unavailable")?
}

pub(super) async fn webhook(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let Some(stripe) = ctx.stripe.as_ref().filter(|s| s.has_webhook()) else {
        return Resp::not_found();
    };
    reject_if!(
        !stripe.verify(r.header("stripe-signature").unwrap_or(""), &r.body, db::now()),
        400,
        "invalid signature"
    );
    let Ok(event) = serde_json::from_slice::<Json>(&r.body) else {
        return Resp::text(400, "invalid JSON");
    };
    let id = event["id"].as_str().unwrap_or("").to_owned();
    reject_if!(!stripe::valid_id(&id, "evt_"), 400, "invalid event");
    if matches!(
        event["type"].as_str(),
        Some("charge.refunded" | "refund.created" | "refund.updated" | "refund.failed" | "charge.refund.updated")
    ) {
        let Some(intent) = event["data"]["object"]["payment_intent"].as_str().filter(|id| stripe::valid_id(id, "pi_"))
        else {
            return Resp::text(400, "missing payment intent");
        };
        let key = id.clone();
        match ctx.owner.run(move |c| c.db.prepare_cached("SELECT 1 FROM events WHERE id=?")?.exists([key])).await {
            Some(Ok(true)) => return Resp::text(200, "ok"),
            Some(Ok(false)) => (),
            _ => return Resp::busy(),
        }
        if sync_refund(ctx, intent).await.is_err() {
            return Resp::busy();
        }
    }
    ctx.with("webhook", move |c| {
        let ok = Resp::text(200, "ok");
        if c.db.prepare_cached("SELECT 1 FROM events WHERE id=?")?.exists([&id])? {
            return Ok(ok);
        }
        let object = &event["data"]["object"];
        if payments::session_event(event["type"].as_str().unwrap_or(""), object)? {
            apply(c, object)?;
        }
        db::first_event(&c.db, &id)?;
        Ok(ok)
    })
    .await
}

async fn reconcile_one(ctx: Arc<Ctx>, (order, session, expires, refund): db::Due) {
    let result = if let Some(intent) = refund {
        sync_refund(&ctx, &intent).await.map(|_| ())
    } else if let Some(session) = session {
        sync(&ctx, session, db::now() >= expires).await
    } else {
        let mock = ctx.mock.is_some();
        ctx.owner
            .run(move |c| {
                if mock && db::abandon_mock(&mut c.db, order)? {
                    return Ok(());
                }
                db::expire(&mut c.db, order, None).map(|_| ())
            })
            .await
            .unwrap_or_else(|| Err("owner unavailable".into()))
    };
    let failed = result.is_err();
    if failed {
        eprintln!("event=reconcile_failed order={order}")
    }
    ctx.owner.run(move |c| db::retry(&c.db, order, failed)).await;
}

/// Keep four requests in flight at most. Move the cursor past every
/// attempted row, even if the provider stays unavailable for that order.
pub(super) async fn reconcile(ctx: Arc<Ctx>) {
    // Freeze each sweep's upper bound so continuous arrivals cannot
    // prevent a return to earlier orders.
    let (mut cursor, mut end) = (0, 0);
    loop {
        tokio::time::sleep(Duration::from_secs(ctx.config.reconcile_every)).await;
        let grace = ctx.config.pending_grace;
        let Some(Ok((page, through))) = ctx
            .owner
            .run(move |c| {
                let at = db::now();
                let through = if cursor == 0 { db::last_order(&c.db)? } else { end };
                db::due(&c.db, cursor, at - grace, at, through).map(|page| (page, through))
            })
            .await
        else {
            continue;
        };
        end = through;
        cursor = page.last().filter(|row| page.len() == 50 && row.0 < end).map_or(0, |row| row.0);
        let mut jobs = tokio::task::JoinSet::new();
        for row in page {
            if jobs.len() >= 4 {
                jobs.join_next().await;
            }
            jobs.spawn(reconcile_one(ctx.clone(), row));
        }
        while jobs.join_next().await.is_some() {}
    }
}
