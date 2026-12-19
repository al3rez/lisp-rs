# Amazon.com store example

A store example with the April 2000 Amazon.com storefront replica at `/classic`
and a multi-merchant store builder in the spirit of Viaweb. Merchants sign up,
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
target/release/lisp-rs bazaar examples/amazon/theme.lisp "$dir" 8080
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

Live keys are refused. Use an HTTPS origin for `public_url`. HTTP is allowed
only on loopback. The test API defaults to `https://api.stripe.com` and
accepts an explicit `http://127.0.0.1:PORT` for a local double. Both settings
must be canonical origins without user information, paths, queries or fragments.

Bazaar reserves stock for checkout and redirects only after storing the
provider session on the pending order. A lost create response holds stock
until the same 31-minute deadline sent to the provider. An attached session
must be confirmed expired to release stock. Opening a cancellation link
displays a confirmation form. Only a same-origin confirmation POST requests
expiry. A payment needs the correct captured amount and currency.

Refund notifications trigger a fresh lookup by payment intent. Only successful
USD records that add up to the order total count as a full refund. Pending,
partial and failed outcomes stay distinct. Give restricted test keys access
to list refunds. If the provider cannot confirm an outcome, inspect the test
dashboard and the unresolved queue before taking any further action.
Incomplete histories (including lists over 100 entries) require investigation.

## Operate

Login and signup share a limit of 60 submissions per minute per process.
There are two concurrent password hashing slots and eight failed or in-flight
attempts per email per 15 minutes. Use a trusted ingress with per-client
limits as well. The application does not trust forwarded addresses.

The reconciler advances in pages of 50 with up to four operations in flight.
Failures back off from one to 512 seconds, subject to the configured polling
interval. `status` includes an `unresolved` count, the age of the oldest failed
order and up to 20 order IDs with failure counts and next retry times.
A pending order can be healthy while a customer is still checking out.

**Upgrade to schema 3.** Stop the old service. Preserve a private copy of
the complete old instance, including any SQLite sidecars, the old binary and
both databases for legacy mock stores. Protect credentials separately.
Start with the existing configuration. The upgrade preserves designs and
prices, queues legacy Stripe test refunds for verification, and imports
`mock-stripe.sqlite3` once in a transaction. Keep the old file with the
pre-upgrade backup. Future writes go to `bazaar.sqlite3` only. A downgrade
requires the complete pre-upgrade backup. Republish the updated theme for
existing stores to show pending and partial refunds.

```sh
bin="$HOME/.local/share/lisp-rs/lisp-rs-bazaar"; dir="$HOME/.local/share/lisp-rs/bazaar"
"$bin" status "$dir"                       # stores, products, orders, release
"$bin" probe "$dir"                        # readiness: integrity, writer lock, disk
"$bin" publish "$dir" 2 examples/amazon/theme.lisp   # 2 = current release
"$bin" rollback "$dir" 3 2                 # republish release 2 as release 3
"$bin" snapshot "$dir" nightly-1           # verified online copy plus SHA-256
```

A publication compiles the theme in strict mode and runs its `check`. It is
refused if it removes a theme, colour or artwork that a store or product
still uses. The readiness probe and snapshots check mock order references.
The instance rejects linked or replaced database files. If the database
disappears, `bazaar.initialized` prevents accidental reinitialization.

### Restore a schema 3 snapshot

1. Keep the snapshot and its SHA-256 in separate trusted locations. Save
   `bazaar.json` with the backup. Provision the original credentials from a
   separate protected store. The snapshot contains orders, mock sessions
   and refunds, including synthetic customer details.
2. Stop and fence the old writer. Verify the snapshot digest against the
   saved value. Copy it as `bazaar.sqlite3` (mode 0600) into a **fresh**
   directory owned by the service user (mode 0700). Do not copy old sidecars.
3. Restore `bazaar.json` and the appropriate mode 0600 credentials. Mock
   stores require the same public origin, `mock-stripe.key` and
   `mock-webhook.secret`. A missing or changed credential blocks startup.
   For Stripe test stores restore `stripe.key` and the configured webhook
   secret. Never start a restored store with a seed theme.
4. Run `"$bin" bazaar - "$dir" "$port"` with traffic isolated. Verify
   `probe`, `status`, inventory and representative receipts. Reconcile any
   activity since the snapshot against the authoritative records before
   switching traffic. A mock snapshot cannot recover later simulator events.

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

### Rehearsing a mock store upgrade

From the repository root, use a quiescent mock instance or a consistent
backup, especially when the payment ledger is still a separate database.

```sh
python3 scripts/check-bazaar-upgrade.py "$instance" --binary target/release/lisp-rs --previous "$old_binary"
```

For process rendering, add `--renderer "$launcher"` and
`--previous-renderer "$old_launcher"` to pair each host with its compatible
worker. Only the candidate inherits `LISP_RATTLE_RENDERER`. The previous
host defaults to embedded mode. The rehearsal verifies launcher hashes and
checks a synthetic Classic visitor on both copies when the schema supports it.

This starts loopback servers on disposable copies, compares the original
columns and payment records, checks a new snapshot and restarts the candidate.
The previous host only opens its original schema. Keep the original binary
and a complete backup before upgrading. Restoring that backup discards later
writes. Never point an older binary at an upgraded database.

### Running an endurance test

```sh
python3 scripts/bazaar-endurance.py >target/bazaar-embedded.jsonl
python3 scripts/bazaar-endurance.py --renderer "$verified_binary" >target/bazaar-process.jsonl
```

Each run takes 48 hours by default. The script copies the binaries into a
private temporary directory and starts a separate mock store on loopback.
It checks a persistent Classic cart, merchant product and receipt pages,
checkout duplication, payment replay, publication and crash recovery.
The process test kills its own renderer before each publication. A passing
run must finish with a verified snapshot, a matching payment ledger and a
final `pass` record. Checkpoints alone indicate progress.

For a quick test append `--seconds 5 --interval 0.25 --publish-every 4 --restart-every 7`.
