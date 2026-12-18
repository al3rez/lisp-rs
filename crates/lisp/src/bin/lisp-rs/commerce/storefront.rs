//! Shopper routes, stock reservations and payment reconciliation.
use super::catalog::{Browse, Saved};
use super::{
    Core, Ctx, Json, PageKey, Req, Resp, Result, cart_key, db, field, merchant, random_token,
    stripe,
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

pub(super) async fn storefront(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let mut cookie = ctx.get_cookie(&r, "bz_cart");
    let post = r.method == "POST";
    let parts = r.parts(1);
    let Some((&slug, rest)) = parts.split_first() else {
        return Resp::not_found();
    };
    match (post, rest) {
        (true, ["checkout"]) => {
            let total = field(&r.form, "total").parse().ok();
            return checkout(slug.into(), cookie, total, ctx).await;
        }
        (false, [action @ ("order" | "cancelled"), token]) => {
            return order_page(slug.into(), token.to_string(), *action == "cancelled", ctx).await;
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
    let catalog = !post && matches!(rest, [] | ["p", _]) && r.query("q").is_empty();
    let sender = ctx.clone();
    let mut resp = ctx
        .with("storefront", move |c| {
            let saved = r.cookies.get(&sender.cookie_name("bz_saved"));
            let key = if catalog {
                // Writes here change total_changes. Other connections change data_version.
                let external: i64 =
                    c.db.prepare_cached("PRAGMA data_version")?
                        .query_row([], |r| r.get(0))?;
                let request = (&r.path, &r.query, &cookie, saved);
                let inputs = serde_json::to_vec(&(request, c.db.total_changes(), external))?;
                Some(PageKey::Store(Sha256::digest(inputs).into()))
            } else {
                None
            };
            c.catalog_page(key, |core| {
                shop(core, &r, &sender, cookie.as_deref(), Saved::read(saved))
            })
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
    let page =
        |c: &mut Core, status, view: &str, data| c.render(status, view, &store, data, cookie);
    let post = r.method == "POST";
    if store["published"] != true {
        return if post && matches!(rest, ["save", _]) {
            Ok(Resp::not_found())
        } else {
            page(c, 200, "closed", json!({}))
        };
    }
    let browse = Browse::read(r, slug);
    match (post, rest) {
        (true, ["save", handle]) => {
            let Some(p) = db::product_by_handle(&c.db, id, handle)? else {
                return Ok(Resp::not_found());
            };
            let id = p["id"].as_i64().ok_or("missing product")?;
            let Some(list) = saved.update(id, field(&r.form, "save") == "1") else {
                return Ok(Resp::text(
                    422,
                    "Remove a saved item before saving more than 100.",
                ));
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
            let data = cart_view(c, &store, cookie, notice(r.query("m")))?;
            page(c, 200, "cart", data)
        }
        (true, ["cart", "add"]) => {
            let key = cart_key(cookie.unwrap_or_default(), id);
            let variant = field(&r.form, "variant").parse().unwrap_or(0);
            let quantity = field(&r.form, "quantity").parse().unwrap_or(1);
            if db::add_to_cart(&c.db, &key, id, variant, quantity)? {
                Ok(Resp::redirect(format!("{base}/cart?m=added")))
            } else {
                page(c, 404, "missing", json!({}))
            }
        }
        (true, ["cart"]) => {
            let key = cart_key(cookie.unwrap_or_default(), id);
            if db::cart_store(&c.db, &key)? == Some(id) {
                for (k, v) in &r.form {
                    if let Some(variant) = k.strip_prefix('q').and_then(|v| v.parse().ok()) {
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
                        Ok(Err(c.render(409, "cart", &store, data, Some(&cookie2))?))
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
    let token = &pending.token;
    let body = {
        let mut form = form_urlencoded::Serializer::new(String::new());
        let mut set = |key: &str, value: &str| {
            form.append_pair(key, value);
        };
        set("mode", "payment");
        set(
            "success_url",
            &format!("{public}/s/{slug}/order/{token}?session_id={{CHECKOUT_SESSION_ID}}"),
        );
        set(
            "cancel_url",
            &format!("{public}/s/{slug}/cancelled/{token}"),
        );
        set("client_reference_id", &pending.order.to_string());
        set("metadata[order]", token);
        set("metadata[store]", &slug);
        set("expires_at", &(db::now() + 30 * 60 + 5).to_string());
        set(
            "payment_intent_data[description]",
            &format!("{name} order #{}", pending.number),
        );
        let rate = "shipping_options[0][shipping_rate_data]";
        let label = if pending.shipping == 0 {
            "Free shipping"
        } else {
            "Standard shipping"
        };
        set(&format!("{rate}[type]"), "fixed_amount");
        set(
            &format!("{rate}[fixed_amount][amount]"),
            &pending.shipping.to_string(),
        );
        set(&format!("{rate}[fixed_amount][currency]"), "usd");
        set(&format!("{rate}[display_name]"), label);
        for country in ["US", "CA", "GB", "AU", "NZ", "IE", "DE", "FR", "NL", "SE"] {
            set("shipping_address_collection[allowed_countries][]", country);
        }
        for (i, line) in pending.lines.iter().enumerate() {
            let p = format!("line_items[{i}]");
            set(&format!("{p}[quantity]"), &line.quantity.to_string());
            set(&format!("{p}[price_data][currency]"), "usd");
            set(
                &format!("{p}[price_data][unit_amount]"),
                &line.price.to_string(),
            );
            set(&format!("{p}[price_data][product_data][name]"), &line.title);
        }
        form.finish()
    };
    let created = stripe
        .create_session(body, &format!("bazaar-checkout-{token}"))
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
                c.render(502, "cart", &store, data, Some(&cookie))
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

async fn order_page(slug: String, token: String, cancel: bool, ctx: &Arc<Ctx>) -> Resp {
    let valid = token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit());
    if valid {
        let key = token.clone();
        let session = ctx
            .owner
            .run(move |c| -> Result<Option<String>> {
                Ok(db::order_by_token(&c.db, &key)?
                    .filter(|o| o["status"] == "pending")
                    .and_then(|o| o["session"].as_str().map(String::from)))
            })
            .await;
        if let Some(Ok(Some(session))) = session
            && let Err(e) = sync(ctx, session, cancel).await
        {
            eprintln!("event=sync_failed error={e}");
        }
    }
    if cancel {
        return Resp::redirect(format!("/s/{slug}/cart?m=cancelled"));
    }
    if !valid {
        return Resp::not_found();
    }
    ctx.with("order", move |c| {
        let Some(store) = db::store_by_slug(&c.db, &slug)? else {
            return Ok(Resp::not_found());
        };
        match db::order_by_token(&c.db, &token)? {
            Some(o) if o["store"] == store["id"] => {
                c.render(200, "order", &store, json!({ "order": o }), None)
            }
            _ => c.render(404, "missing", &store, json!({}), None),
        }
    })
    .await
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
