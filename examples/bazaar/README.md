# Bazaar

A multi-merchant store builder in the spirit of Viaweb. Merchants sign up,
add products with options and stock, pick a theme and colour, and sell
through a hosted checkout. Shoppers browse, fill a cart, pay and get an order
page they can bookmark. Merchants see orders, mark them shipped and refund.

**Rust owns the transaction boundary.** That covers accounts (Argon2 passwords,
hashed session tokens, CSRF tokens and same-origin checks), money in integer
cents, stock reservation and payment state. **Lisp owns storefront rendering and promotional rules.**
[theme.lisp](theme.lisp) renders every storefront page and stylesheet, and
defines the list of themes, colours and artworks the admin offers. It is
published to the running server and rolled back without a restart. Carts,
orders and sessions are untouched.

The [April 2000 replica](classic/README.md) at `/classic` is a separate shopping
demo with a sample catalog and simulated checkout.

## Run locally

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
dir="$HOME/.local/share/lisp-rs/bz-demo"; mkdir -m 700 -p "$dir"
echo '{"public_url":"http://127.0.0.1:8080","payments":"mock"}' > "$dir/bazaar.json"
target/release/lisp-rs bazaar examples/bazaar/theme.lisp "$dir" 8080
```

Open <http://127.0.0.1:8080>, open a store and add a product. Use the test
card `4242 4242 4242 4242` at checkout. `4000 0000 0000 0002` is declined.
Reopen an existing instance with `-` in place of the theme file. Keep the
instance path short, because the Unix control socket path has a length limit.

## Browse the Fieldwork demo

The [private storefront](https://macmini.tailb27ab0.ts.net:9445/s/fieldwork)
uses the same Lisp theme as the other stores. Search matches active product
titles and descriptions. Filtering and sorting happen before pagination.
Explicit price or newest sorting overrides the merchant's featured order.
Hearts save up to 100 product IDs in a browser-local cookie for 90 days.
The saved view shows only the current store's active products.

The Fieldwork demo uses two locally served, AI-generated WebP assets.
The banner, category tabs and six product images are specific to the
`fieldwork` slug and its sample product handles. Other listings use the
merchant's chosen artwork. Changing the WebP files requires a binary build.
The layout and CSS are still published live from [theme.lisp](theme.lisp).

## Loading and caching

Classic eagerly loads five catalog photos and lets the browser fetch the
rest as they approach the viewport. Fieldwork cards share one WebP, so
the first visible card fetches the sheet for all six. The page head
preloads the main artwork or product image using the same URL as the page.

The host fingerprints embedded assets at startup and generates plain and
gzip stylesheets once per release. Use `assets/theme` relative to the store
and `assets/design` for previews. Changing CSS changes its URL automatically.
Only matching public asset URLs get a year of immutable caching. HTML and
private design stylesheets use `no-store`.

## Edit a store in the browser

1. Sign in and open **Design**. Edit the name and headline on the storefront.
   Choose a layout and accent, then press **Preview**. Product links open the
   regular product editor in a separate tab. Saving a product changes the live
   catalog independently of the draft.
2. Choose **Preview a summer sale** to load [summer.lisp](summer.lisp).
   This replaces the current unsaved draft. Try $29.99 and $30.00 in
   **Store code and promotion preview**. Press **Test changes** to see the
   percentage and shipping charge. Nothing is written to the shop yet.
3. **Publish** commits this store's name, headline, theme, accent and Lisp
   together. Open the shop in another browser to see it. If another tab
   published first, the server returns HTTP 409. An invalid program returns
   HTTP 422 with a diagnostic, leaving the last published version active.
4. Under **Version history**, load a previous design and press **Publish**
   to restore it as a new revision. v0 is the design before the first
   publication. The UI lists the latest 30 versions. History covers design
   publications, excluding products, orders, payment state and separate
   changes made on the Settings page. Unsaved drafts live in the browser form.

### Merchant Lisp

Each definition below is optional. Use the given parameter names. The first
two components add content below the headline and the card price. Featured
products appear first and only once. Prices use integer USD cents.

```lisp
(defcomponent banner (headline)
  (element p (element strong "Summer sale") " · Free shipping from $30"))

(defcomponent caption (title price available)
  (if available (element small "Ships today") nil))

(defcollection featured (title price available)
  (and available (<= price 2000)))

(defpromotion summer-sale
  (when (>= subtotal 3000)
    (discount 15)
    (free-shipping)))
```

The promotion sees the original subtotal and total unit count (`quantity`).
One rule can apply one discount (1–99 percent) and/or waive shipping. The
existing shipping threshold uses the original subtotal. Discount cents are
rounded down per unit. For two $19.99 items at 15%, each saves $2.99 and
the net subtotal is $34.00. The cart form submits its displayed total as a
staleness check. The owner recomputes prices from the catalog and current
program, then freezes the net unit prices, savings and shipping at reservation.
Later changes cannot reprice an existing checkout or refund.

Programs are limited to 4096 UTF-8 bytes and 12 expression levels. The
validator checks every branch before compilation in a separate Lisp image.
Conditions support `if`, binary `and` and `or`, `not`, `=`, `<`, `<=`, `>` and
`>=`. Allowed element tags are `p span strong em small mark div h2 h3 ul li`.
The renderer escapes text and rejects attributes and raw HTML. Merchant
code cannot define macros, call itself, mutate state, or access files,
payment data, other stores or the network. This language restriction is
enforced in-process. The ordinary REPL and operator theme are trusted code.

The owner caches at most 64 store programs and invalidates a store on
publication. Catalog pages show 16 products each. The editor previews the
first page. Store-wide theme releases need `(def design-api 1)` to support
these designs. Existing instances open with their saved theme. Publish
the updated [theme.lisp](theme.lisp) once after upgrading the binary.

## Payments

| `bazaar.json` | Behaviour |
|---|---|
| `"payments": "mock"` | A built-in Stripe-compatible simulator. Bazaar serves the Checkout API subset it uses, a hosted page labelled "Test checkout" and signed webhooks. No money moves and card numbers are not stored. |
| a `stripe.key` file (`sk_test_…` or `rk_test_…`, mode 600) | Real Stripe Checkout in test mode. Add `stripe-webhook.secret` (`whsec_…`) to also accept webhooks at `/webhooks/stripe`. |
| neither | The store works, but checkout is off. |

Live keys are refused. The mock and real Stripe share one client, webhook
verifier, reconciler and refund path. Payment state changes only from a
session read back from Stripe or from a webhook whose signature verifies,
and only if the captured total matches the order exactly. Stock is reserved
when checkout starts. It is returned only when Stripe confirms the session
expired, so a late payment cannot oversell. A background reconciler closes
abandoned checkouts and finds payments whose redirect never arrived.

## Operate

Before upgrading, snapshot the running database and save its binary.
The first start upgrades schema 1 to 2 in one transaction, adding designs and
order savings. Old receipts keep their totals. An older binary requires the
pre-upgrade database. Restore into a fresh private directory and reconcile
any newer orders before switching traffic.

```sh
bin="$HOME/.local/share/lisp-rs/lisp-rs-bazaar"; dir="$HOME/.local/share/lisp-rs/bazaar"
"$bin" status "$dir"                       # stores, products, orders, release
"$bin" probe "$dir"                        # readiness: integrity, writer lock, disk
"$bin" publish "$dir" 2 examples/bazaar/theme.lisp   # 2 = current release
"$bin" rollback "$dir" 3 2                 # republish release 2 as release 3
"$bin" snapshot "$dir" nightly-1           # verified online copy plus SHA-256
```

A publication compiles the theme in strict mode and runs its `check`. It is
refused if it removes a theme, colour or artwork that a store or product
still uses. To restore, stop the service and copy a verified snapshot to
`bazaar.sqlite3` in a new instance directory with the same `bazaar.json`.
Startup checks integrity before serving.

## Tailscale deployment on this Mac

The service runs as LaunchAgent `local.lisp-rs.bazaar` on `127.0.0.1:19445`,
with its data in `~/.local/share/lisp-rs/bazaar`. Tailscale Serve publishes it
inside the tailnet only, at `https://macmini.tailb27ab0.ts.net:9445`.
It is not exposed through Funnel. The demo merchant login is in
`~/.local/share/lisp-rs/bazaar/demo-login.txt`, which only this user can read.
Anyone on the tailnet can open a store. To withdraw it, run
`tailscale serve --https=9445 off` and
`launchctl bootout "gui/$(id -u)/local.lisp-rs.bazaar"`.

## Verification

- `cargo test --test commerce` covers sign-up, CSRF, origin checks, validation,
  escaping, variants and stock, reservation, payment, cancellation, the
  reconciler, total mismatch, webhooks (signature and replay), fulfilment,
  confirmed refunds, tenant isolation, login throttling, live publication,
  rollback, rejected releases, snapshots, restart and the mock provider.
- `scripts/bazaar-browser.cjs` drives Chrome through the same flows at 1280
  and 390 pixels. It fails on console errors, CSP violations and horizontal
  overflow. For an isolated, empty loopback instance with mock payments,
  set `BAZAAR_TEST_DESIGN=1` to also test private preview, inline editing,
  publication, a separate shopper session, saved items, search, sorting,
  category filters and restoration of v0. This test
  writes fixture data and should only be run on disposable stores.

## Not included yet

These are needed before taking real customers' money:

- Real Stripe keys and Stripe Connect payouts to each merchant. All money
  would currently go to one platform account.
- Customer emails, password reset and email verification.
- Discount codes, taxes, shipping zones, product images, a custom domain per
  store and more than one staff account per store.
- Hosting on more than one machine, and an outside security review.
