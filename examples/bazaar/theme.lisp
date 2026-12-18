; Bazaar storefront release. The Rust host owns accounts, money, stock and
; payments, and passes plain data in. This code owns how every store looks.
; Publishing a new version swaps it into the running server; carts, orders and
; sessions are untouched. Every merchant-supplied string is escaped here.

(defmacro and (& xs)
  (if (= xs '()) true `(if ,(first xs) (and ,@(rest xs)) false)))
(defmacro or (& xs)
  (if (= xs '()) false `(if ,(first xs) true (or ,@(rest xs)))))
(defmacro cond (& clauses)
  (if (= clauses '()) nil
    `(if ,(first clauses) ,(first (rest clauses)) (cond ,@(rest (rest clauses))))))
(defmacro esc (obj key) `(html/escape (map/get ,obj ,key)))
(defmacro html (& parts) `(str ,@parts))

; The admin reads these lists, so a release can add a theme, colour or artwork.
(def design-api 1)
(def themes '("market" "atelier"))
(def accents '("ink" "clay" "moss" "sea" "plum"))
(def arts '("sun" "wave" "grid" "bloom" "arch" "stripe"))

(defn includes (xs x)
  (cond (= xs '()) false (= x (first xs)) true true (includes (rest xs) x)))
(defn each-into (f xs out)
  (if (= xs '()) out (each-into f (rest xs) (str out (f (first xs))))))
(defn each (f xs) (each-into f xs ""))

(defn padded (n width)
  (cond (and (< n 10) (< 1 width)) (str (if (= width 3) "00" "0") n)
        (and (< n 100) (= width 3)) (str "0" n)
        true (str n)))
(defn grouped (n)
  (if (< n 1000) (str n)
    (str (grouped (/ n 1000)) "," (padded (- n (* (/ n 1000) 1000)) 3))))
(defn money (cents)
  (str "$" (grouped (/ cents 100)) "." (padded (- cents (* (/ cents 100) 100)) 2)))

(defn art-shapes (name)
  (cond
    (= name "sun") "<circle cx=150 cy=160 r=72 class=a></circle><rect y=214 width=300 height=86 class=b></rect>"
    (= name "wave") "<path d=\"M0 150Q75 95 150 150T300 150V300H0Z\" class=a></path><path d=\"M0 205Q75 150 150 205T300 205V300H0Z\" class=b></path>"
    (= name "grid") "<rect x=40 y=40 width=100 height=100 class=a></rect><rect x=160 y=40 width=100 height=100 class=b></rect><rect x=40 y=160 width=100 height=100 class=b></rect><rect x=160 y=160 width=100 height=100 class=a></rect>"
    (= name "bloom") "<circle cx=150 cy=95 r=55 class=a></circle><circle cx=95 cy=175 r=55 class=a></circle><circle cx=205 cy=175 r=55 class=a></circle><circle cx=150 cy=160 r=30 class=b></circle>"
    (= name "arch") "<path d=\"M60 300V150a90 90 0 0 1 180 0V300Z\" class=a></path><path d=\"M110 300V170a40 40 0 0 1 80 0V300Z\" class=b></path>"
    true "<rect x=0 y=40 width=300 height=40 class=a></rect><rect x=0 y=130 width=300 height=40 class=b></rect><rect x=0 y=220 width=300 height=40 class=a></rect>"))
(defn art (name label)
  (html "<svg class=art viewBox=\"0 0 300 300\" role=img aria-label=\"" (html/escape label) "\">"
        "<rect width=300 height=300 class=bg></rect>" (art-shapes name) "</svg>"))

(defn base (store) (str "/s/" (map/get store "slug")))

(defn editing? (store) (map/get store "controls"))
(defn store-header (store)
  (let ((b (base store)) (count (map/get store "cart_count")))
    (if (editing? store)
      (html "<header class=top><input aria-label=\"Store name\" name=name class=brand required maxlength=60 value=\""
            (esc store "name") "\"><span>Cart</span></header>")
      (html "<header class=top><a class=brand href=\"" b "\">" (esc store "name") "</a>"
            "<a class=cart-link href=\"" b "/cart\">Cart"
            (if (< 0 count) (str " <span class=badge>" count "</span>") "") "</a></header>"))))

(defn shell (store title body)
  (let ((edit (editing? store)))
    (html "<!doctype html><html lang=en><meta charset=utf-8>"
          "<meta name=viewport content=\"width=device-width,initial-scale=1\">"
          "<title>" (html/escape title) "</title>"
          "<link rel=stylesheet href=\"" (if edit "/admin/design.css" (str (base store) "/theme.css"))
          "?r=" (map/get store "release") "\">"
          "<body class=\"theme-" (esc store "theme") " accent-" (esc store "accent") "\">"
          (if edit (str "<form method=post action=/admin/design>" edit) "")
          (store-header store)
          "<main>" body "</main>"
          (if edit "</form>" "")
          "<footer class=foot><span>" (esc store "name") "</span>"
          "<span>Test store · no real payments</span></footer></body></html>")))

(defn price-label (p)
  (if (< 1 (count (map/get p "variants")))
    (str "From " (money (map/get p "price_from")))
    (money (map/get p "price_from"))))

(defcomponent product-heading (title)
  (element h2 title))

(defn product-link (store p)
  (if (editing? store)
    (str "/admin/products/" (map/get p "id"))
    (str (base store) "/p/" (esc p "handle"))))

(defn product-card (store rows)
  (fn (p)
    (html "<a class=" (if rows "row" "card") " href=\"" (product-link store p) "\"" (if (editing? store) " target=_blank rel=noopener" "") ">"
          "<div class=frame>" (art (map/get p "art") (map/get p "title")) "</div>"
          "<div class=meta>" (html/render (product-heading (map/get p "title")))
          (if rows (str "<p class=desc>" (esc p "description") "</p>") "")
          "<p class=price>" (if (map/get p "available") (price-label p) "Sold out") "</p>"
          (if (map/get p "caption_html") (map/get p "caption_html") "")
          "</div></a>")))

(defn collection (store products)
  (let ((rows (= (map/get store "theme") "atelier")))
    (html "<div class=" (if rows "rows" "grid") ">"
          (each (product-card store rows) products) "</div>")))

(defn hero (store data)
  (html "<section class=hero><h1>"
        (if (editing? store)
          (str "<textarea aria-label=Headline name=headline maxlength=120 rows=2 placeholder=\"Add a headline\">"
               (esc store "headline") "</textarea>")
          (esc store "headline"))
        "</h1>" (if (map/get data "banner_html") (map/get data "banner_html") "") "</section>"))

(defn pagination (store data)
  (let ((prev (map/get data "previous")) (next (map/get data "next")))
    (if (or prev next)
      (if (editing? store)
        "<p><a href=/admin/products target=_blank rel=noopener>Manage all products ↗</a></p>"
        (html "<nav class=top aria-label=Pages>"
              (if prev (str "<a href=?page=" prev ">← Previous</a>") "")
              (if next (str "<a href=?page=" next ">Next →</a>") "") "</nav>"))
      "")))

(defn home (store data)
  (let ((products (map/get data "products")) (picks (map/get data "featured")))
    (shell store (map/get store "name")
      (html (hero store data)
            (if (and picks (not (empty? picks)))
              (html "<h2>Featured</h2>" (collection store picks)
                    (if (empty? products) "" "<h2>More to explore</h2>"))
              (if (empty? products) "<p class=empty>New products are on the way.</p>" ""))
            (if (empty? products) "" (collection store products))
            (pagination store data)))))

(defn option (v)
  (html "<option value=" (map/get v "id") (if (map/get v "available") "" " disabled") ">"
        (esc v "name") " — " (money (map/get v "price"))
        (if (map/get v "available") "" " (sold out)") "</option>"))

(defn buy-form (store p)
  (let ((vs (map/get p "variants")))
    (if (map/get p "available")
      (html "<form class=buy method=post action=\"" (base store) "/cart/add\">"
            (if (< 1 (count vs))
              (str "<label>Option<select name=variant>" (each option vs) "</select></label>")
              (str "<input type=hidden name=variant value=" (map/get (first vs) "id") ">"))
            "<label>Quantity<input name=quantity type=number value=1 min=1 max=99 inputmode=numeric></label>"
            "<button class=primary>Add to cart</button></form>")
      "<p class=soldout>Sold out</p>")))

(defn product (store data)
  (let ((p (map/get data "product")))
    (shell store (str (map/get p "title") " · " (map/get store "name"))
      (html "<article class=product><div class=frame>" (art (map/get p "art") (map/get p "title")) "</div>"
            "<div class=info><a class=back href=\"" (base store) "\">← All products</a>"
            "<h1>" (esc p "title") "</h1><p class=price>" (price-label p) "</p>"
            "<p class=desc>" (esc p "description") "</p>" (buy-form store p) "</div></article>"))))

(defn cart-line (l)
  (html "<tr><td>" (esc l "title") "</td><td>" (money (map/get l "price")) "</td>"
        "<td><input aria-label=Quantity name=q" (map/get l "variant") " type=number min=0 max=99 value="
        (map/get l "quantity") " inputmode=numeric></td>"
        "<td class=num>" (money (map/get l "line")) "</td>"
        "<td><button class=link name=remove value=" (map/get l "variant") ">Remove</button></td></tr>"))

(defn savings (data)
  (let ((amount (map/get data "savings")))
    (if (and amount (> amount 0))
      (str "<p class=ok>Promotion saved " (money amount) ". Prices include the discount.</p>") "")))

(defn cart (store data)
  (let ((lines (map/get data "lines")) (b (base store)) (notice (map/get data "notice")))
    (shell store (str "Cart · " (map/get store "name"))
      (html "<section class=cart><h1>Your cart</h1>"
            (if notice (str "<p class=notice role=status>" (html/escape notice) "</p>") "")
            (if (= lines '())
              (str "<p class=empty>Your cart is empty. <a href=\"" b "\">Keep shopping</a></p>")
              (html "<form method=post action=\"" b "/cart\"><table><thead><tr><th>Item</th><th>Price</th>"
                    "<th>Qty</th><th class=num>Total</th><th></th></tr></thead><tbody>"
                    (each cart-line lines) "</tbody></table>"
                    "<button class=secondary name=action value=update>Update cart</button></form>"
                    (savings data)
                    "<dl class=totals><dt>Subtotal</dt><dd>" (money (map/get data "subtotal")) "</dd>"
                    "<dt>Shipping</dt><dd>" (if (= 0 (map/get data "shipping")) "Free" (money (map/get data "shipping"))) "</dd>"
                    "<dt class=total>Total</dt><dd class=total>" (money (map/get data "total")) "</dd></dl>"
                    (if (< 0 (map/get store "free_over"))
                      (str "<p class=muted>Free shipping from " (money (map/get store "free_over")) " before discounts.</p>") "")
                    "<form method=post action=\"" b "/checkout\"><input type=hidden name=total value=" (map/get data "total") "><button class=primary>Check out</button></form>"
                    "<p class=muted>Use card 4242 4242 4242 4242 with any future date. No real charge is made.</p>"))
            "</section>"))))

(defn order-line (l)
  (html "<tr><td>" (esc l "title") " × " (map/get l "quantity") "</td><td class=num>" (money (map/get l "line")) "</td></tr>"))

(defn order-status (o)
  (let ((s (map/get o "status")))
    (cond
      (= s "paid") (if (= (map/get o "fulfillment") "fulfilled")
                     (str "<p class=ok>Shipped." (if (= "" (map/get o "tracking")) "" (str " Tracking: " (esc o "tracking"))) "</p>")
                     "<p class=ok>Payment received. We'll let you know when it ships.</p>")
      (= s "pending") "<p class=notice>Confirming your payment with Stripe…</p>"
      (= s "refunded") "<p class=notice>This order was refunded.</p>"
      true "<p class=notice>This checkout expired before payment. Nothing was charged.</p>")))

(defn order (store data)
  (let ((o (map/get data "order")))
    (shell store (str "Order #" (map/get o "number"))
      (html (if (= (map/get o "status") "pending") "<meta http-equiv=refresh content=3>" "")
            "<section class=cart><h1>Order #" (map/get o "number") "</h1>" (order-status o)
            "<table><tbody>" (each order-line (map/get o "items")) "</tbody></table>"
            (savings o)
            "<dl class=totals><dt>Subtotal</dt><dd>" (money (map/get o "subtotal")) "</dd>"
            "<dt>Shipping</dt><dd>" (money (map/get o "shipping")) "</dd>"
            "<dt class=total>Total</dt><dd class=total>" (money (map/get o "total")) "</dd></dl>"
            (if (= "" (map/get o "ship_to")) "" (str "<p class=muted>Shipping to " (esc o "ship_to") "</p>"))
            "<p class=muted>Bookmark this page to check your order later.</p>"
            "<a href=\"" (base store) "\">Continue shopping</a></section>"))))

(defn message (store heading text)
  (shell store (map/get store "name")
    (html "<section class=cart><h1>" heading "</h1><p>" text "</p></section>")))

(defn render (view store data)
  (cond
    (= view "home") (home store data)
    (= view "product") (product store data)
    (= view "cart") (cart store data)
    (= view "order") (order store data)
    (= view "closed") (message store "Closed for now" "This store isn't open yet. Check back soon.")
    true (message store "Not found" "We couldn't find that page.")))

(def base-css "
*{box-sizing:border-box}html{-webkit-text-size-adjust:100%}
body{margin:0;font:16px/1.5 ui-sans-serif,system-ui,-apple-system,'Segoe UI',sans-serif;color:var(--ink);background:var(--paper)}
a{color:inherit}main{max-width:1120px;margin:0 auto;padding:24px 16px 64px}
.top{display:flex;justify-content:space-between;align-items:center;gap:16px;max-width:1120px;margin:0 auto;padding:20px 16px}
.brand{font-weight:700;font-size:20px;text-decoration:none;letter-spacing:-.01em}
.cart-link{text-decoration:none;font-weight:600;padding:8px 14px;border-radius:999px;border:1px solid var(--line)}
.badge{display:inline-block;min-width:22px;padding:0 6px;border-radius:999px;background:var(--accent);color:var(--on-accent);font-size:13px;text-align:center}
.hero h1{font-size:clamp(28px,5vw,48px);line-height:1.1;letter-spacing:-.02em;margin:24px 0 32px;max-width:20ch}
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(220px,1fr));gap:24px}
.card,.row{display:block;text-decoration:none}.frame{background:var(--paper2);border-radius:12px;overflow:hidden;aspect-ratio:1}
.art{display:block;width:100%;height:100%}.art .bg{fill:var(--paper2)}.art .a{fill:var(--accent)}.art .b{fill:var(--ink)}
.meta h2{font-size:17px;margin:12px 0 2px}.meta p{margin:0}.muted{color:var(--muted)}
.product{display:grid;grid-template-columns:minmax(0,1fr) minmax(0,1fr);gap:40px;align-items:start}
.product h1{font-size:clamp(26px,4vw,40px);line-height:1.1;margin:8px 0}.back{color:var(--muted);text-decoration:none}
.price{font-size:20px;font-weight:600}.desc{color:var(--muted);white-space:pre-line}
.buy{display:grid;gap:14px;margin-top:24px;max-width:360px}label{display:grid;gap:6px;font-weight:600;font-size:14px}
select,input{font:inherit;padding:10px 12px;border:1px solid var(--line);border-radius:8px;background:#fff;color:#111;min-height:44px}
button{font:inherit;cursor:pointer;min-height:44px}.primary{background:var(--accent);color:var(--on-accent);border:0;border-radius:999px;padding:12px 24px;font-weight:700}
.secondary{background:transparent;border:1px solid var(--line);border-radius:999px;padding:8px 18px;color:inherit}
.link{background:none;border:0;padding:0;text-decoration:underline;color:var(--muted);min-height:0}
.cart{max-width:720px}table{width:100%;border-collapse:collapse;margin:16px 0}th,td{text-align:left;padding:10px 8px;border-bottom:1px solid var(--line)}
td input{width:76px}.num{text-align:right}.totals{display:grid;grid-template-columns:1fr auto;gap:6px 24px;margin:24px 0}
.totals dd{margin:0;text-align:right}.total{font-weight:700;font-size:18px}
.notice,.ok,.soldout{padding:12px 16px;border-radius:10px;background:var(--paper2)}.ok{border-left:4px solid var(--accent)}
.empty{padding:48px 0;color:var(--muted)}
.foot{display:flex;justify-content:space-between;flex-wrap:wrap;gap:8px;max-width:1120px;margin:0 auto;padding:24px 16px;color:var(--muted);font-size:14px;border-top:1px solid var(--line)}
@media (max-width:720px){.product{grid-template-columns:1fr;gap:20px}th:nth-child(2),td:nth-child(2){display:none}}
.accent-ink{--accent:#2b3a67;--on-accent:#fff}.accent-clay{--accent:#b4532a;--on-accent:#fff}
.accent-moss{--accent:#4d6b35;--on-accent:#fff}.accent-sea{--accent:#126e82;--on-accent:#fff}.accent-plum{--accent:#6d3a6e;--on-accent:#fff}
")

(def market-css "
.theme-market{--paper:#fbfaf7;--paper2:#efebe3;--ink:#1d1d1b;--muted:#5f5d57;--line:#dedad1}
")

(def atelier-css "
.theme-atelier{--paper:#f6f3ee;--paper2:#e7e1d6;--ink:#231f1a;--muted:#655d52;--line:#d6cfc3}
.theme-atelier h1,.theme-atelier h2,.theme-atelier .brand{font-family:'Iowan Old Style',Georgia,serif;font-weight:500}
.theme-atelier .rows{display:grid;gap:56px}
.theme-atelier .row{display:grid;grid-template-columns:minmax(0,5fr) minmax(0,4fr);gap:40px;align-items:center}
.theme-atelier .row:nth-child(even) .frame{order:2}.theme-atelier .row h2{font-size:30px}
.theme-atelier .frame{border-radius:0}.theme-atelier .primary{border-radius:0}
@media (max-width:720px){.theme-atelier .row{grid-template-columns:1fr;gap:16px}.theme-atelier .row:nth-child(even) .frame{order:0}}
")

(defn stylesheet () (str base-css market-css atelier-css))

(def sample-store
  (object "slug" "sample" "name" "Sample <Shop>" "headline" "Hello & welcome" "theme" "market"
          "accent" "ink" "free_over" 5000 "cart_count" 2 "release" 1))
(def sample-product
  (object "id" 1 "handle" "mug" "title" "Mug \"one\"" "description" "Glazed." "art" "wave"
          "status" "active" "price_from" 1800 "available" true
          "variants" (list (object "id" 7 "name" "Blue" "price" 1800 "stock" 3 "available" true)
                           (object "id" 8 "name" "Red" "price" 2000 "stock" 0 "available" false))))
(def sample-order
  (object "number" 1001 "status" "paid" "fulfillment" "fulfilled" "tracking" "1Z<9>" "subtotal" 3600
          "shipping" 500 "total" 4100 "ship_to" "A. Buyer, 1 Main St"
          "items" (list (object "title" "Mug — Blue" "quantity" 2 "line" 3600))))

(defn renders (theme)
  (let ((s (map/assoc sample-store "theme" theme)))
    (and (string? (render "home" s (object "products" (list sample-product))))
         (string? (render "home" s (object "products" '())))
         (string? (render "product" s (object "product" sample-product)))
         (string? (render "cart" s (object "lines" (list (object "variant" 7 "title" "Mug — Blue" "price" 1800 "quantity" 2 "line" 3600))
                                           "subtotal" 3600 "shipping" 500 "total" 4100 "notice" "Updated")))
         (string? (render "cart" s (object "lines" '() "subtotal" 0 "shipping" 0 "total" 0 "notice" nil)))
         (string? (render "order" s (object "order" sample-order)))
         (string? (render "closed" s (object)))
         (string? (render "missing" s (object))))))

(defn all-render (xs) (cond (= xs '()) true (renders (first xs)) (all-render (rest xs)) true false))

(defn check ()
  (and (= (money 5) "$0.05") (= (money 123456789) "$1,234,567.89") (= (money 100000) "$1,000.00")
       (= (html/escape "<b>") "&lt;b&gt;")
       (includes arts "sun") (includes accents "ink") (includes themes "market")
       (all-render themes)
       (string? (stylesheet))))
