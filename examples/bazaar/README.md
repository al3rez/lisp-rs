# Bazaar

A multi-merchant store builder in the spirit of Viaweb. Merchants sign up,
add products with options and stock, pick a theme and colour, and sell
through a hosted checkout. Shoppers browse, fill a cart, pay and get an order
page they can bookmark. Merchants see orders, mark them shipped and refund.

**Rust owns what must be correct.** That covers accounts (Argon2 passwords,
hashed session tokens, CSRF tokens and same-origin checks), money in integer
cents, stock reservation and payment state. **Lisp owns how stores look.**
[theme.lisp](theme.lisp) renders every storefront page and stylesheet, and
defines the list of themes, colours and artworks the admin offers. It is
published to the running server and rolled back without a restart. Carts,
orders and sessions are untouched.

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
  overflow.

## Not included yet

These are needed before taking real customers' money:

- Real Stripe keys and Stripe Connect payouts to each merchant. All money
  would currently go to one platform account.
- Customer emails, password reset and email verification.
- Discount codes, taxes, shipping zones, product images, a custom domain per
  store and more than one staff account per store.
- Hosting on more than one machine, and an outside security review.
