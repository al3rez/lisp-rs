//! Shopper routes, stock reservations and payment reconciliation.
use super::catalog::{Browse, Saved};
use super::{
    Core, Ctx, Json, Req, Resp, Result, cart_key, db, field, merchant, random_token, stripe,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

fn notice(code: &str) -> Option<&'static str> {
    Some(match code {
        "added" => "Added to your cart.",
        "updated" => "Cart updated.",
        "cancelled" => "Checkout cancelled. Your cart is saved.",
        _ => return None,
    })
}

fn cart_view(
    c: &mut Core,
    store: &Json,
    cart: Option<&str>,
    message: Option<&str>,
) -> Result<Json> {
    let id = store["id"].as_i64().unwrap_or(0);
    let mut lines = match cart {
        Some(token) => db::cart_lines(&c.db, &cart_key(token, id), id)?,
        None => vec![],
    };
    let merchant::Quote {
        subtotal,
        savings,
        shipping,
    } = merchant::price(c.programs.get(&c.db, id)?, store, &mut lines)?;
    Ok(json!({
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

pub(super) async fn storefront(r: Req, slug: String, rest: Vec<String>, ctx: &Arc<Ctx>) -> Resp {
    let cookie = ctx.get_cookie(&r, "bz_cart");
    let mut saved = Saved::read(r.cookies.get(&ctx.cookie_name("bz_saved")));
    let browse = Browse::read(&r, &slug);
    let post = r.method == "POST";
    let rest_ref: Vec<&str> = rest.iter().map(String::as_str).collect();
    match (post, rest_ref.as_slice()) {
        (true, ["checkout"]) => {
            return checkout(slug, cookie, field(&r.form, "total").parse().ok(), ctx).await;
        }
        (false, ["order", token]) => return order_page(slug, token.to_string(), ctx).await,
        (false, ["cancelled", token]) => return cancelled(slug, token.to_string(), ctx).await,
        _ => {}
    }
    if let (true, ["save", handle]) = (post, rest_ref.as_slice()) {
        let handle = handle.to_string();
        let save = field(&r.form, "save") == "1";
        let product = field(&r.form, "return") == "product";
        let sender = Arc::clone(ctx);
        return ctx
            .with("save item", move |c| {
                let Some(store) = db::store_by_slug(&c.db, &slug)? else {
                    return Ok(Resp::not_found());
                };
                if store["published"] != true {
                    return Ok(Resp::not_found());
                }
                let Some(p) = db::product_by_handle(
                    &c.db,
                    store["id"].as_i64().ok_or("store missing")?,
                    &handle,
                )?
                else {
                    return Ok(Resp::not_found());
                };
                let id = p["id"].as_i64().ok_or("missing product")?;
                let Some(list) = saved.update(id, save) else {
                    return Ok(Resp::text(
                        422,
                        "Remove a saved item before saving more than 100.",
                    ));
                };
                let target = if product {
                    format!("/s/{slug}/p/{handle}")
                } else {
                    format!("/s/{slug}{}#collection", browse.suffix())
                };
                Ok(Resp::redirect(target).cookie(sender.set_cookie("bz_saved", &list, 86400 * 90)))
            })
            .await;
    }
    // Adding to a cart may need a new cart cookie.
    let (cookie, new_cookie) = match (&cookie, post) {
        (None, true) => match random_token() {
            Ok(t) => (
                Some(t.clone()),
                Some(ctx.set_cookie("bz_cart", &t, 30 * 86400)),
            ),
            Err(_) => return Resp::busy(),
        },
        _ => (cookie, None),
    };
    let resp = ctx
        .with("storefront", move |c| {
            let Some(store) = db::store_by_slug(&c.db, &slug)? else {
                return Ok(Resp::not_found());
            };
            let id = store["id"].as_i64().unwrap_or(0);
            let base = format!("/s/{slug}");
            let page = |c: &mut Core, status: u16, view: &str, data: Json| -> Result<Resp> {
                Ok(Resp::html(
                    status,
                    c.render(view, &store, data, cookie.as_deref())?,
                ))
            };
            if !store["published"].as_bool().unwrap_or(false) {
                return page(c, 200, "closed", json!({}));
            }
            let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
            match (post, rest.as_slice()) {
                (false, [] | [""]) => {
                    let products = db::products(&c.db, id, true)?;
                    page(c, 200, "home", browse.data(products, &saved))
                }
                (false, ["theme.css"]) => Ok(Resp::css(c.stylesheet()?)),
                (false, ["p", handle]) => match db::product_by_handle(&c.db, id, handle)? {
                    Some(mut p) => {
                        saved.mark(&mut p);
                        page(c, 200, "product", json!({ "product": p }))
                    }
                    None => page(c, 404, "missing", json!({})),
                },
                (false, ["cart"]) => {
                    let data = cart_view(c, &store, cookie.as_deref(), notice(r.query("m")))?;
                    page(c, 200, "cart", data)
                }
                (true, ["cart", "add"]) => {
                    let key = cart_key(cookie.as_deref().unwrap_or(""), id);
                    let variant = field(&r.form, "variant").parse().unwrap_or(0);
                    let quantity = field(&r.form, "quantity").parse().unwrap_or(1);
                    if db::add_to_cart(&c.db, &key, id, variant, quantity)? {
                        Ok(Resp::redirect(format!("{base}/cart?m=added")))
                    } else {
                        page(c, 404, "missing", json!({}))
                    }
                }
                (true, ["cart"]) => {
                    let key = cart_key(cookie.as_deref().unwrap_or(""), id);
                    if db::cart_store(&c.db, &key)? == Some(id) {
                        for (k, v) in &r.form {
                            if let Some(variant) = k.strip_prefix('q').and_then(|v| v.parse().ok())
                            {
                                let quantity = v.trim().parse().unwrap_or(0);
                                db::set_quantity(&c.db, &key, variant, quantity)?;
                            }
                        }
                        if let Ok(variant) = field(&r.form, "remove").parse() {
                            db::set_quantity(&c.db, &key, variant, 0)?;
                        }
                    }
                    Ok(Resp::redirect(format!("{base}/cart?m=updated")))
                }
                _ => page(c, 404, "missing", json!({})),
            }
        })
        .await;
    match new_cookie {
        Some(cookie) => resp.cookie(cookie),
        None => resp,
    }
}

async fn checkout(
    slug: String,
    cookie: Option<String>,
    expected_total: Option<i64>,
    ctx: &Arc<Ctx>,
) -> Resp {
    let Some(cookie) = cookie else {
        return Resp::redirect(format!("/s/{slug}/cart"));
    };
    let Ok(token) = random_token() else {
        return Resp::busy();
    };
    let payments = ctx.stripe.is_some();
    let (slug2, cookie2) = (slug.clone(), cookie.clone());
    // Step 1: reserve stock and record a pending order.
    let started = ctx
        .owner
        .run(
            move |c| -> Result<std::result::Result<(Json, db::Pending), Resp>> {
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
                        let program = c
                            .programs
                            .get(&c.db, store["id"].as_i64().ok_or("missing store")?)?;
                        db::begin_checkout(
                            &mut c.db,
                            &key,
                            &store,
                            &token,
                            expected_total,
                            program,
                        )?
                    }
                };
                match outcome {
                    Ok(pending) => Ok(Ok((store, pending))),
                    Err(message) => {
                        let data = cart_view(c, &store, Some(&cookie2), Some(&message))?;
                        Ok(Err(Resp::html(
                            409,
                            c.render("cart", &store, data, Some(&cookie2))?,
                        )))
                    }
                }
            },
        )
        .await;
    let (store, pending) = match started {
        Some(Ok(Ok(v))) => v,
        Some(Ok(Err(resp))) => return resp,
        Some(Err(e)) => return Resp::failed("checkout", &e),
        None => return Resp::busy(),
    };
    // Step 2: create the hosted checkout. Prices come from our records only.
    let stripe = ctx.stripe.as_ref().expect("checked above");
    let public = &ctx.config.public;
    let name = store["name"].as_str().unwrap_or("Store");
    let mut form: Vec<(String, String)> = vec![
        ("mode".into(), "payment".into()),
        (
            "success_url".into(),
            format!(
                "{public}/s/{slug}/order/{}?session_id={{CHECKOUT_SESSION_ID}}",
                pending.token
            ),
        ),
        (
            "cancel_url".into(),
            format!("{public}/s/{slug}/cancelled/{}", pending.token),
        ),
        ("client_reference_id".into(), pending.order.to_string()),
        ("metadata[order]".into(), pending.token.clone()),
        ("metadata[store]".into(), slug.clone()),
        ("expires_at".into(), (db::now() + 30 * 60 + 5).to_string()),
        (
            "payment_intent_data[description]".into(),
            format!("{name} order #{}", pending.number),
        ),
        (
            "shipping_options[0][shipping_rate_data][type]".into(),
            "fixed_amount".into(),
        ),
        (
            "shipping_options[0][shipping_rate_data][fixed_amount][amount]".into(),
            pending.shipping.to_string(),
        ),
        (
            "shipping_options[0][shipping_rate_data][fixed_amount][currency]".into(),
            "usd".into(),
        ),
        (
            "shipping_options[0][shipping_rate_data][display_name]".into(),
            if pending.shipping == 0 {
                "Free shipping"
            } else {
                "Standard shipping"
            }
            .into(),
        ),
    ];
    for country in ["US", "CA", "GB", "AU", "NZ", "IE", "DE", "FR", "NL", "SE"] {
        form.push((
            "shipping_address_collection[allowed_countries][]".into(),
            country.into(),
        ));
    }
    for (i, l) in pending.lines.iter().enumerate() {
        let p = format!("line_items[{i}]");
        form.push((format!("{p}[quantity]"), l.quantity.to_string()));
        form.push((format!("{p}[price_data][currency]"), "usd".into()));
        form.push((format!("{p}[price_data][unit_amount]"), l.price.to_string()));
        form.push((
            format!("{p}[price_data][product_data][name]"),
            l.title.clone(),
        ));
    }
    let created = stripe
        .create_session(&form, &format!("bazaar-checkout-{}", pending.token))
        .await;
    let order = pending.order;
    match created {
        Ok(session)
            if session["id"]
                .as_str()
                .is_some_and(|id| stripe::valid_id(id, "cs_"))
                && session["url"].as_str().is_some_and(|u| {
                    u.starts_with("https://checkout.stripe.com/")
                        || ctx
                            .mock
                            .as_ref()
                            .is_some_and(|m| u.starts_with(&m.pay_prefix()))
                }) =>
        {
            let id = session["id"].as_str().unwrap_or("").to_owned();
            let url = session["url"].as_str().unwrap_or("").to_owned();
            ctx.with("attach", move |c| {
                db::attach_session(&c.db, order, &id)?;
                eprintln!("event=checkout order={order}");
                Ok(Resp::redirect(url))
            })
            .await
        }
        other => {
            if let Err(e) = &other {
                eprintln!("event=checkout_failed order={order} error={e}");
            }
            // No session URL reached the customer, so the reservation can go back.
            ctx.with("checkout-release", move |c| {
                db::expire(&mut c.db, order)?;
                let data = cart_view(
                    c,
                    &store,
                    Some(&cookie),
                    Some("We couldn't start checkout. Please try again."),
                )?;
                Ok(Resp::html(
                    502,
                    c.render("cart", &store, data, Some(&cookie))?,
                ))
            })
            .await
        }
    }
}

/// Apply a Checkout Session read from Stripe (or from a verified webhook).
fn apply(c: &mut Core, session: &Json) -> Result<()> {
    let Some(id) = session["id"].as_str() else {
        return Ok(());
    };
    let order: Option<i64> = rusqlite::OptionalExtension::optional(c.db.query_row(
        "SELECT id FROM orders WHERE session=?",
        [id],
        |r| r.get(0),
    ))?;
    let Some(order) = order else {
        return Ok(());
    };
    match (
        session["status"].as_str(),
        session["payment_status"].as_str(),
    ) {
        (Some("complete"), Some("paid" | "no_payment_required")) => {
            let (email, ship_to) = stripe::customer(session);
            let paid = db::Paid {
                amount: session["amount_total"].as_i64().unwrap_or(-1),
                currency: session["currency"].as_str().unwrap_or(""),
                email: &email,
                ship_to: &ship_to,
                payment_intent: session["payment_intent"].as_str().unwrap_or(""),
            };
            match db::mark_paid(&c.db, id, &paid)? {
                Ok(true) => eprintln!("event=paid order={order}"),
                Ok(false) => {}
                Err(problem) => eprintln!("event=payment_mismatch {problem}"),
            }
        }
        (Some("expired"), _) => {
            if db::expire(&mut c.db, order)? {
                eprintln!("event=expired order={order}");
            }
        }
        _ => {}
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
        s = match stripe.expire(&session).await {
            Ok(s) => s,
            // It may have completed in between; read it again.
            Err(_) => stripe.session(&session).await?,
        };
    }
    ctx.owner
        .run(move |c| apply(c, &s))
        .await
        .ok_or("owner unavailable")??;
    Ok(())
}

async fn order_page(slug: String, token: String, ctx: &Arc<Ctx>) -> Resp {
    if !(token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Resp::not_found();
    }
    let t = token.clone();
    let session = ctx
        .owner
        .run(move |c| -> Result<Option<String>> {
            Ok(db::order_by_token(&c.db, &t)?
                .filter(|o| o["status"] == "pending")
                .and_then(|o| o["session"].as_str().map(String::from)))
        })
        .await;
    if let Some(Ok(Some(session))) = session
        && let Err(e) = sync(ctx, session, false).await
    {
        eprintln!("event=sync_failed error={e}");
    }
    ctx.with("order", move |c| {
        let Some(store) = db::store_by_slug(&c.db, &slug)? else {
            return Ok(Resp::not_found());
        };
        match db::order_by_token(&c.db, &token)? {
            Some(o) if o["store"] == store["id"] => {
                let html = c.render("order", &store, json!({ "order": o }), None)?;
                Ok(Resp::html(200, html))
            }
            _ => Ok(Resp::html(
                404,
                c.render("missing", &store, json!({}), None)?,
            )),
        }
    })
    .await
}

async fn cancelled(slug: String, token: String, ctx: &Arc<Ctx>) -> Resp {
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        let session = ctx
            .owner
            .run(move |c| -> Result<Option<String>> {
                Ok(db::order_by_token(&c.db, &token)?
                    .filter(|o| o["status"] == "pending")
                    .and_then(|o| o["session"].as_str().map(String::from)))
            })
            .await;
        if let Some(Ok(Some(session))) = session
            && let Err(e) = sync(ctx, session, true).await
        {
            eprintln!("event=sync_failed error={e}");
        }
    }
    Resp::redirect(format!("/s/{slug}/cart?m=cancelled"))
}

pub(super) async fn webhook(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let Some(stripe) = ctx.stripe.as_ref().filter(|s| s.has_webhook()) else {
        return Resp::not_found();
    };
    if !stripe.verify(r.signature.as_deref().unwrap_or(""), &r.body, db::now()) {
        return Resp::text(400, "invalid signature");
    }
    let Ok(event) = serde_json::from_slice::<Json>(&r.body) else {
        return Resp::text(400, "invalid JSON");
    };
    let id = event["id"].as_str().unwrap_or("").to_owned();
    if !stripe::valid_id(&id, "evt_") {
        return Resp::text(400, "invalid event");
    }
    let done = ctx
        .owner
        .run(move |c| -> Result<()> {
            if c.db
                .prepare("SELECT 1 FROM events WHERE id=?")?
                .exists([&id])?
            {
                return Ok(());
            }
            let object = &event["data"]["object"];
            match event["type"].as_str().unwrap_or("") {
                "checkout.session.completed"
                | "checkout.session.async_payment_succeeded"
                | "checkout.session.expired" => apply(c, object)?,
                "charge.refunded" => {
                    if let Some(intent) = object["payment_intent"].as_str() {
                        db::mark_refunded_by_intent(&c.db, intent)?;
                    }
                }
                _ => {}
            }
            db::first_event(&c.db, &id)?;
            Ok(())
        })
        .await;
    match done {
        Some(Ok(())) => Resp::text(200, "ok"),
        Some(Err(e)) => Resp::failed("webhook", &e),
        None => Resp::busy(),
    }
}

/// Close abandoned checkouts and catch payments whose redirect never arrived.
pub(super) async fn reconcile(ctx: Arc<Ctx>) {
    loop {
        tokio::time::sleep(Duration::from_secs(ctx.config.reconcile_every)).await;
        let grace = ctx.config.pending_grace;
        let Some(Ok(stale)) = ctx
            .owner
            .run(move |c| db::stale_pending(&c.db, grace))
            .await
        else {
            continue;
        };
        for (order, session, expires) in stale {
            match session {
                None => {
                    ctx.owner
                        .run(move |c| {
                            if db::expire(&mut c.db, order).unwrap_or(false) {
                                eprintln!("event=expired order={order} reason=no_session");
                            }
                        })
                        .await;
                }
                Some(session) => {
                    if let Err(e) = sync(&ctx, session, db::now() > expires).await {
                        eprintln!("event=reconcile_failed order={order} error={e}");
                    }
                }
            }
        }
    }
}
