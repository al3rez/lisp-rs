//! Platform and merchant admin pages. Server-rendered forms, no scripts.
//! Every interpolated value passes through `e`.
use serde_json::Value as Json;
use std::fmt::Write;

pub fn e(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn s<'a>(v: &'a Json, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn n(v: &Json, key: &str) -> i64 {
    v[key].as_i64().unwrap_or(0)
}

pub fn money(cents: i64) -> String {
    let d = (cents / 100).to_string();
    let mut grouped = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("${grouped}.{:02}", cents % 100)
}

pub fn dollars(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// Parse "18", "18.5", "$1,234.56" into cents.
pub fn parse_dollars(text: &str) -> Option<i64> {
    let t: String = text
        .trim()
        .trim_start_matches('$')
        .chars()
        .filter(|c| *c != ',')
        .collect();
    let (whole, frac) = t.split_once('.').unwrap_or((&t, ""));
    if whole.is_empty() && frac.is_empty()
        || whole.len() > 8
        || frac.len() > 2
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let frac: i64 = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 10,
        _ => frac.parse().ok()?,
    };
    whole.checked_mul(100)?.checked_add(frac)
}

pub struct Nav<'a> {
    pub store: &'a Json,
    pub csrf: &'a str,
    pub section: &'a str,
}

fn document(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=en><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>{}</title><link rel=stylesheet href=/assets/admin.css><body>{body}</body></html>",
        e(title)
    )
}

pub fn public(title: &str, body: &str) -> String {
    document(
        title,
        &format!(
            "<header class=pub><a class=logo href=/>Bazaar</a><nav>\
             <a href=/login>Log in</a><a class=button href=/signup>Open a store</a></nav></header>\
             <main class=narrow>{body}</main>"
        ),
    )
}

pub fn admin(nav: &Nav, title: &str, flash: Option<&str>, body: &str) -> String {
    let link = |href: &str, label: &str, key: &str| {
        format!(
            "<a href={href}{}>{label}</a>",
            if nav.section == key {
                " aria-current=page"
            } else {
                ""
            }
        )
    };
    let flash = flash
        .map(|f| format!("<p class=flash role=status>{}</p>", e(f)))
        .unwrap_or_default();
    document(
        &format!("{title} · {}", s(nav.store, "name")),
        &format!(
            "<div class=shell><aside><a class=logo href=/admin>Bazaar</a>\
             <p class=store-name>{name}</p><nav>{}{}{}{}{}</nav>\
             <a class=view href=/s/{slug}>View store ↗</a>\
             <form method=post action=/logout><input type=hidden name=csrf value={csrf}>\
             <button class=link>Log out</button></form></aside>\
             <main><h1>{}</h1>{flash}{body}</main></div>",
            link("/admin", "Home", "home"),
            link("/admin/design", "Design", "design"),
            link("/admin/products", "Products", "products"),
            link("/admin/orders", "Orders", "orders"),
            link("/admin/settings", "Settings", "settings"),
            e(title),
            name = e(s(nav.store, "name")),
            slug = e(s(nav.store, "slug")),
            csrf = e(nav.csrf),
        ),
    )
}

pub fn landing(stores: &[(String, String)]) -> String {
    let mut list = String::new();
    for (slug, name) in stores {
        let _ = write!(list, "<li><a href=/s/{}>{}</a></li>", e(slug), e(name));
    }
    let spotlight = if let Some((_, name)) = stores.iter().find(|(slug, _)| slug == "fieldwork") {
        format!(
            r#"<section class=spotlight><div><p>Featured store</p><h1>{}</h1>
            <a class=button href=/s/fieldwork>Shop the collection →</a></div>
            <img src=/assets/fieldwork.webp width=1774 height=887 alt="Handmade pottery in the studio"></section>"#,
            e(name)
        )
    } else {
        String::new()
    };
    let directory = if list.is_empty() {
        "<section><h1>Open your first store</h1><p>List products and preview your storefront before publishing.</p><a class=button href=/signup>Open a store</a></section>".to_owned()
    } else {
        format!("<section><h2>Stores on Bazaar</h2><ul class=stores>{list}</ul></section>")
    };
    document(
        "Bazaar",
        &format!(
            r#"<div class=marketplace>
        <header class=pub><a class=logo href=/>Bazaar</a><nav>
        <a href=/login>Log in</a><a class=button href=/signup>Open a store</a></nav></header>
        <main>{spotlight}{directory}<p><a href=/classic>Explore the April 2000 shopping demo</a></p><p class=muted>Demo stores · Test payments only</p></main></div>"#
        ),
    )
}

fn error_box(error: Option<&str>) -> String {
    error
        .map(|m| format!("<p class=error role=alert>{}</p>", e(m)))
        .unwrap_or_default()
}

pub fn signup(error: Option<&str>, form: &[(String, String)]) -> String {
    let get = |k: &str| e(super::field(form, k));
    public(
        "Open a store",
        &format!(
            "<h1>Open a store</h1>{}<form method=post action=/signup class=stack>\
             <label>Store name<input name=name required maxlength=60 value=\"{}\"></label>\
             <label>Store address<span class=hint>Lowercase letters, numbers and dashes</span>\
             <span class=prefix><span>/s/</span><input name=slug required minlength=3 maxlength=30 \
             pattern=\"[a-z0-9\\-]+\" value=\"{}\"></span></label>\
             <label>Email<input name=email type=email required autocomplete=username value=\"{}\"></label>\
             <label>Password<span class=hint>At least 10 characters</span>\
             <input name=password type=password required minlength=10 autocomplete=new-password></label>\
             <button class=primary>Create store</button></form>\
             <p>Already have a store? <a href=/login>Log in</a></p>",
            error_box(error),
            get("name"),
            get("slug"),
            get("email")
        ),
    )
}

pub fn login(error: Option<&str>, email: &str) -> String {
    public(
        "Log in",
        &format!(
            "<h1>Log in</h1>{}<form method=post action=/login class=stack>\
             <label>Email<input name=email type=email required autocomplete=username value=\"{}\"></label>\
             <label>Password<input name=password type=password required autocomplete=current-password></label>\
             <button class=primary>Log in</button></form>\
             <p>New here? <a href=/signup>Open a store</a></p>",
            error_box(error),
            e(email)
        ),
    )
}

fn status_badge(order: &Json) -> String {
    let status = s(order, "status");
    let label = match (status, s(order, "fulfillment")) {
        ("paid", "fulfilled") => "Fulfilled",
        ("paid", _) => "Paid · to ship",
        ("pending", _) => "Awaiting payment",
        ("refunded", _) => "Refunded",
        _ => "Expired",
    };
    format!("<span class=\"badge {}\">{label}</span>", e(status))
}

fn order_rows(orders: &[Json]) -> String {
    if orders.is_empty() {
        return "<p class=muted>No orders yet. Orders appear here once a customer checks out.</p>"
            .into();
    }
    let mut rows = String::new();
    for o in orders {
        let _ = write!(
            rows,
            "<tr><td><a href=/admin/orders/{}>#{}</a></td><td>{}</td><td>{}</td><td class=num>{}</td></tr>",
            n(o, "id"),
            n(o, "number"),
            if s(o, "email").is_empty() {
                "—".into()
            } else {
                e(s(o, "email"))
            },
            status_badge(o),
            money(n(o, "total"))
        );
    }
    format!(
        "<table><thead><tr><th>Order</th><th>Customer</th><th>Status</th>\
         <th class=num>Total</th></tr></thead><tbody>{rows}</tbody></table>"
    )
}

pub struct Home<'a> {
    pub summary: &'a super::db::Summary,
    pub orders: &'a [Json],
    pub release: i64,
    pub payments: &'static str,
}

pub fn dashboard(nav: &Nav, flash: Option<&str>, h: &Home) -> String {
    let setup = if h.summary.products == 0 {
        "<div class=callout><h2>Add your first product</h2><p>Give it a name, price and \
         artwork. It goes live on your store as soon as you save.</p>\
         <a class=button href=/admin/products/new>Add product</a></div>"
    } else {
        ""
    };
    let payments = h.payments;
    admin(
        nav,
        "Home",
        flash,
        &format!(
            "{setup}<div class=stats>\
             <div><span>Revenue</span><strong>{}</strong></div>\
             <div><span>Paid orders</span><strong>{}</strong></div>\
             <div><span>To ship</span><strong>{}</strong></div>\
             <div><span>Products</span><strong>{}</strong></div></div>\
             <h2>Recent orders</h2>{}\
             <p class=muted>Payments: {payments}. Storefront design release r{}.</p>",
            money(h.summary.revenue),
            h.summary.paid_orders,
            h.summary.to_fulfil,
            h.summary.products,
            order_rows(h.orders),
            h.release
        ),
    )
}

pub fn product_list(nav: &Nav, flash: Option<&str>, products: &[Json]) -> String {
    let mut rows = String::new();
    for p in products {
        let stock: Vec<i64> = p["variants"]
            .as_array()
            .map(|vs| vs.iter().filter_map(|v| v["stock"].as_i64()).collect())
            .unwrap_or_default();
        let stock = if stock.is_empty() {
            "Not tracked".into()
        } else {
            format!("{} in stock", stock.iter().sum::<i64>())
        };
        let _ = write!(
            rows,
            "<tr><td><a href=/admin/products/{}>{}</a></td><td><span class=\"badge {}\">{}</span></td>\
             <td>{stock}</td><td class=num>{}</td></tr>",
            n(p, "id"),
            e(s(p, "title")),
            e(s(p, "status")),
            e(s(p, "status")),
            money(n(p, "price_from"))
        );
    }
    let table = if rows.is_empty() {
        "<p class=muted>No products yet.</p>".into()
    } else {
        format!(
            "<table><thead><tr><th>Product</th><th>Status</th><th>Inventory</th>\
             <th class=num>Price</th></tr></thead><tbody>{rows}</tbody></table>"
        )
    };
    admin(
        nav,
        "Products",
        flash,
        &format!("<p><a class=button href=/admin/products/new>Add product</a></p>{table}"),
    )
}

pub struct ProductForm<'a> {
    pub id: Option<i64>,
    pub product: Option<&'a Json>,
    pub form: Option<&'a [(String, String)]>,
    pub arts: &'a [String],
    pub error: Option<&'a str>,
}

pub fn product_form(nav: &Nav, f: &ProductForm) -> String {
    let value = |key: &str| -> String {
        match (f.form, f.product) {
            (Some(form), _) => super::field(form, key).into(),
            (None, Some(p)) => s(p, key).into(),
            _ => String::new(),
        }
    };
    let art = value("art");
    let status = match value("status").as_str() {
        "" => "active".to_string(),
        s => s.to_string(),
    };
    let mut arts = String::new();
    for a in f.arts {
        let _ = write!(
            arts,
            "<label class=swatch><input type=radio name=art value=\"{0}\"{1}><span>{0}</span></label>",
            e(a),
            if *a == art || (art.is_empty() && *a == f.arts[0]) {
                " checked"
            } else {
                ""
            }
        );
    }
    let mut statuses = String::new();
    for (v, label) in [
        ("active", "Active, visible in store"),
        ("draft", "Draft, hidden"),
        ("archived", "Archived"),
    ] {
        let _ = write!(
            statuses,
            "<option value={v}{}>{label}</option>",
            if status == v { " selected" } else { "" }
        );
    }
    // Variant rows: submitted values, saved variants, or one blank default.
    let mut variants: Vec<(String, String, String, String)> = match (f.form, f.product) {
        (Some(form), _) => {
            let all = |k: &str| super::fields(form, k);
            let (ids, names, prices, stocks) =
                (all("vid"), all("vname"), all("vprice"), all("vstock"));
            (0..names.len())
                .map(|i| {
                    let at = |v: &Vec<&str>| v.get(i).copied().unwrap_or("").to_string();
                    (at(&ids), at(&names), at(&prices), at(&stocks))
                })
                .collect()
        }
        (None, Some(p)) => p["variants"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| {
                (
                    n(v, "id").to_string(),
                    s(v, "name").into(),
                    dollars(n(v, "price")),
                    v["stock"]
                        .as_i64()
                        .map(|x| x.to_string())
                        .unwrap_or_default(),
                )
            })
            .collect(),
        _ => vec![],
    };
    if variants.is_empty() {
        variants.push((String::new(), String::new(), String::new(), String::new()));
    }
    let rows_wanted = (variants.len() + 2).min(super::db::MAX_VARIANTS);
    while variants.len() < rows_wanted {
        variants.push((String::new(), String::new(), String::new(), String::new()));
    }
    let mut rows = String::new();
    for (i, (id, name, price, stock)) in variants.iter().enumerate() {
        let _ = write!(
            rows,
            "<tr><td><input type=hidden name=vid value=\"{}\"><input name=vname aria-label=\"Option name\" \
             placeholder=\"{}\" maxlength=40 value=\"{}\"></td>\
             <td><input name=vprice aria-label=Price inputmode=decimal placeholder=0.00 value=\"{}\"></td>\
             <td><input name=vstock aria-label=Stock inputmode=numeric placeholder=\"Not tracked\" value=\"{}\"></td></tr>",
            e(id),
            if i == 0 { "Default" } else { "e.g. Large" },
            e(name),
            e(price),
            e(stock)
        );
    }
    let action = f.id.map_or("/admin/products/new".to_string(), |id| {
        format!("/admin/products/{id}")
    });
    let title = if f.id.is_some() {
        "Edit product"
    } else {
        "Add product"
    };
    let view = match (f.id, f.product) {
        (Some(_), Some(p)) if s(p, "status") == "active" => format!(
            "<p><a href=/s/{}/p/{}>View in store ↗</a></p>",
            e(s(nav.store, "slug")),
            e(s(p, "handle"))
        ),
        _ => String::new(),
    };
    admin(
        nav,
        title,
        None,
        &format!(
            "{view}{}<form method=post action={action} class=stack>\
             <input type=hidden name=csrf value={}>\
             <label>Title<input name=title required maxlength=80 value=\"{}\"></label>\
             <label>URL handle<span class=hint>Leave blank to make one from the title</span>\
             <input name=handle maxlength=60 pattern=\"[a-z0-9\\-]*\" value=\"{}\"></label>\
             <label>Description<textarea name=description rows=4 maxlength=1000>{}</textarea></label>\
             <fieldset><legend>Artwork</legend><div class=swatches>{arts}</div></fieldset>\
             <label>Status<select name=status>{statuses}</select></label>\
             <fieldset><legend>Options and prices</legend>\
             <p class=hint>Use one row for a single product. Add rows for sizes or colours. \
             Clear a name to remove that option. Leave stock blank to sell without limit.</p>\
             <table class=variants><thead><tr><th>Option</th><th>Price ($)</th><th>Stock</th></tr></thead>\
             <tbody>{rows}</tbody></table></fieldset>\
             <button class=primary>Save product</button></form>",
            error_box(f.error),
            e(nav.csrf),
            e(&value("title")),
            e(&value("handle")),
            e(&value("description")),
        ),
    )
}

pub fn order_list(nav: &Nav, orders: &[Json]) -> String {
    admin(nav, "Orders", None, &order_rows(orders))
}

pub fn order_detail(nav: &Nav, flash: Option<&str>, o: &Json) -> String {
    let mut items = String::new();
    for i in o["items"].as_array().into_iter().flatten() {
        let _ = write!(
            items,
            "<tr><td>{}</td><td>{}</td><td class=num>{}</td></tr>",
            e(s(i, "title")),
            n(i, "quantity"),
            money(n(i, "line"))
        );
    }
    let csrf = e(nav.csrf);
    let id = n(o, "id");
    let actions = match (s(o, "status"), s(o, "fulfillment")) {
        ("paid", "unfulfilled") => format!(
            "<form method=post action=/admin/orders/{id}/fulfil class=inline>\
             <input type=hidden name=csrf value={csrf}>\
             <label>Tracking number<span class=hint>Optional</span><input name=tracking maxlength=60></label>\
             <button class=primary>Mark as shipped</button></form>\
             <form method=post action=/admin/orders/{id}/refund class=inline>\
             <input type=hidden name=csrf value={csrf}>\
             <label class=check><input type=checkbox name=confirm value=1 required> \
             Return the full amount to the customer's card</label>\
             <button class=danger>Refund {} in full</button></form>",
            money(n(o, "total"))
        ),
        ("paid", _) => format!(
            "<form method=post action=/admin/orders/{id}/refund class=inline>\
             <input type=hidden name=csrf value={csrf}>\
             <label class=check><input type=checkbox name=confirm value=1 required> \
             Return the full amount to the customer's card</label>\
             <button class=danger>Refund {} in full</button></form>",
            money(n(o, "total"))
        ),
        _ => String::new(),
    };
    let customer = if s(o, "email").is_empty() {
        String::new()
    } else {
        format!(
            "<h2>Customer</h2><p>{}<br>{}</p>",
            e(s(o, "email")),
            e(s(o, "ship_to"))
        )
    };
    let tracking = if s(o, "tracking").is_empty() {
        String::new()
    } else {
        format!("<p>Tracking: {}</p>", e(s(o, "tracking")))
    };
    admin(
        nav,
        &format!("Order #{}", n(o, "number")),
        flash,
        &format!(
            "<p>{}</p>{tracking}<table><thead><tr><th>Item</th><th>Qty</th><th class=num>Total</th></tr></thead>\
             <tbody>{items}</tbody></table>\
             {}<dl class=totals><dt>Subtotal</dt><dd>{}</dd><dt>Shipping</dt><dd>{}</dd>\
             <dt>Total</dt><dd><strong>{}</strong></dd></dl>{customer}{actions}\
             <p><a href=/admin/orders>← All orders</a></p>",
            status_badge(o),
            if n(o, "savings") > 0 {
                format!("<p>Promotion saved {}</p>", money(n(o, "savings")))
            } else {
                String::new()
            },
            money(n(o, "subtotal")),
            money(n(o, "shipping")),
            money(n(o, "total"))
        ),
    )
}

pub struct SettingsForm<'a> {
    pub themes: &'a [String],
    pub accents: &'a [String],
    pub error: Option<&'a str>,
    pub flash: Option<&'a str>,
}

pub fn settings(nav: &Nav, f: &SettingsForm) -> String {
    let store = nav.store;
    let choice = |name: &str, list: &[String], current: &str| {
        let mut out = String::new();
        for v in list {
            let _ = write!(
                out,
                "<label class=swatch><input type=radio name={name} value=\"{0}\"{1}><span>{0}</span></label>",
                e(v),
                if v == current { " checked" } else { "" }
            );
        }
        out
    };
    admin(
        nav,
        "Settings",
        f.flash,
        &format!(
            "{}<form method=post action=/admin/settings class=stack>\
             <input type=hidden name=csrf value={}>\
             <label>Store name<input name=name required maxlength=60 value=\"{}\"></label>\
             <label>Headline<input name=headline maxlength=120 value=\"{}\"></label>\
             <fieldset><legend>Theme</legend><div class=swatches>{}</div></fieldset>\
             <fieldset><legend>Accent colour</legend><div class=swatches>{}</div></fieldset>\
             <label>Flat shipping rate ($)<input name=shipping inputmode=decimal value=\"{}\"></label>\
             <label>Free shipping over ($)<span class=hint>0 turns free shipping off</span>\
             <input name=free_over inputmode=decimal value=\"{}\"></label>\
             <label class=check><input type=checkbox name=published value=1{}> Store is open to customers</label>\
             <button class=primary>Save settings</button></form>",
            error_box(f.error),
            e(nav.csrf),
            e(s(store, "name")),
            e(s(store, "headline")),
            choice("theme", f.themes, s(store, "theme")),
            choice("accent", f.accents, s(store, "accent")),
            dollars(n(store, "shipping")),
            dollars(n(store, "free_over")),
            if store["published"] == true {
                " checked"
            } else {
                ""
            }
        ),
    )
}

pub fn not_found() -> String {
    public(
        "Not found",
        "<h1>Not found</h1><p>That page doesn't exist. <a href=/>Go home</a></p>",
    )
}

pub fn problem(message: &str) -> String {
    public(
        "Something went wrong",
        &format!(
            "<h1>Something went wrong</h1><p>{}</p><p><a href=/>Go home</a></p>",
            e(message)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_round_trips_through_the_admin_format() {
        assert_eq!(money(123456789), "$1,234,567.89");
        assert_eq!(money(5), "$0.05");
        assert_eq!(parse_dollars("$1,234.5"), Some(123450));
        assert_eq!(parse_dollars("18"), Some(1800));
        assert_eq!(parse_dollars(".99"), Some(99));
        for bad in ["", "1.234", "-1", "1e3", "abc", "999999999"] {
            assert_eq!(parse_dollars(bad), None, "{bad}");
        }
        assert_eq!(parse_dollars(&dollars(4205)), Some(4205));
    }

    #[test]
    fn markup_is_escaped() {
        assert_eq!(
            e("<a href='x'>&\""),
            "&lt;a href=&#39;x&#39;&gt;&amp;&quot;"
        );
    }
}
