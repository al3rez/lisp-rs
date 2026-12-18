//! Authenticated merchant actions. Resolve the store from the session on every request.
use super::{
    Ctx, Json, Nav, Req, Resp, Result, clean, db, design, field, fields, pages, same, slug_ok,
    slugify,
};
use std::sync::Arc;

fn flash(code: &str) -> Option<&'static str> {
    Some(match code {
        "saved" => "Saved.",
        "created" => "Product added. It's live in your store.",
        "shipped" => "Marked as shipped.",
        "refunded" => "Refund issued. Stripe returns the money to the customer's card.",
        "refund-failed" => {
            "Stripe couldn't issue that refund. Check the Stripe dashboard and try again."
        }
        "refund-confirm" => "Tick the confirmation box to issue a refund.",
        "welcome" => "Your store is open. Add a product to start selling.",
        _ => return None,
    })
}

fn product_input(
    form: &[(String, String)],
    arts: &[String],
) -> std::result::Result<db::ProductInput, String> {
    let title = clean(field(form, "title"), 80, false)
        .filter(|t| !t.is_empty())
        .ok_or("Give the product a title of up to 80 characters.")?;
    let description = clean(field(form, "description"), 1000, true)
        .ok_or("Keep the description under 1,000 characters.")?;
    let handle = match field(form, "handle").trim() {
        "" => slugify(&title),
        h => h.to_lowercase(),
    };
    if !slug_ok(&handle, 60) {
        return Err("URL handles use lowercase letters, numbers and dashes.".into());
    }
    let art = field(form, "art");
    if !arts.iter().any(|a| a == art) {
        return Err("Choose an artwork.".into());
    }
    let status = field(form, "status");
    if !matches!(status, "active" | "draft" | "archived") {
        return Err("Choose a status.".into());
    }
    let (ids, names, prices, stocks) = (
        fields(form, "vid"),
        fields(form, "vname"),
        fields(form, "vprice"),
        fields(form, "vstock"),
    );
    if names.len() > db::MAX_VARIANTS || prices.len() != names.len() {
        return Err("Too many options.".into());
    }
    let mut variants = Vec::new();
    for i in 0..names.len() {
        let name = clean(names[i], 40, false).ok_or("Option names are up to 40 characters.")?;
        let price = prices[i].trim();
        let stock = stocks.get(i).copied().unwrap_or("").trim();
        if name.is_empty() && price.is_empty() {
            continue;
        }
        let cents = pages::parse_dollars(price)
            .filter(|c| (1..=db::MAX_PRICE).contains(c))
            .ok_or_else(|| {
                format!(
                    "Enter a price between $0.01 and $100,000 for “{}”.",
                    if name.is_empty() { "Default" } else { &name }
                )
            })?;
        let stock = if stock.is_empty() {
            None
        } else {
            Some(
                stock
                    .parse::<i64>()
                    .ok()
                    .filter(|s| (0..=1_000_000).contains(s))
                    .ok_or("Stock must be a whole number, or blank to sell without limit.")?,
            )
        };
        let id = ids.get(i).and_then(|v| v.parse::<i64>().ok());
        variants.push((id, name, cents, stock));
    }
    if variants.is_empty() {
        return Err("Add a price.".into());
    }
    if variants.len() > 1 {
        if variants.iter().any(|v| v.1.is_empty()) {
            return Err("Give each option a name, such as a size or colour.".into());
        }
        let mut seen: Vec<&str> = variants.iter().map(|v| v.1.as_str()).collect();
        seen.sort_unstable();
        seen.dedup();
        if seen.len() != variants.len() {
            return Err("Option names must be different.".into());
        }
    }
    Ok(db::ProductInput {
        title,
        handle,
        description,
        art: art.into(),
        status: status.into(),
        variants,
    })
}

pub(super) async fn admin(r: Req, rest: Vec<String>, ctx: &Arc<Ctx>) -> Resp {
    let token = ctx.get_cookie(&r, "bz_session");
    let post = r.method == "POST";
    // Refunds call Stripe outside the owner, so handle them separately.
    if let (true, [orders, id, action]) = (post, rest.as_slice())
        && orders == "orders"
        && action == "refund"
    {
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
        let nav = Nav {
            store: &store,
            csrf: &session.csrf,
            section: rest.first().map_or("home", |s| s.as_str()),
        };
        let id = store["id"].as_i64().unwrap_or(0);
        let m = flash(r.query("m"));
        let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
        Ok(match (post, rest.as_slice()) {
            (false, [] | [""]) => {
                let summary = db::summary(&c.db, id)?;
                let orders = db::orders(&c.db, id, 8)?;
                Resp::html(
                    200,
                    pages::dashboard(
                        &nav,
                        m,
                        &pages::Home {
                            summary: &summary,
                            orders: &orders,
                            release: c.release.version,
                            payments,
                        },
                    ),
                )
            }
            (_, ["design"]) => design::page(c,&nav,&r)?,
            (false,["design.css"])=>Resp::css(format!("{}\n{}",c.stylesheet()?,include_str!("design.css"))),
            (false, ["products"]) => {
                Resp::html(200, pages::product_list(&nav, m, &db::products(&c.db, id, false)?))
            }
            (false, ["products", "new"]) => Resp::html(
                200,
                pages::product_form(
                    &nav,
                    &pages::ProductForm {
                        id: None,
                        product: None,
                        form: None,
                        arts: &c.release.arts,
                        error: None,
                    },
                ),
            ),
            (false, ["products", pid]) => match db::product(&c.db, id, pid.parse().unwrap_or(0))? {
                Some(p) => Resp::html(
                    200,
                    pages::product_form(
                        &nav,
                        &pages::ProductForm {
                            id: p["id"].as_i64(),
                            product: Some(&p),
                            form: None,
                            arts: &c.release.arts,
                            error: m,
                        },
                    ),
                ),
                None => Resp::not_found(),
            },
            (true, ["products", target]) => {
                let existing = if *target == "new" {
                    None
                } else {
                    match target.parse::<i64>().ok().and_then(|p| db::product(&c.db, id, p).ok().flatten()) {
                        Some(p) => p["id"].as_i64(),
                        None => return Ok(Resp::not_found()),
                    }
                };
                let outcome = match product_input(&r.form, &c.release.arts) {
                    Ok(input) => db::save_product(&mut c.db, id, existing, &input)?,
                    Err(message) => Err(message),
                };
                match outcome {
                    Ok(pid) => Resp::redirect(if existing.is_some() {
                        format!("/admin/products/{pid}?m=saved")
                    } else {
                        "/admin/products?m=created".into()
                    }),
                    Err(error) => Resp::html(
                        422,
                        pages::product_form(
                            &nav,
                            &pages::ProductForm {
                                id: existing,
                                product: None,
                                form: Some(&r.form),
                                arts: &c.release.arts,
                                error: Some(&error),
                            },
                        ),
                    ),
                }
            }
            (false, ["orders"]) => Resp::html(200, pages::order_list(&nav, &db::orders(&c.db, id, 200)?)),
            (false, ["orders", oid]) => match db::order(&c.db, id, oid.parse().unwrap_or(0))? {
                Some(o) => Resp::html(200, pages::order_detail(&nav, m, &o)),
                None => Resp::not_found(),
            },
            (true, ["orders", oid, "fulfil"]) => {
                let oid: i64 = oid.parse().unwrap_or(0);
                let tracking = clean(field(&r.form, "tracking"), 60, false).unwrap_or_default();
                db::fulfil(&c.db, id, oid, &tracking)?;
                Resp::redirect(format!("/admin/orders/{oid}?m=shipped"))
            }
            (false, ["settings"]) => Resp::html(
                200,
                pages::settings(
                    &nav,
                    &pages::SettingsForm {
                        themes: &c.release.themes,
                        accents: &c.release.accents,
                        error: None,
                        flash: m,
                    },
                ),
            ),
            (true, ["settings"]) => {
                let f = &r.form;
                let shipping = pages::parse_dollars(field(f, "shipping")).filter(|v| *v <= 100_000);
                let free_over = pages::parse_dollars(field(f, "free_over")).filter(|v| *v <= 10_000_000);
                let settings = match (
                    clean(field(f, "name"), 60, false).filter(|n| !n.is_empty()),
                    clean(field(f, "headline"), 120, false),
                    shipping,
                    free_over,
                ) {
                    (Some(name), Some(headline), Some(shipping), Some(free_over))
                        if c.release.themes.iter().any(|t| t == field(f, "theme"))
                            && c.release.accents.iter().any(|a| a == field(f, "accent")) =>
                    {
                        Some(db::Settings {
                            name,
                            headline,
                            theme: field(f, "theme").into(),
                            accent: field(f, "accent").into(),
                            shipping,
                            free_over,
                            published: field(f, "published") == "1",
                        })
                    }
                    _ => None,
                };
                match settings {
                    Some(s) => {
                        db::save_settings(&c.db, id, &s)?;
                        Resp::redirect("/admin/settings?m=saved")
                    }
                    None => Resp::html(
                        422,
                        pages::settings(
                            &nav,
                            &pages::SettingsForm {
                                themes: &c.release.themes,
                                accents: &c.release.accents,
                                error: Some(
                                    "Check the fields: a name is required, shipping is up to $1,000 \
                                     and the free shipping threshold is up to $100,000.",
                                ),
                                flash: None,
                            },
                        ),
                    ),
                }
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
    let found = ctx
        .owner
        .run(move |c| -> Result<Option<Json>> {
            let Some((session, store)) = c.admin(&token)? else {
                return Ok(None);
            };
            if !same(&csrf, &session.csrf) {
                return Ok(None);
            }
            db::order(&c.db, store["id"].as_i64().unwrap_or(0), order)
        })
        .await;
    let o = match found {
        Some(Ok(Some(o))) if o["status"] == "paid" => o,
        Some(Ok(_)) => return Resp::redirect(format!("/admin/orders/{order}")),
        Some(Err(e)) => return Resp::failed("refund", &e),
        None => return Resp::busy(),
    };
    let (Some(stripe), Some(intent)) = (&ctx.stripe, o["payment_intent"].as_str()) else {
        return Resp::redirect(format!("/admin/orders/{order}?m=refund-failed"));
    };
    let key = format!("bazaar-refund-{}", o["token"].as_str().unwrap_or(""));
    match stripe.refund(intent, &key).await {
        Ok(refund) if matches!(refund["status"].as_str(), Some("succeeded" | "pending")) => {
            ctx.with("refund", move |c| {
                db::mark_refunded(&c.db, order)?;
                eprintln!("event=refund order={order}");
                Ok(Resp::redirect(format!("/admin/orders/{order}?m=refunded")))
            })
            .await
        }
        Ok(_) | Err(_) => Resp::redirect(format!("/admin/orders/{order}?m=refund-failed")),
    }
}
