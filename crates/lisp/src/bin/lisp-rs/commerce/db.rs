//! Durable commerce records. Money is integer cents in one currency (USD).
//! Stock is reserved when a checkout starts and returned only once Stripe
//! confirms the checkout expired, so a late payment can never oversell.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value as Json, json};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const SCHEMA: i64 = 2;
pub const MAX_PRODUCTS: i64 = 200;
pub const MAX_VARIANTS: usize = 12;
pub const MAX_PRICE: i64 = 10_000_000;
pub const CHECKOUT_SECONDS: i64 = 31 * 60;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn create(db: &mut Connection, theme: &str) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch(
        "
        PRAGMA user_version=1;
        CREATE TABLE merchants(
            id INTEGER PRIMARY KEY,
            email TEXT NOT NULL UNIQUE COLLATE NOCASE,
            password TEXT NOT NULL,
            created INTEGER NOT NULL);
        CREATE TABLE sessions(
            token TEXT PRIMARY KEY,
            merchant INTEGER NOT NULL REFERENCES merchants(id) ON DELETE CASCADE,
            csrf TEXT NOT NULL,
            expires INTEGER NOT NULL);
        CREATE TABLE stores(
            id INTEGER PRIMARY KEY,
            merchant INTEGER NOT NULL UNIQUE REFERENCES merchants(id),
            slug TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            headline TEXT NOT NULL DEFAULT '',
            theme TEXT NOT NULL,
            accent TEXT NOT NULL,
            shipping INTEGER NOT NULL DEFAULT 0 CHECK(shipping BETWEEN 0 AND 100000),
            free_over INTEGER NOT NULL DEFAULT 0 CHECK(free_over BETWEEN 0 AND 10000000),
            published INTEGER NOT NULL DEFAULT 1,
            next_order INTEGER NOT NULL DEFAULT 1001);
        CREATE TABLE products(
            id INTEGER PRIMARY KEY,
            store INTEGER NOT NULL REFERENCES stores(id),
            handle TEXT NOT NULL,
            title TEXT NOT NULL,
            description TEXT NOT NULL,
            art TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('active','draft','archived')),
            created INTEGER NOT NULL,
            UNIQUE(store, handle));
        CREATE TABLE variants(
            id INTEGER PRIMARY KEY,
            product INTEGER NOT NULL REFERENCES products(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            name TEXT NOT NULL,
            price INTEGER NOT NULL CHECK(price BETWEEN 1 AND 10000000),
            stock INTEGER CHECK(stock IS NULL OR stock >= 0));
        CREATE TABLE carts(
            token TEXT PRIMARY KEY,
            store INTEGER NOT NULL REFERENCES stores(id),
            updated INTEGER NOT NULL);
        CREATE TABLE cart_items(
            cart TEXT NOT NULL REFERENCES carts(token) ON DELETE CASCADE,
            variant INTEGER NOT NULL REFERENCES variants(id) ON DELETE CASCADE,
            quantity INTEGER NOT NULL CHECK(quantity BETWEEN 1 AND 99),
            PRIMARY KEY(cart, variant));
        CREATE TABLE orders(
            id INTEGER PRIMARY KEY,
            store INTEGER NOT NULL REFERENCES stores(id),
            number INTEGER NOT NULL,
            token TEXT NOT NULL UNIQUE,
            status TEXT NOT NULL CHECK(status IN ('pending','paid','expired','refunded')),
            fulfillment TEXT NOT NULL DEFAULT 'unfulfilled'
                CHECK(fulfillment IN ('unfulfilled','fulfilled')),
            tracking TEXT NOT NULL DEFAULT '',
            subtotal INTEGER NOT NULL,
            shipping INTEGER NOT NULL,
            total INTEGER NOT NULL CHECK(total = subtotal + shipping),
            email TEXT NOT NULL DEFAULT '',
            ship_to TEXT NOT NULL DEFAULT '',
            cart TEXT NOT NULL DEFAULT '',
            session TEXT UNIQUE,
            payment_intent TEXT,
            created INTEGER NOT NULL,
            expires INTEGER NOT NULL,
            paid_at INTEGER,
            UNIQUE(store, number));
        CREATE TABLE order_items(
            order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
            variant INTEGER REFERENCES variants(id) ON DELETE SET NULL,
            title TEXT NOT NULL,
            price INTEGER NOT NULL,
            quantity INTEGER NOT NULL,
            reserved INTEGER NOT NULL);
        CREATE INDEX orders_pending ON orders(status, created);
        CREATE INDEX order_items_order ON order_items(order_id);
        CREATE TABLE events(id TEXT PRIMARY KEY, received INTEGER NOT NULL);
        CREATE TABLE releases(
            version INTEGER PRIMARY KEY,
            source TEXT NOT NULL,
            created INTEGER NOT NULL);
        CREATE TABLE live(
            id INTEGER PRIMARY KEY CHECK(id=1),
            version INTEGER NOT NULL REFERENCES releases(version));
        ",
    )?;
    tx.execute("INSERT INTO releases VALUES(1,?,?)", params![theme, now()])?;
    tx.execute("INSERT INTO live VALUES(1,1)", [])?;
    tx.commit()?;
    Ok(())
}

/// Additive migration. Old receipts keep their original unit prices.
pub fn upgrade(db: &mut Connection) -> Result<()> {
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == 1 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "
            CREATE TABLE designs(
                store INTEGER NOT NULL REFERENCES stores(id),
                version INTEGER NOT NULL,
                name TEXT NOT NULL, headline TEXT NOT NULL,
                theme TEXT NOT NULL, accent TEXT NOT NULL,
                source TEXT NOT NULL, created INTEGER NOT NULL,
                PRIMARY KEY(store,version));
            ALTER TABLE orders ADD COLUMN savings INTEGER NOT NULL DEFAULT 0 CHECK(savings>=0);
            PRAGMA user_version=2;
        ",
        )?;
        check(&tx)?;
        tx.commit()?;
    }
    Ok(())
}

pub fn check(db: &Connection) -> Result<()> {
    let schema: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if schema != SCHEMA {
        return Err(format!("unsupported database version {schema}").into());
    }
    let integrity: String = db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if integrity != "ok" || db.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err("database integrity check failed".into());
    }
    Ok(())
}

pub fn live_release(db: &Connection) -> Result<(i64, String)> {
    Ok(db.query_row(
        "SELECT version, source FROM live JOIN releases USING(version) WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

pub fn publish(db: &mut Connection, expected: i64, source: &str) -> Result<i64> {
    let version = expected + 1;
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO releases VALUES(?,?,?)",
        params![version, source, now()],
    )?;
    if tx.execute(
        "UPDATE live SET version=? WHERE id=1 AND version=?",
        params![version, expected],
    )? != 1
    {
        return Err("stale release".into());
    }
    tx.execute("DELETE FROM releases WHERE version <= ?", [version - 32])?;
    tx.commit()?;
    Ok(version)
}

// ---------------------------------------------------------------- accounts

pub struct Session {
    pub store: i64,
    pub csrf: String,
}

pub fn session(db: &Connection, hashed: &str) -> Result<Option<Session>> {
    Ok(db
        .query_row(
            "SELECT st.id, s.csrf FROM sessions s
             JOIN stores st ON st.merchant = s.merchant
             WHERE s.token=? AND s.expires>?",
            params![hashed, now()],
            |r| {
                Ok(Session {
                    store: r.get(0)?,
                    csrf: r.get(1)?,
                })
            },
        )
        .optional()?)
}

pub fn start_session(db: &Connection, merchant: i64, hashed: &str, csrf: &str) -> Result<()> {
    db.execute("DELETE FROM sessions WHERE expires<=?", [now()])?;
    db.execute(
        "INSERT INTO sessions VALUES(?,?,?,?)",
        params![hashed, merchant, csrf, now() + 14 * 86400],
    )?;
    Ok(())
}

pub fn password_hash(db: &Connection, email: &str) -> Result<Option<(i64, String)>> {
    Ok(db
        .query_row(
            "SELECT id, password FROM merchants WHERE email=?",
            [email],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

pub struct NewStore<'a> {
    pub email: &'a str,
    pub password: &'a str,
    pub name: &'a str,
    pub slug: &'a str,
    pub theme: &'a str,
}

pub fn sign_up(db: &mut Connection, s: &NewStore) -> Result<std::result::Result<i64, String>> {
    let tx = db.transaction()?;
    if tx
        .prepare("SELECT 1 FROM merchants WHERE email=?")?
        .exists([s.email])?
    {
        return Ok(Err("That email already has an account.".into()));
    }
    if tx
        .prepare("SELECT 1 FROM stores WHERE slug=?")?
        .exists([s.slug])?
    {
        return Ok(Err("That store address is taken.".into()));
    }
    tx.execute(
        "INSERT INTO merchants(email,password,created) VALUES(?,?,?)",
        params![s.email, s.password, now()],
    )?;
    let merchant = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO stores(merchant,slug,name,headline,theme,accent,shipping,free_over)
         VALUES(?,?,?,?,?,'ink',500,5000)",
        params![
            merchant,
            s.slug,
            s.name,
            "Small-batch goods, made with care.",
            s.theme
        ],
    )?;
    tx.commit()?;
    Ok(Ok(merchant))
}

// ---------------------------------------------------------------- catalog

pub fn store_by_slug(db: &Connection, slug: &str) -> Result<Option<Json>> {
    store_where(db, "slug=?", slug)
}

pub fn store_by_id(db: &Connection, id: i64) -> Result<Json> {
    store_where(db, "id=?", id)?.ok_or_else(|| "missing store".into())
}

fn store_where(db: &Connection, clause: &str, key: impl rusqlite::ToSql) -> Result<Option<Json>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT id,slug,name,headline,theme,accent,shipping,free_over,published
                 FROM stores WHERE {clause}"
            ),
            [key],
            |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "slug": r.get::<_, String>(1)?,
                    "name": r.get::<_, String>(2)?,
                    "headline": r.get::<_, String>(3)?,
                    "theme": r.get::<_, String>(4)?,
                    "accent": r.get::<_, String>(5)?,
                    "shipping": r.get::<_, i64>(6)?,
                    "free_over": r.get::<_, i64>(7)?,
                    "published": r.get::<_, bool>(8)?,
                }))
            },
        )
        .optional()?)
}

pub struct Settings {
    pub name: String,
    pub headline: String,
    pub theme: String,
    pub accent: String,
    pub shipping: i64,
    pub free_over: i64,
    pub published: bool,
}

pub fn save_settings(db: &Connection, store: i64, s: &Settings) -> Result<()> {
    db.execute(
        "UPDATE stores SET name=?,headline=?,theme=?,accent=?,shipping=?,free_over=?,published=?
         WHERE id=?",
        params![
            s.name,
            s.headline,
            s.theme,
            s.accent,
            s.shipping,
            s.free_over,
            s.published,
            store
        ],
    )?;
    Ok(())
}

fn variants(db: &Connection, product: i64) -> Result<Vec<Json>> {
    let mut q = db.prepare(
        "SELECT id,name,price,stock FROM variants WHERE product=? ORDER BY position, id",
    )?;
    let rows = q.query_map([product], |r| {
        let stock: Option<i64> = r.get(3)?;
        Ok(json!({
            "id": r.get::<_, i64>(0)?,
            "name": r.get::<_, String>(1)?,
            "price": r.get::<_, i64>(2)?,
            "stock": stock,
            "available": stock.is_none_or(|s| s > 0),
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn product_row(db: &Connection, r: &rusqlite::Row) -> rusqlite::Result<(i64, Json)> {
    let id: i64 = r.get(0)?;
    Ok((
        id,
        json!({
            "id": id,
            "handle": r.get::<_, String>(1)?,
            "title": r.get::<_, String>(2)?,
            "description": r.get::<_, String>(3)?,
            "art": r.get::<_, String>(4)?,
            "status": r.get::<_, String>(5)?,
        }),
    ))
    .map(|(id, mut p)| {
        let vs = variants(db, id).unwrap_or_default();
        let from = vs
            .iter()
            .filter_map(|v| v["price"].as_i64())
            .min()
            .unwrap_or(0);
        let available = vs.iter().any(|v| v["available"] == true);
        p["variants"] = Json::Array(vs);
        p["price_from"] = from.into();
        p["available"] = available.into();
        (id, p)
    })
}

/// All products for the admin, or only active ones for the storefront.
pub fn products(db: &Connection, store: i64, active_only: bool) -> Result<Vec<Json>> {
    let mut q = db.prepare(
        "SELECT id,handle,title,description,art,status FROM products
         WHERE store=? AND (?=0 OR status='active') ORDER BY created DESC, id DESC",
    )?;
    let rows = q.query_map(params![store, active_only], |r| product_row(db, r))?;
    Ok(rows
        .map(|r| r.map(|(_, p)| p))
        .collect::<rusqlite::Result<_>>()?)
}

pub fn product(db: &Connection, store: i64, id: i64) -> Result<Option<Json>> {
    Ok(db
        .query_row(
            "SELECT id,handle,title,description,art,status FROM products WHERE store=? AND id=?",
            params![store, id],
            |r| product_row(db, r),
        )
        .optional()?
        .map(|(_, p)| p))
}

pub fn product_by_handle(db: &Connection, store: i64, handle: &str) -> Result<Option<Json>> {
    Ok(db
        .query_row(
            "SELECT id,handle,title,description,art,status FROM products
             WHERE store=? AND handle=? AND status='active'",
            params![store, handle],
            |r| product_row(db, r),
        )
        .optional()?
        .map(|(_, p)| p))
}

pub struct ProductInput {
    pub title: String,
    pub handle: String,
    pub description: String,
    pub art: String,
    pub status: String,
    /// (existing variant id, name, price, stock)
    pub variants: Vec<(Option<i64>, String, i64, Option<i64>)>,
}

/// Insert or update a product and replace its variant list in one transaction.
pub fn save_product(
    db: &mut Connection,
    store: i64,
    id: Option<i64>,
    p: &ProductInput,
) -> Result<std::result::Result<i64, String>> {
    let tx = db.transaction()?;
    if tx
        .prepare("SELECT 1 FROM products WHERE store=? AND handle=? AND id IS NOT ?")?
        .exists(params![store, p.handle, id])?
    {
        return Ok(Err("Another product already uses that URL handle.".into()));
    }
    let id = match id {
        Some(id) => {
            if tx.execute(
                "UPDATE products SET handle=?,title=?,description=?,art=?,status=?
                 WHERE id=? AND store=?",
                params![p.handle, p.title, p.description, p.art, p.status, id, store],
            )? != 1
            {
                return Ok(Err("That product no longer exists.".into()));
            }
            id
        }
        None => {
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM products WHERE store=?",
                [store],
                |r| r.get(0),
            )?;
            if count >= MAX_PRODUCTS {
                return Ok(Err(format!("A store can hold {MAX_PRODUCTS} products.")));
            }
            tx.execute(
                "INSERT INTO products(store,handle,title,description,art,status,created)
                 VALUES(?,?,?,?,?,?,?)",
                params![
                    store,
                    p.handle,
                    p.title,
                    p.description,
                    p.art,
                    p.status,
                    now()
                ],
            )?;
            tx.last_insert_rowid()
        }
    };
    replace_variants(&tx, id, &p.variants)?;
    tx.commit()?;
    Ok(Ok(id))
}

fn replace_variants(
    tx: &Transaction,
    product: i64,
    list: &[(Option<i64>, String, i64, Option<i64>)],
) -> Result<()> {
    let keep: Vec<i64> = list.iter().filter_map(|v| v.0).collect();
    let existing: Vec<i64> = tx
        .prepare("SELECT id FROM variants WHERE product=?")?
        .query_map([product], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for old in existing.iter().filter(|id| !keep.contains(id)) {
        tx.execute("DELETE FROM variants WHERE id=?", [old])?;
    }
    for (position, (vid, name, price, stock)) in (0i64..).zip(list.iter()) {
        match vid.filter(|v| existing.contains(v)) {
            Some(vid) => tx.execute(
                "UPDATE variants SET position=?,name=?,price=?,stock=? WHERE id=?",
                params![position, name, price, stock, vid],
            )?,
            None => tx.execute(
                "INSERT INTO variants(product,position,name,price,stock) VALUES(?,?,?,?,?)",
                params![product, position, name, price, stock],
            )?,
        };
    }
    Ok(())
}

// ---------------------------------------------------------------- carts

pub fn ensure_cart(db: &Connection, token: &str, store: i64) -> Result<()> {
    db.execute(
        "INSERT INTO carts VALUES(?,?,?) ON CONFLICT(token) DO UPDATE SET updated=excluded.updated",
        params![token, store, now()],
    )?;
    Ok(())
}

pub fn cart_store(db: &Connection, token: &str) -> Result<Option<i64>> {
    Ok(db
        .query_row("SELECT store FROM carts WHERE token=?", [token], |r| {
            r.get(0)
        })
        .optional()?)
}

/// Add to a cart only if the variant belongs to an active product of this store.
pub fn add_to_cart(
    db: &Connection,
    token: &str,
    store: i64,
    variant: i64,
    quantity: i64,
) -> Result<bool> {
    let ok = db
        .prepare(
            "SELECT 1 FROM variants v JOIN products p ON p.id=v.product
             WHERE v.id=? AND p.store=? AND p.status='active'",
        )?
        .exists(params![variant, store])?;
    if !ok {
        return Ok(false);
    }
    ensure_cart(db, token, store)?;
    let lines: i64 = db.query_row(
        "SELECT COUNT(*) FROM cart_items WHERE cart=?",
        [token],
        |r| r.get(0),
    )?;
    if lines >= 50 {
        return Ok(false);
    }
    db.execute(
        "INSERT INTO cart_items VALUES(?,?,?)
         ON CONFLICT(cart,variant) DO UPDATE SET quantity=MIN(99, quantity+excluded.quantity)",
        params![token, variant, quantity.clamp(1, 99)],
    )?;
    Ok(true)
}

pub fn set_quantity(db: &Connection, token: &str, variant: i64, quantity: i64) -> Result<()> {
    if quantity <= 0 {
        db.execute(
            "DELETE FROM cart_items WHERE cart=? AND variant=?",
            params![token, variant],
        )?;
    } else {
        db.execute(
            "UPDATE cart_items SET quantity=? WHERE cart=? AND variant=?",
            params![quantity.min(99), token, variant],
        )?;
    }
    Ok(())
}

pub struct Line {
    pub handle: String,
    pub art: String,
    pub variant: i64,
    pub title: String,
    pub price: i64,
    pub quantity: i64,
    pub stock: Option<i64>,
}

pub fn cart_lines(db: &Connection, token: &str, store: i64) -> Result<Vec<Line>> {
    let mut q = db.prepare(
        "SELECT v.id, p.title || CASE WHEN v.name='' THEN '' ELSE ' — ' || v.name END,
                v.price, c.quantity, v.stock,p.handle,p.art
         FROM cart_items c JOIN variants v ON v.id=c.variant JOIN products p ON p.id=v.product
         WHERE c.cart=? AND p.store=? AND p.status='active' ORDER BY p.title, v.position",
    )?;
    let rows = q.query_map(params![token, store], |r| {
        Ok(Line {
            variant: r.get(0)?,
            title: r.get(1)?,
            price: r.get(2)?,
            quantity: r.get(3)?,
            stock: r.get(4)?,
            handle: r.get(5)?,
            art: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn shipping_for(store: &Json, subtotal: i64) -> i64 {
    let free = store["free_over"].as_i64().unwrap_or(0);
    if subtotal == 0 || (free > 0 && subtotal >= free) {
        0
    } else {
        store["shipping"].as_i64().unwrap_or(0)
    }
}

// ---------------------------------------------------------------- orders

pub struct Pending {
    pub order: i64,
    pub number: i64,
    pub token: String,
    pub lines: Vec<Line>,
    pub shipping: i64,
}

/// Reserve stock and create a pending order atomically. Returns a customer
/// facing message when the cart cannot be bought as it stands.
pub fn begin_checkout(
    db: &mut Connection,
    cart: &str,
    store: &Json,
    order_token: &str,
    expected_total: Option<i64>,
    program: Option<&mut super::merchant::Program>,
) -> Result<std::result::Result<Pending, String>> {
    let store_id = store["id"].as_i64().unwrap_or(0);
    let mut lines = cart_lines(db, cart, store_id)?;
    if lines.is_empty() {
        return Ok(Err("Your cart is empty.".into()));
    }
    let super::merchant::Quote {
        subtotal,
        shipping,
        savings,
    } = super::merchant::price(program, store, &mut lines)?;
    if subtotal + shipping > 99_999_999 {
        return Ok(Err("This order is too large to check out online.".into()));
    }
    if expected_total.is_some_and(|total| total != subtotal + shipping) {
        return Ok(Err(
            "Your total changed. Review the new price before checking out.".into(),
        ));
    }
    let tx = db.transaction()?;
    let number: i64 = tx.query_row(
        "UPDATE stores SET next_order=next_order+1 WHERE id=? RETURNING next_order-1",
        [store_id],
        |r| r.get(0),
    )?;
    let created = now();
    tx.execute(
        "INSERT INTO orders(store,number,token,status,subtotal,shipping,total,created,expires,cart,savings)
         VALUES(?,?,?,'pending',?,?,?,?,?,?,?)",
        params![
            store_id,
            number,
            order_token,
            subtotal,
            shipping,
            subtotal + shipping,
            created,
            created + CHECKOUT_SECONDS,
            cart,
            savings
        ],
    )?;
    let order = tx.last_insert_rowid();
    for l in &lines {
        let reserved = if l.stock.is_some() {
            if tx.execute(
                "UPDATE variants SET stock=stock-? WHERE id=? AND stock>=?",
                params![l.quantity, l.variant, l.quantity],
            )? != 1
            {
                return Ok(Err(format!(
                    "Only {} of {} left. Update your cart and try again.",
                    l.stock.unwrap_or(0),
                    l.title
                )));
            }
            l.quantity
        } else {
            0
        };
        tx.execute(
            "INSERT INTO order_items VALUES(?,?,?,?,?,?)",
            params![order, l.variant, l.title, l.price, l.quantity, reserved],
        )?;
    }
    tx.commit()?;
    Ok(Ok(Pending {
        order,
        number,
        token: order_token.into(),
        lines,
        shipping,
    }))
}

pub fn attach_session(db: &Connection, order: i64, session: &str) -> Result<()> {
    db.execute(
        "UPDATE orders SET session=? WHERE id=? AND status='pending' AND session IS NULL",
        params![session, order],
    )?;
    Ok(())
}

/// Return reserved stock and close a pending order. Idempotent.
pub fn expire(db: &mut Connection, order: i64) -> Result<bool> {
    let tx = db.transaction()?;
    if tx.execute(
        "UPDATE orders SET status='expired' WHERE id=? AND status='pending'",
        [order],
    )? != 1
    {
        return Ok(false);
    }
    tx.execute(
        "UPDATE variants SET stock = stock + (
             SELECT SUM(reserved) FROM order_items i WHERE i.order_id=? AND i.variant=variants.id)
         WHERE stock IS NOT NULL AND id IN (
             SELECT variant FROM order_items WHERE order_id=? AND reserved>0)",
        params![order, order],
    )?;
    tx.commit()?;
    Ok(true)
}

pub struct Paid<'a> {
    pub amount: i64,
    pub currency: &'a str,
    pub email: &'a str,
    pub ship_to: &'a str,
    pub payment_intent: &'a str,
}

/// Mark paid only when Stripe's captured total matches the order exactly.
pub fn mark_paid(
    db: &Connection,
    session: &str,
    p: &Paid,
) -> Result<std::result::Result<bool, String>> {
    let Some((id, total, status)) = db
        .query_row(
            "SELECT id,total,status FROM orders WHERE session=?",
            [session],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(Err("unknown checkout session".into()));
    };
    if status != "pending" {
        return Ok(Ok(false));
    }
    if p.amount != total || p.currency != "usd" {
        return Ok(Err(format!(
            "order {id} amount mismatch: expected {total} usd, got {} {}",
            p.amount, p.currency
        )));
    }
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "UPDATE orders SET status='paid',email=?,ship_to=?,payment_intent=?,paid_at=?
         WHERE id=? AND status='pending'",
        params![p.email, p.ship_to, p.payment_intent, now(), id],
    )?;
    // The customer bought what was in the cart; empty it.
    tx.execute(
        "DELETE FROM cart_items WHERE cart=(SELECT cart FROM orders WHERE id=?)",
        [id],
    )?;
    tx.commit()?;
    Ok(Ok(true))
}

pub fn mark_refunded(db: &Connection, order: i64) -> Result<bool> {
    Ok(db.execute(
        "UPDATE orders SET status='refunded' WHERE id=? AND status='paid'",
        [order],
    )? == 1)
}

pub fn mark_refunded_by_intent(db: &Connection, intent: &str) -> Result<bool> {
    Ok(db.execute(
        "UPDATE orders SET status='refunded' WHERE payment_intent=? AND status='paid'",
        [intent],
    )? == 1)
}

pub fn fulfil(db: &Connection, store: i64, order: i64, tracking: &str) -> Result<bool> {
    Ok(db.execute(
        "UPDATE orders SET fulfillment='fulfilled', tracking=?
         WHERE id=? AND store=? AND status='paid'",
        params![tracking, order, store],
    )? == 1)
}

pub fn first_event(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.execute(
        "INSERT OR IGNORE INTO events VALUES(?,?)",
        params![id, now()],
    )? == 1)
}

fn order_json(db: &Connection, r: &rusqlite::Row) -> rusqlite::Result<Json> {
    let id: i64 = r.get(0)?;
    let mut items = db.prepare_cached(
        "SELECT title,price,quantity FROM order_items WHERE order_id=? ORDER BY rowid",
    )?;
    let items: Vec<Json> = items
        .query_map([id], |i| {
            let price: i64 = i.get(1)?;
            let quantity: i64 = i.get(2)?;
            Ok(json!({"title": i.get::<_, String>(0)?, "price": price,
                      "quantity": quantity, "line": price * quantity}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "id": id,
        "number": r.get::<_, i64>(1)?,
        "token": r.get::<_, String>(2)?,
        "status": r.get::<_, String>(3)?,
        "fulfillment": r.get::<_, String>(4)?,
        "tracking": r.get::<_, String>(5)?,
        "subtotal": r.get::<_, i64>(6)?,
        "shipping": r.get::<_, i64>(7)?,
        "total": r.get::<_, i64>(8)?,
        "email": r.get::<_, String>(9)?,
        "ship_to": r.get::<_, String>(10)?,
        "session": r.get::<_, Option<String>>(11)?,
        "payment_intent": r.get::<_, Option<String>>(12)?,
        "created": r.get::<_, i64>(13)?,
        "expires": r.get::<_, i64>(14)?,
        "store": r.get::<_, i64>(15)?,
        "savings":r.get::<_, i64>(16)?,
        "items": items,
    }))
}

const ORDER_COLUMNS: &str = "id,number,token,status,fulfillment,tracking,subtotal,shipping,total,
    email,ship_to,session,payment_intent,created,expires,store,savings";

pub fn order_by_token(db: &Connection, token: &str) -> Result<Option<Json>> {
    Ok(db
        .query_row(
            &format!("SELECT {ORDER_COLUMNS} FROM orders WHERE token=?"),
            [token],
            |r| order_json(db, r),
        )
        .optional()?)
}

pub fn order(db: &Connection, store: i64, id: i64) -> Result<Option<Json>> {
    Ok(db
        .query_row(
            &format!("SELECT {ORDER_COLUMNS} FROM orders WHERE store=? AND id=?"),
            params![store, id],
            |r| order_json(db, r),
        )
        .optional()?)
}

pub fn orders(db: &Connection, store: i64, limit: i64) -> Result<Vec<Json>> {
    let mut q = db.prepare(&format!(
        "SELECT {ORDER_COLUMNS} FROM orders WHERE store=? AND status!='expired'
         ORDER BY id DESC LIMIT ?"
    ))?;
    let rows = q.query_map(params![store, limit], |r| order_json(db, r))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Pending orders older than `age` seconds, oldest first.
pub fn stale_pending(db: &Connection, age: i64) -> Result<Vec<(i64, Option<String>, i64)>> {
    let mut q = db.prepare(
        "SELECT id, session, expires FROM orders WHERE status='pending' AND created<=?
         ORDER BY created LIMIT 50",
    )?;
    let rows = q.query_map([now() - age], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub struct Summary {
    pub paid_orders: i64,
    pub revenue: i64,
    pub to_fulfil: i64,
    pub products: i64,
}

pub fn summary(db: &Connection, store: i64) -> Result<Summary> {
    Ok(db.query_row(
        "SELECT
            (SELECT COUNT(*) FROM orders WHERE store=?1 AND status='paid'),
            (SELECT COALESCE(SUM(total),0) FROM orders WHERE store=?1 AND status='paid'),
            (SELECT COUNT(*) FROM orders WHERE store=?1 AND status='paid'
                AND fulfillment='unfulfilled'),
            (SELECT COUNT(*) FROM products WHERE store=?1 AND status!='archived')",
        [store],
        |r| {
            Ok(Summary {
                paid_orders: r.get(0)?,
                revenue: r.get(1)?,
                to_fulfil: r.get(2)?,
                products: r.get(3)?,
            })
        },
    )?)
}

pub fn store_slugs(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut q =
        db.prepare("SELECT slug, name FROM stores WHERE published=1 ORDER BY id DESC LIMIT 24")?;
    let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
