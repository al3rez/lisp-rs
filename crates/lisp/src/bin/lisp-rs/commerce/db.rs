//! Durable commerce records. Money is integer cents in one currency (USD).
//! Stock is reserved when a checkout starts and returned only once Stripe
//! confirms the checkout expired, so a late payment can never oversell.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value as Json, json};

pub use super::storage::DbResult as Result;

pub const SCHEMA: i64 = 3;
pub const MAX_PRODUCTS: i64 = 200;
use super::{
    cart,
    forms::{ProductInput, Settings},
    pages::Summary,
    renderer::Renderer,
};
pub const CHECKOUT_SECONDS: i64 = 31 * 60;

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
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
        super::storage::check(&tx, 2)?;
        tx.commit()?;
    }
    if matches!(version, 1 | 2) {
        let tx = db.transaction()?;
        tx.execute_batch("
            CREATE UNIQUE INDEX payment_intents ON orders(payment_intent) WHERE payment_intent IS NOT NULL AND payment_intent!='';
            CREATE TABLE mock_config(id INTEGER PRIMARY KEY CHECK(id=1), binding TEXT NOT NULL);
            CREATE TABLE mock_sessions(id TEXT PRIMARY KEY, idem TEXT UNIQUE, intent TEXT UNIQUE, body TEXT NOT NULL);
            CREATE TABLE mock_refunds(id TEXT PRIMARY KEY, idem TEXT UNIQUE, intent TEXT NOT NULL UNIQUE);
            ALTER TABLE orders ADD COLUMN refund_state TEXT NOT NULL DEFAULT '';
            ALTER TABLE orders ADD COLUMN refunded_amount INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE orders ADD COLUMN refund_revision INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE orders ADD COLUMN refund_sync INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE orders ADD COLUMN retry_after INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE orders ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX orders_reconcile ON orders(id) WHERE status='pending' OR refund_sync=1;
            -- Legacy test-provider refunds may have been partial or pending.
            -- Mock refunds were always full and are checked against the imported ledger.
            UPDATE orders SET refunded_amount=total, refund_state='refunded'
                WHERE status='refunded' AND session GLOB 'cs_test_mock_*';
            UPDATE orders SET status='paid', refund_state='pending', refund_sync=1
                WHERE status='refunded' AND refund_state='';
            PRAGMA user_version=3;
        ")?;
        check(&tx)?;
        tx.commit()?;
    }
    // Additive companion table. Historical receipts and stock reservations
    // remain immutable. A zero here survives removal and later re-addition.
    if (1..=SCHEMA).contains(&version) {
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS mock_handoffs(
            order_id INTEGER PRIMARY KEY REFERENCES orders(id) ON DELETE CASCADE,
            request_hash TEXT NOT NULL CHECK(length(request_hash)=64));
            CREATE TABLE IF NOT EXISTS cart_deductions(
            order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
            variant INTEGER NOT NULL REFERENCES variants(id) ON DELETE CASCADE,
            units INTEGER NOT NULL CHECK(units BETWEEN 0 AND 99),
            PRIMARY KEY(order_id,variant))",
        )?;
        // Legacy pending checkouts lack an edit history. Bound remaining units
        // by the current cart, preserving any smaller recorded deduction.
        tx.execute_batch(
            "INSERT INTO cart_deductions(order_id,variant,units)
            SELECT o.id,i.variant,COALESCE(c.quantity,0)
            FROM orders o JOIN order_items i ON i.order_id=o.id
            LEFT JOIN cart_items c ON c.cart=o.cart AND c.variant=i.variant
            WHERE o.status='pending' AND o.cart!='' AND i.variant IS NOT NULL
                AND COALESCE(c.quantity,0)<i.quantity
            ON CONFLICT(order_id,variant) DO UPDATE SET units=excluded.units
                WHERE excluded.units<cart_deductions.units",
        )?;
        tx.commit()?;
    }
    Ok(())
}

pub fn check(db: &Connection) -> Result<()> {
    super::storage::check(db, SCHEMA)
}

// Declarations keep each SQL statement next to its Rust argument and row
// types. Bind parameters in argument order and reuse the owner's prepared SQL.
macro_rules! read {
    ($name:ident($db:ident $(, $arg:ident: $ty:ty)*) -> $out:ty,
        $mode:ident $sql:expr, $row:expr) => {
        pub fn $name($db: &Connection, $($arg: $ty),*) -> Result<$out> {
            let mut stmt = $db.prepare_cached($sql)?;
            read!(@$mode stmt, params![$($arg),*], $row)
        }
    };
    (@one $q:ident, $args:expr, $row:expr) => { Ok($q.query_row($args, $row)?) };
    (@optional $q:ident, $args:expr, $row:expr) => { Ok($q.query_row($args, $row).optional()?) };
    (@many $q:ident, $args:expr, $row:expr) => {
        Ok($q.query_map($args, $row)?.collect::<rusqlite::Result<_>>()?)
    };
}

read!(live_release(db) -> (i64, String),
    one "SELECT version, source FROM live JOIN releases USING(version) WHERE id=1", |r| r.try_into());

// Decode typed query results in SELECT order.
macro_rules! record {
    ($name:ident { $($key:ident: $ty:ty),+ $(,)? }) => {
        pub struct $name { $(pub $key: $ty),+ }
        impl $name {
            fn read(row: &rusqlite::Row) -> rusqlite::Result<Self> {
                let ($($key,)+) = row.try_into()?;
                Ok(Self { $($key),+ })
            }
        }
    };
}

record!(Session { store: i64, csrf: String });
read!(session(db, hashed: &str, at: i64) -> Option<Session>,
    optional "SELECT st.id, s.csrf FROM sessions s JOIN stores st ON st.merchant=s.merchant
              WHERE s.token=? AND s.expires>?", Session::read);

pub fn start_session(db: &Connection, merchant: i64, hashed: &str, csrf: &str) -> Result<()> {
    db.execute("DELETE FROM sessions WHERE expires<=?", [now()])?;
    db.execute("INSERT INTO sessions VALUES(?,?,?,?)", params![hashed, merchant, csrf, now() + 14 * 86400])?;
    Ok(())
}

read!(password_hash(db, email: &str) -> Option<(i64, String)>,
    optional "SELECT id, password FROM merchants WHERE email=?", |r| r.try_into());

pub fn sign_up(
    db: &mut Connection,
    email: &str,
    password: &str,
    name: &str,
    slug: &str,
    theme: &str,
) -> Result<std::result::Result<i64, String>> {
    let tx = db.transaction()?;
    if tx.prepare("SELECT 1 FROM merchants WHERE email=?")?.exists([email])? {
        return Ok(Err("That email already has an account.".into()));
    }
    if tx.prepare("SELECT 1 FROM stores WHERE slug=?")?.exists([slug])? {
        return Ok(Err("That store address is taken.".into()));
    }
    tx.execute("INSERT INTO merchants(email,password,created) VALUES(?,?,?)", params![email, password, now()])?;
    let merchant = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO stores(merchant,slug,name,headline,theme,accent,shipping,free_over)
         VALUES(?,?,?,?,?,'ink',500,5000)",
        params![merchant, slug, name, "Small-batch goods, made with care.", theme],
    )?;
    tx.commit()?;
    Ok(Ok(merchant))
}

// ---------------------------------------------------------------- catalog

// Generate static SQL and named, type-checked row decoding from the same
// projection. New table columns are never implicitly exposed to Lisp.
macro_rules! projection {
    ($table:ident, $decode:ident, $($column:ident: $ty:ty),+ $(,)?) => {
        macro_rules! $table {
            ($filter:literal) => {
                concat!("SELECT ", stringify!($($column),+), " FROM ", stringify!($table), " WHERE ", $filter)
            };
        }
        fn $decode(row: &rusqlite::Row) -> rusqlite::Result<Json> {
            Ok(json!({ $( (stringify!($column)): row.get::<_, $ty>(stringify!($column))? ),+ }))
        }
    };
}

projection!(stores, store_fields,
    id:i64, slug:String, name:String, headline:String, theme:String,
    accent:String, shipping:i64, free_over:i64, published:bool);
read!(store_by_slug(db, slug: &str) -> Option<Json>, optional stores!("slug=?"), store_fields);
read!(store_by_id(db, id: i64) -> Json, one stores!("id=?"), store_fields);

pub fn save_settings(db: &Connection, store: i64, s: &Settings) -> Result<()> {
    db.execute(
        "UPDATE stores SET name=?,headline=?,theme=?,accent=?,shipping=?,free_over=?,published=?
         WHERE id=?",
        params![s.name, s.headline, s.theme, s.accent, s.shipping, s.free_over, s.published, store],
    )?;
    Ok(())
}

projection!(products, product_fields,
    id:i64, handle:String, title:String, description:String, art:String, status:String);

fn product_row(db: &Connection, r: &rusqlite::Row) -> rusqlite::Result<Json> {
    let id: i64 = r.get("id")?;
    let mut options =
        db.prepare_cached("SELECT id,name,price,stock FROM variants WHERE product=? ORDER BY position,id")?;
    let mut variants = Vec::new();
    let mut minimum = None;
    let mut available = false;
    let mut rows = options.query([id])?;
    while let Some(v) = rows.next()? {
        let price = v.get::<_, i64>("price")?;
        let stock = v.get::<_, Option<i64>>("stock")?;
        let in_stock = stock.is_none_or(|n| n > 0);
        available |= in_stock;
        minimum = Some(price.min(minimum.unwrap_or(price)));
        variants.push(json!({
            "id":v.get::<_,i64>("id")?, "name":v.get::<_,String>("name")?,
            "price":price, "stock":stock, "available":in_stock,
        }));
    }
    let mut product = product_fields(r)?;
    product["price_from"] = minimum.unwrap_or(0).into();
    product["available"] = available.into();
    product["variants"] = Json::Array(variants);
    Ok(product)
}

// All products for the admin, or only active ones for the storefront.
read!(products(db, store: i64, active_only: bool) -> Vec<Json>,
    many products!("store=? AND (?=0 OR status='active') ORDER BY created DESC,id DESC"),
    |r| product_row(db, r));

read!(product(db, store: i64, id: i64) -> Option<Json>,
    optional products!("store=? AND id=?"), |r| product_row(db, r));

read!(product_by_handle(db, store: i64, handle: &str) -> Option<Json>,
    optional products!("store=? AND handle=? AND status='active'"), |r| product_row(db, r));

/// Insert or update a product and replace its variant list in one transaction.
pub fn save_product(
    tx: &Transaction,
    store: i64,
    id: Option<i64>,
    p: &ProductInput,
) -> Result<std::result::Result<i64, String>> {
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
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM products WHERE store=?", [store], |r| r.get(0))?;
            if count >= MAX_PRODUCTS {
                return Ok(Err(format!("A store can hold {MAX_PRODUCTS} products.")));
            }
            tx.execute(
                "INSERT INTO products(store,handle,title,description,art,status,created)
                 VALUES(?,?,?,?,?,?,?)",
                params![store, p.handle, p.title, p.description, p.art, p.status, now()],
            )?;
            tx.last_insert_rowid()
        }
    };
    replace_variants(tx, id, &p.variants)?;
    Ok(Ok(id))
}

fn replace_variants(tx: &Transaction, product: i64, list: &[(Option<i64>, String, i64, Option<i64>)]) -> Result<()> {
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

read!(cart_store(db, key: &str) -> Option<i64>,
    optional "SELECT store FROM carts WHERE token=?", |r| r.get(0));
read!(cart_rows(db, token: &str) -> Vec<cart::Row>,
    many "SELECT variant,quantity FROM cart_items WHERE cart=? ORDER BY variant LIMIT 51", |r| r.try_into());
read!(receipt_rows(db, order: i64) -> Vec<cart::Row>,
    many "SELECT i.variant,COALESCE(d.units,i.quantity) FROM order_items i
          LEFT JOIN cart_deductions d ON d.order_id=i.order_id AND d.variant=i.variant
          WHERE i.order_id=? AND i.variant IS NOT NULL AND COALESCE(d.units,1)>0 ORDER BY i.variant LIMIT 51", |r| r.try_into());

fn units(rows: &[cart::Row], id: i64) -> Option<i64> {
    rows.binary_search_by_key(&id, |r| r.0).ok().map(|i| rows[i].1)
}

// The same cart can change while a hosted checkout is in progress. Track
// reductions separately from the receipt so later additions survive payment.
fn retain_original(tx: &Transaction, worker: Option<&mut Renderer>, key: &str, edits: &[cart::Row]) -> Result<()> {
    let order: Option<i64> = tx
        .prepare_cached("SELECT id FROM orders WHERE cart=? AND status='pending'")?
        .query_row([key], |r| r.get(0))
        .optional()?;
    let Some(order) = order else { return Ok(()) };
    let previous = receipt_rows(tx, order)?;
    let retained = cart::change(cart::RETAIN, &previous, edits)?;
    if let Some(worker) = worker {
        worker.verify_cart(cart::RETAIN, &previous, edits, &retained)?;
    }
    for (id, n) in previous {
        let remaining = units(&retained, id).unwrap_or(0);
        if remaining < n {
            let changed = tx
                .prepare_cached(
                    "INSERT INTO cart_deductions VALUES(?,?,?)
                ON CONFLICT(order_id,variant) DO UPDATE SET units=excluded.units",
                )?
                .execute(params![order, id, remaining])?;
            fail_if!(changed != 1, "cart deduction write failed");
        }
    }
    Ok(())
}

// Only the authenticated cart key is used for storage. The worker sees
// ordered numeric rows and never chooses a store, cart token or SQL key.
fn apply_cart(
    tx: &Transaction,
    worker: Option<&mut Renderer>,
    key: &str,
    action: &str,
    items: &[cart::Row],
) -> Result<bool> {
    let before = cart_rows(tx, key)?;
    let next = match cart::change(action, &before, items) {
        Ok(rows) => rows,
        Err("cart full") => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if let Some(worker) = worker {
        worker.verify_cart(action, &before, items, &next)?;
    }
    for &(id, _) in items {
        let old = units(&before, id);
        let new = units(&next, id);
        if old == new {
            continue;
        }
        let changed = match new {
            Some(n) => tx.prepare_cached("INSERT INTO cart_items VALUES(?,?,?) ON CONFLICT(cart,variant) DO UPDATE SET quantity=excluded.quantity")?
                .execute(params![key,id,n])?,
            None => tx.prepare_cached("DELETE FROM cart_items WHERE cart=? AND variant=?")?.execute(params![key,id])?,
        };
        fail_if!(changed != 1, "cart write failed");
    }
    Ok(true)
}

pub fn edit_cart(
    db: &mut Connection,
    mut worker: Option<&mut Renderer>,
    key: &str,
    store: i64,
    action: &str,
    items: &[cart::Row],
) -> Result<bool> {
    let tx = db.transaction()?;
    if action == cart::ADD {
        let [(id, _)] = items else { return Err("invalid add".into()) };
        if !tx
            .prepare_cached(
                "SELECT 1 FROM variants v JOIN products p ON p.id=v.product
             WHERE v.id=? AND p.store=? AND p.status='active'",
            )?
            .exists(params![id, store])?
        {
            return Ok(false);
        }
        tx.execute("INSERT INTO carts VALUES(?,?,?) ON CONFLICT(token) DO NOTHING", params![key, store, now()])?;
    } else {
        fail_if!(action != cart::EDIT, "unexpected cart action");
    }
    let owner = cart_store(&tx, key)?;
    if owner.is_none() && action == cart::EDIT {
        return Ok(true);
    }
    fail_if!(owner != Some(store), "cart store mismatch");
    if action == cart::EDIT {
        retain_original(&tx, worker.as_deref_mut(), key, items)?;
    }
    if !apply_cart(&tx, worker, key, action, items)? {
        return Ok(false);
    }
    tx.execute("UPDATE carts SET updated=? WHERE token=?", params![now(), key])?;
    tx.commit()?;
    Ok(true)
}

pub use super::payments::{Line, shipping_for};

read!(cart_lines(db, token: &str, store: i64) -> Vec<Line>,
many "SELECT v.id, p.title || CASE WHEN v.name='' THEN '' ELSE ' — ' || v.name END,
                 v.price, c.quantity, v.stock,p.handle,p.art
          FROM cart_items c JOIN variants v ON v.id=c.variant JOIN products p ON p.id=v.product
          WHERE c.cart=? AND p.store=? AND p.status='active' ORDER BY p.title, v.position, v.id",
|row| {
    let (variant, title, price, quantity, stock, handle, art) = row.try_into()?;
    Ok(Line { variant, title, price, quantity, stock, handle, art })
});

read!(cart_count(db, token: &str, store: i64) -> i64,
    one "SELECT COALESCE(SUM(c.quantity),0) FROM cart_items c
         JOIN variants v ON v.id=c.variant JOIN products p ON p.id=v.product
         WHERE c.cart=? AND p.store=? AND p.status='active'", |r| r.get(0));

// ---------------------------------------------------------------- orders

use super::checkout::Pending;

read!(pending_cart(db, cart: &str) -> Option<(String, bool, Option<String>)>,
    optional "SELECT o.token,o.session IS NOT NULL,
              CASE WHEN o.expires>unixepoch() AND json_extract(s.body,'$.status')='open'
                AND json_extract(s.body,'$.metadata.order')=o.token
              THEN s.id END
              FROM orders o LEFT JOIN mock_sessions s ON s.id=o.session
              WHERE o.status='pending' AND o.cart=? LIMIT 1",
    |r| r.try_into());

pub struct Prepared {
    pub order: i64,
    pub token: String,
    pub body: String,
}

/// Reserve stock and create a pending order atomically. Returns a customer
/// facing message when the cart cannot be bought as it stands.
pub fn begin_checkout(
    db: &mut Connection,
    cart: &str,
    store: &Json,
    order_token: &str,
    plan: impl FnOnce(&mut [Line]) -> Result<super::checkout::Plan>,
    reviewed: Option<&str>,
    public: &str,
) -> Result<std::result::Result<Prepared, String>> {
    let store_id = store["id"].as_i64().ok_or("missing store")?;
    // Read the lines and reserve against one SQLite snapshot. An intervening
    // writer must cause the transaction to fail instead of buying a new cart.
    let tx = db.transaction()?;
    let mut lines = cart_lines(&tx, cart, store_id)?;
    let plan = plan(&mut lines)?;
    let reserved = match plan.outcome {
        Ok(units) => units,
        Err(reason) => return Ok(Err(reason.message(&lines))),
    };
    if let Some(expected) = reviewed
        && expected != super::merchant::review(store_id, &lines, &plan.quote)?
    {
        return Ok(Err("Your cart changed. Review the items before checking out.".into()));
    }
    let super::merchant::Quote { subtotal, shipping, savings } = plan.quote;
    fail_if!(reserved.len() != lines.len(), "invalid reservation count");
    let number: i64 =
        tx.query_row("UPDATE stores SET next_order=next_order+1 WHERE id=? RETURNING next_order-1", [store_id], |r| {
            r.get(0)
        })?;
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
    for (l, reserved) in lines.iter().zip(reserved) {
        if reserved > 0 {
            let updated = tx.execute(
                "UPDATE variants SET stock=stock-? WHERE id=? AND stock>=?",
                params![reserved, l.variant, reserved],
            )?;
            fail_if!(updated != 1, "inventory changed during checkout");
        }
        tx.execute(
            "INSERT INTO order_items VALUES(?,?,?,?,?,?)",
            params![order, l.variant, l.title, l.price, l.quantity, reserved],
        )?;
    }
    let pending =
        Pending { expires: created + CHECKOUT_SECONDS, order, number, token: order_token.into(), lines, shipping };
    let fields = pending.fields(
        public,
        store["slug"].as_str().ok_or("missing store slug")?,
        store["name"].as_str().unwrap_or("Store"),
    );
    let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
    // Only the local simulator shares this transaction and can prove that
    // no provider accepted a request. Never infer this for an external order.
    tx.execute(
        "INSERT INTO mock_handoffs SELECT ?,? WHERE EXISTS(SELECT 1 FROM mock_config WHERE id=1)",
        params![order, super::sha256(&body)],
    )?;
    tx.commit()?;
    Ok(Ok(Prepared { order, token: pending.token, body }))
}

pub fn attach_session(db: &Connection, order: i64, session: &str) -> Result<bool> {
    Ok(db.execute(
        "UPDATE orders SET session=? WHERE id=? AND status='pending' AND session IS NULL AND expires>?",
        params![session, order, now()],
    )? == 1)
}

/// Release exactly the reservation we observed. A missing provider response
/// leaves stock reserved until the latest possible checkout expiration.
pub fn expire(db: &mut Connection, order: i64, session: Option<&str>) -> Result<bool> {
    let tx = db.transaction()?;
    if tx.execute(
        "UPDATE orders SET status='expired' WHERE id=?1 AND status='pending'
          AND session IS ?2 AND (?2 IS NOT NULL OR (expires<=?3
          AND NOT EXISTS(SELECT 1 FROM mock_handoffs h WHERE h.order_id=orders.id)
          AND NOT EXISTS(SELECT 1 FROM mock_sessions s WHERE s.idem='bazaar-checkout-' || orders.token)))",
        params![order, session, now()],
    )? != 1
    {
        return Ok(false);
    }
    release_inventory(&tx, order)?;
    tx.commit()?;
    Ok(true)
}

fn release_inventory(tx: &Transaction, order: i64) -> Result<()> {
    tx.execute(
        "UPDATE variants SET stock = stock + (
             SELECT SUM(reserved) FROM order_items i WHERE i.order_id=? AND i.variant=variants.id)
         WHERE stock IS NOT NULL AND id IN (
             SELECT variant FROM order_items WHERE order_id=? AND reserved>0)",
        params![order, order],
    )?;
    tx.execute("DELETE FROM cart_deductions WHERE order_id=?", [order])?;
    tx.execute("DELETE FROM mock_handoffs WHERE order_id=?", [order])?;
    Ok(())
}

// The simulator must consume the marker and commit the session together.
// This transaction also fences off a late request after the caller timed out.
pub fn abandon_mock(db: &mut Connection, order: i64) -> Result<bool> {
    let tx = db.transaction()?;
    let changed = tx.execute(
        "UPDATE orders SET status='expired' WHERE id=? AND session IS NULL AND status='pending'
         AND EXISTS(SELECT 1 FROM mock_handoffs h WHERE h.order_id=orders.id)
         AND EXISTS(SELECT 1 FROM mock_config WHERE id=1)
         AND NOT EXISTS(SELECT 1 FROM mock_sessions s WHERE s.idem='bazaar-checkout-' || orders.token)",
        [order],
    )?;
    if changed == 0 {
        fail_if!(
            tx.prepare("SELECT 1 FROM mock_handoffs WHERE order_id=?")?.exists([order])?,
            "mock request conflicts with payment history"
        );
        return Ok(false);
    }
    release_inventory(&tx, order)?;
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
    worker: Option<&mut Renderer>,
    session: &str,
    p: &Paid,
) -> Result<std::result::Result<bool, String>> {
    let tx = db.unchecked_transaction()?;
    let Some((id, total, status, key, store)) = tx
        .query_row("SELECT id,total,status,cart,store FROM orders WHERE session=?", [session], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .optional()?
    else {
        return Ok(Err("unknown checkout session".into()));
    };
    if status != "pending" {
        return Ok(Ok(false));
    }
    if p.amount != total || p.currency != "usd" {
        return Ok(Err(format!("order {id} amount mismatch: expected {total} usd, got {} {}", p.amount, p.currency)));
    }
    let changed = tx.execute(
        "UPDATE orders SET status='paid',email=?,ship_to=?,payment_intent=?,paid_at=?,retry_count=0,retry_after=0
         WHERE id=? AND status='pending'",
        params![p.email, p.ship_to, p.payment_intent, now(), id],
    )?;
    fail_if!(changed != 1, "payment state changed");
    if !key.is_empty() {
        let owner = cart_store(&tx, &key)?;
        fail_if!(owner.is_some_and(|id| id != store), "receipt cart store mismatch");
        let receipt = receipt_rows(&tx, id)?;
        apply_cart(&tx, worker, &key, cart::PAID, &receipt)?;
        tx.execute("DELETE FROM cart_deductions WHERE order_id=?", [id])?;
    }
    tx.commit()?;
    Ok(Ok(true))
}

// A replay or a transition from an ineligible state changes no rows.
macro_rules! transition {
    ($name:ident($($arg:ident: $ty:ty),+), $sql:literal, $($binding:expr),+) => {
        pub fn $name(db: &Connection, $($arg: $ty),+) -> Result<bool> {
            Ok(db.prepare_cached($sql)?.execute(params![$($binding),+])? == 1)
        }
    };
}

// Claim before sending the request. On a lost response the next pass
// reads back the provider's full list instead of repeating the mutation.
transition!(claim_refund(order: i64, at: i64),
    "UPDATE orders SET refund_state='pending',refund_sync=1,retry_after=?,refund_revision=refund_revision+1
     WHERE id=? AND status='paid' AND refund_sync=0 AND refund_state IN ('','failed')", at + 30, order);

read!(refund_version(db, intent: &str) -> Option<(i64, i64)>,
    optional "UPDATE orders SET refund_sync=1,refund_revision=refund_revision+1
        WHERE payment_intent=? AND status IN ('paid','refunded') RETURNING refund_revision,total", |r|r.try_into());

pub fn record_refund(db: &Connection, intent: &str, revision: i64, state: &str, amount: i64) -> Result<bool> {
    Ok(db.execute(
        "UPDATE orders SET refund_state=?1,refunded_amount=?2,refund_sync=(?1='pending'),
        status=CASE WHEN ?1='refunded' THEN 'refunded' ELSE 'paid' END,retry_count=0,retry_after=0
        WHERE payment_intent=?3 AND refund_revision=?4 AND refund_sync=1
        AND (?1!='refunded' OR total=?2)",
        params![state, amount, intent, revision],
    )? == 1)
}
transition!(fulfil(store: i64, order: i64, tracking: &str),
    "UPDATE orders SET fulfillment='fulfilled', tracking=? WHERE id=? AND store=? AND status='paid' AND fulfillment='unfulfilled'",
    tracking, order, store);
transition!(first_event(id: &str), "INSERT OR IGNORE INTO events VALUES(?,?)", id, now());

projection!(orders, order_fields,
    id:i64, number:i64, token:String, status:String, fulfillment:String, tracking:String,
    subtotal:i64, shipping:i64, total:i64, email:String, ship_to:String,
    session:Option<String>, payment_intent:Option<String>, created:i64, expires:i64, store:i64, savings:i64,
    refund_state:String, refunded_amount:i64, refund_revision:i64);

fn order_json(db: &Connection, r: &rusqlite::Row) -> rusqlite::Result<Json> {
    let mut order = order_fields(r)?;
    let mut items = db.prepare_cached(
        "SELECT title, price, quantity, price * quantity AS line
                                       FROM order_items WHERE order_id=? ORDER BY rowid",
    )?;
    order["items"] = Json::Array(
        items
            .query_map([r.get::<_, i64>("id")?], |r| {
                let (title, price, quantity, line): (String, i64, i64, i64) = r.try_into()?;
                Ok(json!({"title":title, "price":price, "quantity":quantity, "line":line}))
            })?
            .collect::<rusqlite::Result<_>>()?,
    );
    Ok(order)
}

read!(checkout_for_store(db, slug: &str, token: &str) -> Option<(String,Option<String>)>,
    optional "SELECT o.status,o.session FROM orders o JOIN stores s ON s.id=o.store WHERE s.slug=? AND o.token=?",|r| r.try_into());

read!(order_by_token(db, token: &str) -> Option<Json>,
    optional orders!("token=?"), |r| order_json(db, r));

read!(order(db, store: i64, id: i64) -> Option<Json>,
    optional orders!("store=? AND id=?"), |r| order_json(db, r));

read!(orders(db, store: i64, limit: i64) -> Vec<Json>,
    many orders!("store=? AND status!='expired'
                  ORDER BY id DESC LIMIT ?"), |r| order_json(db, r));

// Keyset pagination advances even when old sessions stay open indefinitely.
pub type Due = (i64, Option<String>, i64, Option<String>);
read!(last_order(db) -> i64, one "SELECT COALESCE(MAX(id),0) FROM orders", |r| r.get(0));
// A dropped shopper request can strand a local reservation before dispatch.
// Allow 30 seconds for the loopback call, then fence late creation on the owner.
read!(due(db, after: i64, cutoff: i64, at: i64, through: i64) -> Vec<Due>,
    many "SELECT id,session,expires,CASE WHEN refund_sync=1 THEN payment_intent END
          FROM orders WHERE id>?1 AND id<=?4 AND retry_after<=?3
          AND (status='pending' OR refund_sync=1)
          AND (refund_sync=1 OR (created<=?2 AND (session IS NOT NULL OR expires<=?3))
               OR (session IS NULL AND created<=?3-30
                    AND EXISTS(SELECT 1 FROM mock_handoffs h WHERE h.order_id=orders.id)))
          ORDER BY id LIMIT 50", |r| r.try_into());

pub fn retry(db: &Connection, order: i64, failed: bool) -> Result<()> {
    if failed {
        db.execute(
            "UPDATE orders SET retry_count=retry_count+1,retry_after=?+(1 << min(retry_count,9))
                    WHERE id=? AND (status='pending' OR refund_sync=1)",
            params![now(), order],
        )?;
    } else {
        db.execute("UPDATE orders SET retry_count=0,retry_after=0 WHERE id=? AND retry_count>0", [order])?;
    }
    Ok(())
}

pub fn unresolved(db: &Connection) -> Result<Json> {
    let (count, oldest): (i64, Option<i64>) = db.query_row(
        "SELECT count(*),min(created) FROM orders
        WHERE retry_count>0 AND (status='pending' OR refund_sync=1)",
        [],
        |r| r.try_into(),
    )?;
    let mut query = db.prepare(
        "SELECT id,retry_count,retry_after FROM orders WHERE retry_count>0
        AND (status='pending' OR refund_sync=1) ORDER BY created,id LIMIT 20",
    )?;
    let items = query
        .query_map([], |r| {
            Ok(json!({"order":r.get::<_,i64>(0)?,"failures":r.get::<_,i64>(1)?,"retry_at":r.get::<_,i64>(2)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"count":count,"oldest_seconds":oldest.map(|n|now().saturating_sub(n)),"orders":items}))
}

read!(summary(db, store: i64) -> Summary,
one "SELECT
            (SELECT COUNT(*) FROM orders WHERE store=?1 AND status='paid'),
            (SELECT COALESCE(SUM(total-refunded_amount),0) FROM orders WHERE store=?1 AND status='paid'),
            (SELECT COUNT(*) FROM orders WHERE store=?1 AND status='paid'
                AND fulfillment='unfulfilled'),
            (SELECT COUNT(*) FROM products WHERE store=?1 AND status!='archived')",
|row| {
    let (paid_orders, revenue, to_fulfil, products) = row.try_into()?;
    Ok(Summary { paid_orders, revenue, to_fulfil, products })
});

read!(store_slugs(db) -> Vec<(String, String)>,
    many "SELECT slug, name FROM stores WHERE published=1 ORDER BY id DESC LIMIT 24",
    |r| r.try_into());

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(count: i64) -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        create(&mut db, "").unwrap();
        upgrade(&mut db).unwrap();
        db.execute_batch(
            "
            INSERT INTO merchants VALUES(1,'a','x',0),(2,'b','y',0);
            INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'a','a','',''),(2,'b','b','','');
            INSERT INTO products(store,handle,title,description,art,status,created) VALUES(1,'p','p','','','active',0);
            INSERT INTO variants(product,position,name,price,stock) VALUES(1,1,'v',100,0);
        ",
        )
        .unwrap();
        for n in 1..=count {
            db.execute(
                "INSERT INTO orders(store,number,token,status,subtotal,shipping,total,created,expires)
                VALUES(?, ?, ?, 'pending',100,0,100,0,?)",
                params![if n <= 50 { 1 } else { 2 }, n, n.to_string(), now() + 1800],
            )
            .unwrap();
        }
        db
    }

    #[test]
    fn only_unclaimed_mock_requests_can_be_reaped_early() {
        let mut db = pending(4);
        db.execute_batch(
            "INSERT INTO mock_config VALUES(1,'mock');
             INSERT INTO mock_handoffs SELECT id,hex(zeroblob(32)) FROM orders WHERE id IN(1,3);
             UPDATE orders SET session='attached' WHERE id=4;",
        )
        .unwrap();
        assert!(due(&db, 0, -1, 29, 4).unwrap().is_empty());
        let ids: Vec<_> = due(&db, 0, -1, 30, 4).unwrap().iter().map(|row| row.0).collect();
        assert_eq!(ids, [1, 3]);
        assert!(abandon_mock(&mut db, 1).unwrap());
        assert!(!abandon_mock(&mut db, 1).unwrap());
        assert!(!abandon_mock(&mut db, 2).unwrap());
        assert!(!abandon_mock(&mut db, 4).unwrap());
        db.execute_batch(
            "UPDATE orders SET expires=0 WHERE id IN(2,3);
             INSERT INTO mock_sessions(id,idem,body) VALUES('existing','bazaar-checkout-3','{}');",
        )
        .unwrap();
        assert!(abandon_mock(&mut db, 3).is_err());
        assert!(!expire(&mut db, 3, None).unwrap());
        assert!(expire(&mut db, 2, None).unwrap());
    }

    #[test]
    fn cart_writes_are_atomic_and_store_scoped() {
        let mut db = pending(0);
        db.execute_batch(
            "INSERT INTO variants(product,position,name,price,stock) VALUES(1,2,'second',100,5);
             CREATE TRIGGER fail_second BEFORE UPDATE ON cart_items WHEN OLD.variant=2
             BEGIN SELECT RAISE(ABORT,'full disk simulation'); END;",
        )
        .unwrap();
        assert!(!edit_cart(&mut db, None, "a", 2, cart::ADD, &[(1, 1)]).unwrap());
        assert_eq!(cart_store(&db, "a").unwrap(), None);
        for id in [1, 2] {
            assert!(edit_cart(&mut db, None, "a", 1, cart::ADD, &[(id, 2)]).unwrap());
        }
        assert!(edit_cart(&mut db, None, "a", 2, cart::EDIT, &[(1, 0)]).is_err());
        assert!(edit_cart(&mut db, None, "a", 1, cart::EDIT, &[(1, 0), (2, 3)]).is_err());
        assert_eq!(cart_rows(&db, "a").unwrap(), [(1, 2), (2, 2)]);
        db.execute_batch("DROP TRIGGER fail_second").unwrap();
        assert!(edit_cart(&mut db, None, "a", 1, cart::EDIT, &[(1, 0), (2, 3), (3, 4)]).unwrap());
        assert_eq!(cart_rows(&db, "a").unwrap(), [(2, 3)]);
    }

    #[test]
    fn expiry_restores_reserved_stock_and_keeps_the_edited_cart() {
        let mut db = pending(1);
        db.execute_batch(
            "INSERT INTO carts VALUES('a',1,0);
            INSERT INTO cart_items VALUES('a',1,2);
            UPDATE orders SET cart='a',session='cs_one' WHERE id=1;
            INSERT INTO order_items VALUES(1,1,'v',50,2,2);",
        )
        .unwrap();
        edit_cart(&mut db, None, "a", 1, cart::EDIT, &[(1, 1)]).unwrap();
        assert_eq!(receipt_rows(&db, 1).unwrap(), [(1, 1)]);
        assert!(expire(&mut db, 1, Some("cs_one")).unwrap());
        assert!(!expire(&mut db, 1, Some("cs_one")).unwrap());
        assert_eq!(cart_rows(&db, "a").unwrap(), [(1, 1)]);
        assert_eq!(receipt_rows(&db, 1).unwrap(), [(1, 2)]);
        assert_eq!(db.query_row("SELECT stock FROM variants WHERE id=1", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn upgrade_bounds_deductions_for_legacy_pending_orders() {
        let mut db = pending(1);
        db.execute_batch(
            "DROP TABLE cart_deductions;
            INSERT INTO variants(product,position,name,price,stock) VALUES(1,2,'other',100,5);
            INSERT INTO carts VALUES('a',1,0);
            INSERT INTO cart_items VALUES('a',2,1);
            UPDATE orders SET cart='a',session='cs_one' WHERE id=1;
            INSERT INTO order_items VALUES(1,1,'v',25,2,2),(1,2,'other',25,2,2);",
        )
        .unwrap();
        upgrade(&mut db).unwrap();
        assert_eq!(receipt_rows(&db, 1).unwrap(), [(2, 1)]);
        for id in [1, 2] {
            edit_cart(&mut db, None, "a", 1, cart::ADD, &[(id, 1)]).unwrap();
        }
        upgrade(&mut db).unwrap();
        assert_eq!(receipt_rows(&db, 1).unwrap(), [(2, 1)]);
        let paid = Paid { amount: 100, currency: "usd", email: "", ship_to: "", payment_intent: "pi_one" };
        assert!(mark_paid(&db, None, "cs_one", &paid).unwrap().unwrap());
        assert_eq!(cart_rows(&db, "a").unwrap(), [(1, 1), (2, 1)]);
    }

    #[test]
    fn pending_reductions_survive_reopen_without_changing_receipts() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cart.db");
        let db = pending(1);
        db.execute_batch(
            "INSERT INTO variants(product,position,name,price,stock) VALUES(1,2,'other',100,5);
            INSERT INTO carts VALUES('a',1,0);
            INSERT INTO cart_items VALUES('a',1,2),('a',2,2);
            UPDATE orders SET cart='a',session='cs_one' WHERE id=1;
            INSERT INTO order_items VALUES(1,1,'v',25,2,2),(1,2,'other',25,2,2);",
        )
        .unwrap();
        db.execute("VACUUM INTO ?", [path.to_str().unwrap()]).unwrap();
        let mut db = Connection::open(&path).unwrap();
        edit_cart(&mut db, None, "a", 1, cart::EDIT, &[(1, 0), (2, 1)]).unwrap();
        edit_cart(&mut db, None, "a", 1, cart::ADD, &[(1, 1)]).unwrap();
        edit_cart(&mut db, None, "a", 1, cart::EDIT, &[(1, 2), (2, 4)]).unwrap();
        drop(db);
        let mut db = Connection::open(&path).unwrap();
        upgrade(&mut db).unwrap();
        assert_eq!(receipt_rows(&db, 1).unwrap(), [(2, 1)]);
        let paid = Paid { amount: 100, currency: "usd", email: "", ship_to: "", payment_intent: "pi_one" };
        assert!(mark_paid(&db, None, "cs_one", &paid).unwrap().unwrap());
        assert!(!mark_paid(&db, None, "cs_one", &paid).unwrap().unwrap());
        assert_eq!(cart_rows(&db, "a").unwrap(), [(1, 2), (2, 3)]);
        assert_eq!(receipt_rows(&db, 1).unwrap(), [(1, 2), (2, 2)]);
        assert_eq!(db.query_row("SELECT COUNT(*) FROM cart_deductions", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn payment_consumes_only_ordered_quantities_in_the_original_cart_once() {
        let db = pending(1);
        db.execute_batch(
            "INSERT INTO variants(product,position,name,price,stock) VALUES(1,2,'other',100,5);
             INSERT INTO carts VALUES('a',1,0),('b',1,0);
             INSERT INTO cart_items VALUES('a',1,3),('a',2,2),('b',1,4);
             UPDATE orders SET cart='a',session='cs_one' WHERE id=1;
             INSERT INTO order_items VALUES(1,1,'v',100,1,0);",
        )
        .unwrap();
        let paid = Paid { amount: 100, currency: "usd", email: "", ship_to: "", payment_intent: "pi_one" };
        assert!(mark_paid(&db, None, "cs_one", &paid).unwrap().unwrap());
        assert!(!mark_paid(&db, None, "cs_one", &paid).unwrap().unwrap());
        let rows = db
            .prepare("SELECT cart,variant,quantity FROM cart_items ORDER BY cart,variant")
            .unwrap()
            .query_map([], |r| r.try_into())
            .unwrap()
            .collect::<rusqlite::Result<Vec<(String, i64, i64)>>>()
            .unwrap();
        assert_eq!(rows, [("a".into(), 1, 2), ("a".into(), 2, 2), ("b".into(), 1, 4)]);
        assert_eq!(pending_cart(&db, "a").unwrap(), None);
    }

    #[test]
    fn upgrade_does_not_assume_legacy_test_refunds_were_complete() {
        let mut db = Connection::open_in_memory().unwrap();
        create(&mut db, "").unwrap();
        db.execute_batch(
            "INSERT INTO merchants VALUES(1,'a','x',0);
          INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'a','a','','');
          INSERT INTO orders(store,number,token,status,subtotal,shipping,total,created,expires,session,payment_intent)
          VALUES(1,1,'a','refunded',100,0,100,0,1,'cs_test_a','pi_a');",
        )
        .unwrap();
        upgrade(&mut db).unwrap();
        assert_eq!(order(&db, 1, 1).unwrap().unwrap()["refund_state"], "pending");
        assert_eq!(due(&db, 0, 0, now(), i64::MAX).unwrap()[0].3.as_deref(), Some("pi_a"));
    }

    #[test]
    fn stale_expiry_and_late_attachment_never_release_stock_twice() {
        let mut db = pending(2);
        db.execute_batch("INSERT INTO order_items VALUES(1,1,'v',100,1,1),(2,1,'v',100,1,1)").unwrap();
        assert!(due(&db, 0, now(), now(), i64::MAX).unwrap().is_empty());
        assert!(!expire(&mut db, 1, None).unwrap());
        assert!(attach_session(&db, 1, "cs_first").unwrap());
        assert!(!attach_session(&db, 1, "cs_duplicate").unwrap());
        db.execute("UPDATE orders SET expires=0", []).unwrap();
        assert!(!expire(&mut db, 1, None).unwrap());
        assert!(!expire(&mut db, 1, Some("cs_other")).unwrap());
        assert!(!attach_session(&db, 2, "cs_late").unwrap());
        assert!(expire(&mut db, 2, None).unwrap());
        assert!(!attach_session(&db, 2, "cs_late").unwrap());
        assert!(expire(&mut db, 1, Some("cs_first")).unwrap());
        assert!(!expire(&mut db, 1, Some("cs_first")).unwrap());
        assert_eq!(db.query_row("SELECT stock FROM variants", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn reconciliation_advances_past_open_stores_and_backs_off_errors() {
        let db = pending(51);
        db.execute("UPDATE orders SET session='cs_' || id", []).unwrap();
        let at = now();
        let first = due(&db, 0, at, at, i64::MAX).unwrap();
        assert_eq!(first.len(), 50);
        let through = last_order(&db).unwrap();
        db.execute(
            "INSERT INTO orders(store,number,token,status,subtotal,shipping,total,created,expires,session)
            VALUES (2,52,'52','pending',100,0,100,0,0,'cs_52')",
            [],
        )
        .unwrap();
        let second = due(&db, first.last().unwrap().0, at, at, through).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].0, 51);
        for _ in 0..20 {
            retry(&db, 1, true).unwrap();
        }
        let report = unresolved(&db).unwrap();
        assert_eq!(report["count"], 1);
        assert_eq!(report["orders"][0]["failures"], 20);
        let until = report["orders"][0]["retry_at"].as_i64().unwrap();
        assert!(until >= at + 512 && until <= now() + 512);
        assert_eq!(due(&db, 0, at, until - 1, i64::MAX).unwrap()[0].0, 2);
        assert_eq!(due(&db, 0, at, until, i64::MAX).unwrap()[0].0, 1);
        retry(&db, 1, false).unwrap();
        assert_eq!(unresolved(&db).unwrap()["count"], 0);
    }

    #[test]
    fn stale_refund_response_cannot_replace_newer_amounts() {
        let db = pending(1);
        db.execute("UPDATE orders SET status='paid',payment_intent='pi_a'", []).unwrap();
        assert!(claim_refund(&db, 1, now()).unwrap());
        assert!(!claim_refund(&db, 1, now()).unwrap());
        let (old, _) = refund_version(&db, "pi_a").unwrap().unwrap();
        let (new, total) = refund_version(&db, "pi_a").unwrap().unwrap();
        assert!(!record_refund(&db, "pi_a", new, "refunded", total - 1).unwrap());
        assert!(record_refund(&db, "pi_a", new, "partial", 40).unwrap());
        assert!(!record_refund(&db, "pi_a", old, "failed", 0).unwrap());
        assert_eq!(summary(&db, 1).unwrap().revenue, 60);
    }
}
