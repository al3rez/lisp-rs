//! Authenticated merchant actions. Resolve the store from the session on every request.
use super::{
    Ctx, Nav, Req, Resp, clean, db, design, field,
    forms::{flash, product_input, same_revision, settings_input},
    pages, same,
};
use std::sync::Arc;

pub(super) async fn admin(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let token = ctx.get_cookie(&r, "bz_session");
    let post = r.method == "POST";
    // Refunds call Stripe outside the owner, so handle them separately.
    if let (true, ["orders", id, "refund"]) = (post, r.parts(1).as_slice()) {
        let order = id.parse().unwrap_or(0);
        return refund(r, token, order, ctx).await;
    }
    let payments = ctx.payments();
    ctx.with("admin", move |c| {
        let Some((session, store)) = c.admin(&token)? else {
            return Ok(Resp::redirect("/login"));
        };
        if post && !same(field(&r.form, "csrf"), &session.csrf) {
            return Ok(Resp::text(403, "This form expired. Go back, refresh and try again."));
        }
        let rest = r.parts(1);
        let nav = Nav { store: &store, csrf: &session.csrf, section: rest.first().copied().unwrap_or("home") };
        let id = store["id"].as_i64().unwrap_or(0);
        let m = flash(r.query("m"));
        Ok(match (post, rest.as_slice()) {
            (false, [] | [""]) => {
                let home = pages::Home {
                    summary: &db::summary(&c.db, id)?,
                    orders: &db::orders(&c.db, id, 8)?,
                    release: c.release.version,
                    payments,
                };
                Resp::html(200, pages::dashboard(&nav, m, &home))
            }
            (_, ["design"]) => design::page(c, &nav, &r)?,
            (false, ["design.css"]) => c.release.design_css.stylesheet(&c.db, &r.uri, &r.headers)?,
            (false, ["products"]) => Resp::html(200, pages::product_list(&nav, m, &db::products(&c.db, id, false)?)),
            (_, ["products", target]) => {
                // Check the exact product and inventory the merchant saw in
                // the same SQLite transaction that replaces its variants.
                let tx = c.db.transaction()?;
                let product = if *target == "new" {
                    None
                } else {
                    let Some(product) = db::product(&tx, id, target.parse().unwrap_or(0))? else {
                        return Ok(Resp::not_found());
                    };
                    Some(product)
                };
                let existing = product.as_ref().and_then(|p| p["id"].as_i64());
                let revision = product
                    .as_ref()
                    .map(|p| serde_json::to_string(&(id, p)))
                    .transpose()?
                    .map(|text| super::sha256(&text));
                let mut form = pages::ProductForm {
                    revision: revision.as_deref(),
                    id: existing,
                    product: product.as_ref(),
                    arts: &c.release.program.arts,
                    form: None,
                    error: existing.and(m),
                };
                if post {
                    if revision.as_deref().is_some_and(|expected| !same_revision(&r.form, expected)) {
                        form.error = Some("Product or stock changed. Review the latest values before saving.");
                        return Ok(Resp::html(409, pages::product_form(&nav, &form)));
                    }
                    if let Err(message) = super::forms::validate_rows(&r.form, product.as_ref()) {
                        form.error = Some(message);
                        return Ok(Resp::html(422, pages::product_form(&nav, &form)));
                    }
                    let outcome = match product_input(&r.form, &c.release.program.arts) {
                        Ok(input) => db::save_product(&tx, id, existing, &input)?,
                        Err(message) => Err(message),
                    };
                    if outcome.is_ok() {
                        tx.commit()?;
                    }
                    match outcome {
                        Ok(pid) if existing.is_some() => Resp::redirect(format!("/admin/products/{pid}?m=saved")),
                        Ok(_) => Resp::redirect("/admin/products?m=created"),
                        Err(error) => {
                            form.product = None;
                            form.form = Some(&r.form);
                            form.error = Some(&error);
                            Resp::html(422, pages::product_form(&nav, &form))
                        }
                    }
                } else {
                    Resp::html(200, pages::product_form(&nav, &form))
                }
            }
            (false, ["orders"]) => Resp::html(200, pages::order_list(&nav, &db::orders(&c.db, id, 200)?)),
            (false, ["orders", oid]) => match db::order(&c.db, id, oid.parse().unwrap_or(0))? {
                Some(o) => Resp::html(200, pages::order_detail(&nav, m, &o)),
                None => Resp::not_found(),
            },
            (true, ["orders", oid, "fulfil"]) => {
                let oid: i64 = oid.parse().unwrap_or(0);
                let Some(tracking) = clean(field(&r.form, "tracking"), 60, false) else {
                    return Ok(Resp::text(422, "Invalid tracking number."));
                };
                if !db::fulfil(&c.db, id, oid, &tracking)? {
                    return Ok(if db::order(&c.db, id, oid)?.is_none() {
                        Resp::not_found()
                    } else {
                        Resp::text(409, "This order cannot be shipped again.")
                    });
                }
                Resp::redirect(format!("/admin/orders/{oid}?m=shipped"))
            }
            (_, ["settings"]) => {
                let revision = super::sha256(&store.to_string());
                if post && !same_revision(&r.form, &revision) {
                    return Ok(Resp::html(
                        409,
                        pages::settings(
                            &nav,
                            &revision,
                            &c.release.program.themes,
                            &c.release.program.accents,
                            Some("Store settings changed. Review the latest values before saving."),
                            None,
                        ),
                    ));
                }
                if post && let Some(settings) = settings_input(&r.form, &c.release.program) {
                    db::save_settings(&c.db, id, &settings)?;
                    return Ok(Resp::redirect("/admin/settings?m=saved"));
                }
                let error = post.then_some(
                    "Check the fields: a name is required, shipping is up to $1,000 \
                    and the free shipping threshold is up to $100,000.",
                );
                let html = pages::settings(
                    &nav,
                    &revision,
                    &c.release.program.themes,
                    &c.release.program.accents,
                    error,
                    m.filter(|_| !post),
                );
                Resp::html(if post { 422 } else { 200 }, html)
            }
            _ => Resp::not_found(),
        })
    })
    .await
}

async fn refund(r: Req, token: Option<String>, order: i64, ctx: &Arc<Ctx>) -> Resp {
    let csrf = field(&r.form, "csrf").to_owned();
    if field(&r.form, "confirm") != "1" {
        return Resp::redirect(format!("/admin/orders/{order}?m=refund-confirm"));
    }
    let Some(stripe) = &ctx.stripe else { return Resp::redirect(format!("/admin/orders/{order}?m=refund-failed")) };
    let found = on_owner!(ctx, "refund", move |c| -> super::Result<_> {
        let Some((session, _)) = c.admin(&token)? else { return Ok(None) };
        if !same(&csrf, &session.csrf) {
            return Ok(None);
        }
        let Some(o) = db::order(&c.db, session.store, order)? else { return Ok(None) };
        if !o["payment_intent"].as_str().is_some_and(|i| super::stripe::valid_id(i, "pi_"))
            || !db::claim_refund(&c.db, order, db::now())?
        {
            return Ok(None);
        }
        Ok(Some(o))
    });
    let Some(o) = found.filter(|o| o["status"] == "paid") else {
        return Resp::redirect(format!("/admin/orders/{order}"));
    };
    let Some(intent) = o["payment_intent"].as_str() else {
        return Resp::redirect(format!("/admin/orders/{order}?m=refund-failed"));
    };
    let key = format!("bazaar-refund-{}-{}", o["token"].as_str().unwrap_or(""), o["refund_revision"]);
    // Even a failed connection may have sent the request. Resolve its outcome
    // from the provider ledger before accepting a new refund.
    if stripe.refund(intent, &key).await.is_err() {
        eprintln!("event=refund_request_unconfirmed order={order}");
    }
    let notice = match super::storefront::sync_refund(ctx, intent).await {
        Ok("refunded") => "refunded",
        Ok("failed") => "refund-failed",
        Ok("partial") => "refund-partial",
        _ => "refund-pending",
    };
    Resp::redirect(format!("/admin/orders/{order}?m={notice}"))
}
