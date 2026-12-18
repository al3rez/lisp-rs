//! Self-contained April 2000 exhibit. No merchant, Stripe or identity APIs.
use super::{
    Core, Ctx, Image, Json, PageKey, Req, Resp, Result, Value, db, field, pages::money, random_token, sha256, to_value,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::{Arc, LazyLock};

const COOKIE: &str = "bz_classic";
const LIFETIME: i64 = 90 * 86400;
macro_rules! asset {
    ($name:literal) => {
        concat!("../../../../../../examples/bazaar/classic/", $name)
    };
}
static ITEMS: LazyLock<Vec<Json>> =
    LazyLock::new(|| serde_json::from_str(include_str!(asset!("catalog.json"))).expect("bundled classic catalog"));

// Index only bundled data. Never retain a query, shopper, or rendered
// search page. Lisp values stay on their owner thread.
thread_local! {
    static SEARCH: Vec<(String, Value)> = ITEMS.iter().map(|i| {
        let text = format!("{} {} {} {} {}", i["title"], i["maker"], i["format"], i["tags"], i["description"]);
        (text.to_lowercase().replace('é', "e"), to_value(&listing(i, &Json::Null)).expect("bundled listing"))
    }).collect();
}

pub(super) fn install(image: &mut Image) -> Result<()> {
    for (key, html) in [
        ("classic/bookhead", include_str!(asset!("product.html"))),
        ("classic/header", include_str!(asset!("header.html"))),
        ("classic/browse", include_str!(asset!("browse.html"))),
        ("classic/feature", include_str!(asset!("feature.html"))),
        ("classic/news", include_str!(asset!("news.html"))),
    ] {
        image.bind(key, Value::string(html));
    }
    image.eval_strict("classic.lisp", include_str!(asset!("store.lisp"))).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS classic_sessions(
        token TEXT PRIMARY KEY, data TEXT NOT NULL, expires INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS classic_expiry ON classic_sessions(expires);",
    )?;
    Ok(())
}

fn tagged(item: &Json, tag: &str) -> bool {
    item["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t == tag))
}
fn product(id: &str) -> Option<&'static Json> {
    ITEMS.iter().find(|i| i["id"] == id)
}
fn price(item: &Json) -> i64 {
    item["price"].as_i64().expect("catalog price")
}
// Some browse filters belong to a wider department in the two-row masthead.
fn department(tag: &str) -> &str {
    match tag {
        "Games" | "Plush" => "Toys",
        "Nonfiction" | "Rare" => "Books",
        "Rock" | "Used" => "Music",
        "DVD" | "VHS" | "Documentary" => "Video",
        "Dollar" | "Comics" => "Auctions",
        "Books" | "Music" | "Video" | "Electronics" | "Software" | "Toys" | "Auctions" | "Art" | "zShops" | "Tools"
        | "Garden" => tag,
        _ => "",
    }
}

// The catalog and its photos ship in the same binary. Only exact file names
// in this directory resolve, without any access to the runtime filesystem.
static PHOTOS: include_dir::Dir = include_dir::include_dir!("$CARGO_MANIFEST_DIR/../../examples/bazaar/classic/photos");

fn listing(item: &Json, session: &Json) -> Json {
    let id = item["id"].as_str().unwrap();
    let mut row = item.clone();
    let bid = session["bids"][id].as_i64().unwrap_or(price(item));
    row["amount"] = money(price(item)).into();
    row["auction"] = tagged(item, "Auctions").into();
    row["bid"] = money(bid).into();
    row["rating"] = session["ratings"][id].clone();
    row["saved"] = session["wish"][id].clone();
    row
}

fn basket(session: &Json) -> Json {
    let mut sum = 0;
    let mut count = 0;
    let mut rows = vec![];
    for item in ITEMS.iter() {
        let id = item["id"].as_str().unwrap();
        if let Some(n) = session["cart"][id].as_i64() {
            let cost = price(item) * n;
            sum += cost;
            count += n;
            rows.push(json!({"id":id,"title":item["title"],"format":item["format"],
                "quantity":n,"amount":money(cost)}));
        }
    }
    json!({"rows":rows, "total":money(sum), "count":count})
}

fn change(req: &Req, path: &[&str], session: &mut Json) -> Resp {
    let id = field(&req.form, "id");
    let cart = "/classic/cart";
    let rev = session["rev"].as_i64().unwrap_or_default();
    let dest = match path {
        ["enter"] => {
            session["signed"] = true.into();
            "/classic/account".into()
        }
        ["leave"] => {
            session["signed"] = false.into();
            "/classic".into()
        }
        ["place"] => {
            if rev != field(&req.form, "revision").parse().unwrap_or(-1) {
                return Resp::text(409, "Your basket changed. Return to the cart and review it again.");
            }
            let mut order = basket(session);
            if order["count"] == 0 {
                return Resp::redirect(cart);
            }
            order["number"] = (rev + 1001).into();
            let orders = session["orders"].as_array_mut().unwrap();
            orders.insert(0, order);
            orders.truncate(10);
            session["cart"] = json!({});
            format!("/classic/order/{}", rev + 1001)
        }
        [action] => {
            let Some(item) = product(id) else {
                return Resp::not_found();
            };
            match *action {
                "add" | "quantity" if !tagged(item, "Auctions") => {
                    let n = if *action == "add" {
                        session["cart"][id].as_i64().unwrap_or(0) + 1
                    } else {
                        field(&req.form, "quantity").parse().unwrap_or(-1)
                    };
                    reject_if!(!(0..=99).contains(&n), 400, "Choose a quantity between 0 and 99.");
                    if n == 0 {
                        session["cart"].as_object_mut().unwrap().remove(id);
                    } else {
                        session["cart"][id] = n.into();
                    }
                    cart.into()
                }
                "save" | "remove" => {
                    session["wish"][id] = (*action == "save").into();
                    "/classic/wish".into()
                }
                "bid" if tagged(item, "Auctions") => {
                    let current = session["bids"][id].as_i64().unwrap_or(price(item));
                    session["bids"][id] = (current + 100).into();
                    format!("/classic/item/{id}")
                }
                "rate" => {
                    let score = field(&req.form, "stars").parse::<i64>().unwrap_or(0);
                    reject_if!(!(1..=5).contains(&score), 400, "Choose 1 to 5 stars.");
                    session["ratings"][id] = score.into();
                    "/classic/community".into()
                }
                _ => return Resp::not_found(),
            }
        }
        _ => return Resp::not_found(),
    };
    session["rev"] = (rev + 1).into();
    Resp::redirect(dest)
}

fn page(core: &mut Core, req: &Req, path: &[&str], session: &Json) -> Result<Resp> {
    let mut data = std::collections::BTreeMap::new();
    let mut put = |key: &str, value| {
        data.insert(key.to_owned(), value);
    };
    put("signed", to_value(&session["signed"])?);
    put("revision", to_value(&session["rev"])?);
    let view = match path {
        [] => "home",
        ["search"] | ["wish"] | ["community"] => {
            let q = req.query("q").trim();
            let dept = req.query("dept");
            if q.len() > 256 || dept.len() > 40 {
                return Ok(Resp::text(400, "Search is too long."));
            }
            let words = q.to_lowercase().replace('é', "e");
            let mut rows = Vec::new();
            SEARCH.with(|index| -> Result<()> {
                for (i, (text, base)) in ITEMS.iter().zip(index) {
                    let id = i["id"].as_str().unwrap();
                    let matched = match path[0] {
                        "wish" => session["wish"][id] == true,
                        "community" => !session["ratings"][id].is_null(),
                        _ => (dept.is_empty() || tagged(i, dept)) && words.split_whitespace().all(|w| text.contains(w)),
                    };
                    if !matched {
                        continue;
                    }
                    let from = path[0] == "search" && !department(dept).is_empty() && i["tags"][0] != dept;
                    if !from && ["wish", "ratings", "bids"].iter().all(|&k| session[k][id].is_null()) {
                        rows.push(base.clone());
                    } else {
                        let mut row = listing(i, session);
                        if from {
                            row["from"] = dept.into();
                        }
                        rows.push(to_value(&row)?);
                    }
                }
                Ok(())
            })?;
            if path[0] == "search" {
                put("active", Value::string(department(dept)));
            }
            put("q", Value::string(q));
            put("dept", Value::string(dept));
            put("count", Value::int(rows.len() as i64));
            put("rows", Value::list(rows));
            path[0]
        }
        ["item", id] => {
            let Some(item) = product(id) else {
                return Ok(Resp::not_found());
            };
            // A product may be listed in several departments. Only accept
            // a referring category that actually contains this product.
            let dept = req.query("dept");
            let active = match department(dept) {
                tag if !tag.is_empty() && tagged(item, dept) => Value::string(tag),
                _ => to_value(&item["tags"][0])?,
            };
            put("active", active);
            put("item", to_value(&listing(item, session))?);
            let related: Vec<_> = ITEMS
                .iter()
                .filter(|i| i["id"] != *id && i["tags"][0] == item["tags"][0])
                .take(4)
                .map(|i| to_value(&listing(i, session)))
                .collect::<Result<_>>()?;
            put("related", Value::list(related));
            "item"
        }
        ["cart" | "checkout"] => {
            put("basket", to_value(&basket(session))?);
            path[0]
        }
        ["account"] => {
            let orders: Vec<_> = session["orders"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| json!({"number":o["number"],"total":o["total"]}))
                .collect();
            put("orders", to_value(&Json::Array(orders))?);
            "account"
        }
        ["order", number] => {
            let n = number.parse::<i64>().unwrap_or_default();
            let Some(order) = session["orders"].as_array().unwrap().iter().find(|o| o["number"] == n) else {
                return Ok(Resp::not_found());
            };
            put("basket", to_value(order)?);
            "order"
        }
        ["cards"] => {
            let card = match req.query("card") {
                "birthday" => "Happy Birthday!",
                "thanks" => "Thank you!",
                _ => "Wish you were here!",
            };
            put("card", Value::string(card));
            "cards"
        }
        ["help"] => "help",
        _ => return Ok(Resp::not_found()),
    };
    let args = [Value::string(view), Value::object(data)];
    Ok(Resp::html(200, core.render_lisp("classic/render", &args)?))
}

pub(super) async fn route(req: Req, ctx: &Arc<Ctx>) -> Resp {
    if req.method != "POST" {
        match req.uri.path() {
            "/classic/style.css" => return Resp::css(include_str!(asset!("classic.css")).into()),
            "/classic/art.png" => {
                return Resp::image("image/png", include_bytes!(asset!("reference.png")));
            }
            "/classic/books.png" => {
                return Resp::image("image/png", include_bytes!(asset!("books.png")));
            }
            path if path.ends_with(".jpg") => {
                return path
                    .strip_prefix("/classic/")
                    .and_then(|file| PHOTOS.get_file(file))
                    .map_or_else(Resp::not_found, |image| Resp::image("image/jpeg", image.contents()));
            }
            _ => {}
        }
    }
    let token = ctx.get_cookie(&req, COOKIE);
    let context = Arc::clone(ctx);
    ctx.with("classic", move |core| serve(core, &context, &req, token)).await
}

// All reads and writes run on the same owner as the live Lisp image. A
// revision is consumed by every mutation, including confirming a checkout.
fn serve(core: &mut Core, ctx: &Ctx, req: &Req, token: Option<String>) -> Result<Resp> {
    let parts = req.parts(1);
    let now = db::now();
    let stored: Option<String> = match &token {
        Some(key) => core
            .db
            .prepare_cached("SELECT data FROM classic_sessions WHERE token=?1 AND expires>?2")?
            .query_row(params![sha256(key), now], |row| row.get(0))
            .optional()?,
        None => None,
    };
    let session = || -> Result<Json> {
        Ok(match stored.as_deref() {
            Some(data) => serde_json::from_str(data)?,
            None => json!({"rev":0, "cart":{}, "orders":[], "wish":{},
                "bids":{}, "ratings":{}, "signed":false}),
        })
    };
    if req.method != "POST" {
        // Check expiry first. Equal revisions can have different bids and wishlists.
        let dept = req.query("dept");
        let key = match &parts[..] {
            [] | ["item", _] | ["search"] if req.query("q").is_empty() && dept.len() <= 40 => Some(PageKey::Classic(
                req.uri.path().into(),
                dept.to_owned(),
                stored.as_ref().map(|s| Sha256::digest(s).into()),
            )),
            _ => None,
        };
        return core.catalog_page(key, |c| page(c, req, &parts, &session()?));
    }
    let mut session = session()?;
    let response = change(req, &parts, &mut session);
    if response.status != 303 {
        return Ok(response);
    }
    let key = match token {
        Some(key) if stored.is_some() => key,
        _ => random_token()?,
    };
    let tx = core.db.transaction()?;
    tx.execute("DELETE FROM classic_sessions WHERE expires<=?1", [now])?;
    tx.execute(
        "INSERT OR REPLACE INTO classic_sessions(token,data,expires) VALUES(?1,?2,?3)",
        params![sha256(&key), session.to_string(), now + LIFETIME],
    )?;
    tx.commit()?;
    Ok(response.cookie(ctx.set_cookie(COOKIE, &key, LIFETIME)))
}

#[test]
fn catalog_has_one_embedded_jpeg_per_item() {
    let mut photos = std::collections::HashSet::new();
    for item in ITEMS.iter() {
        let id = item["id"].as_str().unwrap();
        let file = format!("{id}.jpg");
        assert!(photos.insert(file.clone()), "duplicate product {id}");
        let bytes = PHOTOS.get_file(&file).unwrap_or_else(|| panic!("missing {file}")).contents();
        assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]), "invalid JPEG {file}");
    }
    assert_eq!(photos.len(), PHOTOS.files().count());
}
