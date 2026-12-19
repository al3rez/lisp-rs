; Bazaar storefront release. The Rust host owns accounts, money, stock and
; payments, and passes plain data in. This code owns how every store looks.
; Publishing a new version swaps it into the running server; carts, orders and
; sessions are untouched. Every merchant-supplied string is escaped here.

; Standalone defaults. The host supplies content-addressed URLs on publication.
(ns assets)
(defonce hero "/assets/fieldwork.webp")
(defonce wares "/assets/wares.webp")
(defonce theme "theme.css")
(defonce design "/admin/design.css")
(ns user)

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

(defn fieldwork? (store) (= (map/get store "slug") "fieldwork"))
(defn editing? (store) (map/get store "controls"))
(defn optional-text (obj key)
  (if (map/get obj key) (esc obj key) ""))

; A maker's mark, and the same line weight for the shop controls.
(def mark "<svg class=mark aria-hidden=true viewBox='0 0 40 40' fill=none stroke=currentColor stroke-width='1.65' stroke-linecap=round><path d='M4 21h32c-2 7-8 12-16 12S6 28 4 21Zm10 15h12M8 17h24M12 13a8 8 0 0 1 16 0M20 2v3M8 6l2 2m22-2-2 2M4 13h3m26 0h3'/></svg>")
(defn icon (path)
  (str "<svg aria-hidden=true width=22 height=22 viewBox='0 0 24 24' fill=none stroke=currentColor stroke-width='1.65' stroke-linecap=round stroke-linejoin=round>" path "</svg>"))
(def heart (icon "<path d='M20.7 5.6a5.5 5.5 0 0 0-7.8 0L12 6.5l-.9-.9a5.5 5.5 0 0 0-7.8 7.8L12 22l8.7-8.6a5.5 5.5 0 0 0 0-7.8Z'/>"))
(def bag (icon "<path d='M4 7h16l1 14H3L4 7Zm4 2V6a4 4 0 0 1 8 0v3'/>"))
(def search-icon (icon "<circle cx=10 cy=10 r='7'/><path d='m15 15 6 6'/>"))
(def arrow (icon "<path d='M3 12h18m-7-7 7 7-7 7'/>"))
(def down (icon "<path d='m6 9 6 6 6-6'/>"))

(defn announcement (store)
  (cond
    (map/get store "banner_html") (str "<div class=announcement>" (map/get store "banner_html") "</div>")
    (> (map/get store "free_over") 0) (str "<div class=announcement>Free shipping from " (money (map/get store "free_over")) "</div>")
    true ""))

(defn store-header (store)
  (let ((b (base store)) (count (map/get store "cart_count")))
    (html (announcement store)
      (if (editing? store)
        (html "<header class=top>" mark "<input aria-label='Store name' name=name class=brand required maxlength=60 value=\""
              (esc store "name") "\"><span>Cart</span></header>")
        (html "<header class=top><a class=brand href=\"" b "\">" mark (esc store "name") "</a>"
          "<form class=search role=search action=\"" b "\">"
          "<button aria-label=Search>" search-icon "</button><input type=search name=q maxlength=80 aria-label='Search products' placeholder='Search the shop' value=\""
          (optional-text store "query") "\"></form>"
          "<nav><a href=\"" b "?view=saved\" aria-label='Saved items'>" heart "<span>Saved</span></a>"
          "<a class=cart-link aria-label='View cart' href=\"" b "/cart\">" bag "<span>Cart"
          (if (< 0 count) (str " <span class=badge>" count "</span>") "") "</span></a></nav></header>")))))

(defn shell (store title priority body)
  (let ((edit (editing? store)))
    (html "<!doctype html><html lang=en><head><meta charset=utf-8>"
          "<meta name=viewport content=\"width=device-width,initial-scale=1\">"
          "<link rel=stylesheet href='" (if edit assets/design (str (base store) "/" assets/theme)) "'>"
          (if priority (str "<link rel=preload as=image fetchpriority=high href='" priority "'>") "")
          "<title>" (html/escape title) "</title></head>"
          "<body class=\"theme-" (esc store "theme") " accent-" (esc store "accent")
          (if (fieldwork? store) " studio" "") "\">"
          (if edit (str "<form method=post action=/admin/design>" edit) "")
          (store-header store)
          "<main>" body "</main>"
          (if edit "</form>" "")
          "<footer class=foot><span>" (esc store "name") "</span>"
          "<span>Test store · no real payments</span><a href=\"" (base store) "\">Shop all</a></footer></body></html>")))

(defn price-label (p)
  (str (if (> (count (map/get p "variants")) 1) "From " "") (money (map/get p "price_from"))))

(defcomponent product-heading (title)
  (element h2 title))

(defn product-link (store p)
  (if (editing? store)
    (str "/admin/products/" (map/get p "id"))
    (str (base store) "/p/" (esc p "handle"))))

(def photos '("speckled-mug" "bud-vase" "serving-bowl" "linen-napkins" "arch-planter" "tile-coasters"))
(defn picture (store p priority)
  (let ((handle (map/get p "handle")) (title (map/get p "title")))
    (cond
      (and (fieldwork? store) (includes photos handle))
        (html "<img class='photo " handle "' src='" assets/wares "' decoding=async "
              (if priority "fetchpriority=high" "loading=lazy") " alt='" (html/escape title) "'>")
      (map/get p "art") (art (map/get p "art") title)
      true "")))

(defn save-button (store p suffix detail)
  (let ((saved (map/get p "saved")))
    (if (editing? store) ""
      (html "<form method=post class=save action=\"" (base store) "/save/" (esc p "handle") suffix "\">"
        (if detail "<input type=hidden name=return value=product>" "")
        "<button name=save value=" (if saved "0" "1") " aria-pressed=" (if saved "true" "false")
        " aria-label=\"" (if saved "Unsave " "Save ") (esc p "title") "\">" heart
        (if detail (if saved "Saved" "Save for later") "") "</button></form>"))))

(defn product-card (store rows suffix featured)
  (fn (p)
    (html "<article class=listing>"
          "<a class=" (if rows "row" "card") " href=\"" (product-link store p) "\"" (if (editing? store) " target=_blank rel=noopener" "") ">"
          "<div class=frame>" (picture store p false)
          (if featured "<div class=feature><h2>Featured</h2></div>" "") "</div>"
          "<div class=meta>" (html/render (product-heading (map/get p "title")))
          "<p class=price>" (if (map/get p "available") (price-label p) "Sold out") "</p>"
          (if rows (str "<p class=desc>" (esc p "description") "</p>") "")
          (if (map/get p "caption_html") (map/get p "caption_html") "")
          "</div></a>" (save-button store p suffix false) "</article>")))

(defn collection (store products suffix featured)
  (let ((rows (= (map/get store "theme") "atelier")))
    (html "<div class=" (if rows "rows" "grid") ">"
          (each (product-card store rows suffix featured) products) "</div>")))

(defn hero (store)
  (html "<section class=hero><div class=intro>"
        (if (fieldwork? store) "<p class=kicker>Studio collection</p>" "")
        "<h1>" (if (editing? store)
          (str "<textarea aria-label=Headline name=headline maxlength=120 rows=2 placeholder='Add a headline'>"
               (esc store "headline") "</textarea>")
          (esc store "headline"))
        "</h1><a class=primary href='#collection'>Shop collection " arrow "</a></div>"
        (if (fieldwork? store) (str "<img class=scene src='" assets/hero "' fetchpriority=high width=1774 height=887 alt='Speckled mug, olive serving bowl and terracotta vase in sunlight'>") "")
        "</section>"))

(defn pagination (store data)
  (let ((prev (map/get data "previous")) (next (map/get data "next")) (path (optional-text data "paging")))
    (if (or prev next)
      (if (editing? store)
        "<p><a href=/admin/products target=_blank rel=noopener>Manage all products ↗</a></p>"
        (html "<nav class=pages aria-label=Pages>"
              (if prev (str "<a href=\"" path "page=" prev "#collection\">← Previous</a>") "")
              (if next (str "<a href=\"" path "page=" next "#collection\">Next →</a>") "") "</nav>"))
      "")))

(defn browse-link (choice)
  (html "<a href=\"" (esc choice "href") "\"" (if (map/get choice "selected") " aria-current=page" "") ">"
        (esc choice "label") "</a>"))

(defn catalog-title (data)
  (cond (map/get data "saved") "Saved items"
        (not (= (optional-text data "query") "")) (str "Results for “" (esc data "query") "”")
        true "Shop the collection"))

(defn toolbar (store data)
  (html "<div class=toolbar><h2>" (catalog-title data) "</h2>"
        (if (map/get data "sorts")
          (html "<details class=sort><summary aria-label=\"Sort by\"><span>Sort by: </span>" (esc data "sort_name") down "</summary><div>"
                (each browse-link (map/get data "sorts")) "</div></details>") "")
        "</div>"
        (if (map/get data "groups")
          (html "<div class=filters><nav aria-label=Categories>" (each browse-link (map/get data "groups")) "</nav>"
                "<span>" (map/get data "count") (if (= (map/get data "count") 1) " item" " items") "</span></div>") "")))

(defn home (store data)
  (let ((products (map/get data "products")) (picks (map/get data "featured")) (suffix (optional-text data "suffix")))
    (shell store (map/get store "name")
      (if (and (fieldwork? store) (not (map/get data "filtered"))) assets/hero nil)
      (html (if (map/get data "filtered")
              (str "<div class=trail><a href=\"" (base store) "\">← All products</a></div>")
              (hero store))
            "<section id=collection>" (toolbar store data) "<div class=catalog>"
            (if (and picks (not (empty? picks))) (collection store picks suffix true)
              (if (empty? products)
                (html "<p class=empty>"
                  (cond (map/get data "saved") "No saved pieces here. Select a heart to save a piece."
                        (map/get data "filtered") "No matches. Try a different search."
                        true "New products are on the way.")
                  " <a href=\"" (base store) "\">Shop all</a></p>") ""))
            (if (empty? products) "" (collection store products suffix false))
            "</div>" (pagination store data) "</section>"))))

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
      (if (and (fieldwork? store) (includes photos (map/get p "handle"))) assets/wares nil)
      (html "<div class=trail><a href=\"" (base store) "#collection\">← All products</a></div>"
            "<article class=product><div class=frame>" (picture store p true) "</div>"
            "<div class=info><h1>" (esc p "title") "</h1><p class=price>" (price-label p) "</p>"
            "<p class=desc>" (esc p "description") "</p>" (buy-form store p)
            (save-button store p "" true)
            "<details class=shipping><summary>Shipping " down "</summary><p>"
            (if (= (map/get store "shipping") 0) "Free shipping."
                (html "Standard shipping " (money (map/get store "shipping")) ". "
                  (if (> (map/get store "free_over") 0)
                    (str "Free from " (money (map/get store "free_over")) " before discounts.") "")))
            " Any extra promotions apply in your cart.</p></details></div></article>"))))

(defn cart-line (store)
  (fn (l)
    (html "<tr><td><div class=cart-item><div class=frame>" (picture store l false) "</div>" (esc l "title") "</div></td>"
          "<td>" (money (map/get l "price")) "</td>"
          "<td><input aria-label=Quantity name=q" (map/get l "variant") " type=number min=0 max=99 value="
          (map/get l "quantity") " inputmode=numeric></td>"
          "<td class=num>" (money (map/get l "line")) "</td>"
          "<td><button class=link name=remove value=" (map/get l "variant") ">Remove</button></td></tr>")))

(defn savings (data)
  (let ((amount (map/get data "savings")))
    (if (and amount (> amount 0))
      (str "<p class=ok>Promotion saved " (money amount) ". Prices include the discount.</p>") "")))

(defn cart (store data)
  (let ((lines (map/get data "lines")) (b (base store)) (notice (map/get data "notice")))
    (shell store (str "Cart · " (map/get store "name")) nil
      (html "<section class=cart><h1>Your cart</h1>"
            (if notice (str "<p class=notice role=status>" (html/escape notice) "</p>") "")
            (if (= lines '())
              (str "<p class=empty>Your cart is empty. <a href=\"" b "\">Keep shopping</a></p>")
              (html "<form method=post action=\"" b "/cart\"><table><thead><tr><th>Item</th><th>Price</th>"
                    "<th>Qty</th><th class=num>Total</th><th></th></tr></thead><tbody>"
                    (each (cart-line store) lines) "</tbody></table>"
                    "<button class=secondary name=action value=update>Update cart</button></form>"
                    (savings data)
                    "<dl class=totals><dt>Subtotal</dt><dd>" (money (map/get data "subtotal")) "</dd>"
                    "<dt>Shipping</dt><dd>" (if (= 0 (map/get data "shipping")) "Free" (money (map/get data "shipping"))) "</dd>"
                    "<dt class=total>Total</dt><dd class=total>" (money (map/get data "total")) "</dd></dl>"
                    (if (and (> (map/get data "shipping") 0) (< 0 (map/get store "free_over")))
                      (str "<p class=muted>Free shipping from " (money (map/get store "free_over")) " before discounts.</p>") "")
                    "<form method=post action=\"" b "/checkout\"><input type=hidden name=total value=" (map/get data "total") ">"
                    (if (map/get data "review")
                      (str "<input type=hidden name=review value=\"" (esc data "review") "\">") "")
                    "<button class=primary>Check out</button></form>"
                    "<p class=muted>Test checkout only. Use 4242 4242 4242 4242. No real charge is made.</p>"))
            "</section>"))))

(defn order-line (l)
  (html "<tr><td>" (esc l "title") " × " (map/get l "quantity") "</td><td class=num>" (money (map/get l "line")) "</td></tr>"))

(defn order-status (o)
  (let ((s (map/get o "status")))
    (cond
      (= (map/get o "refund_state") "pending") "<p class=notice>Your refund is awaiting confirmation.</p>"
      (= (map/get o "refund_state") "partial") (str "<p class=notice>Partial refund: " (money (map/get o "refunded_amount")) "</p>")
      (= (map/get o "refund_state") "failed") "<p class=notice>Your refund failed. Contact the store.</p>"
      (= s "paid") (if (= (map/get o "fulfillment") "fulfilled")
                     (str "<p class=ok>Shipped." (if (= "" (map/get o "tracking")) "" (str " Tracking: " (esc o "tracking"))) "</p>")
                     "<p class=ok>Payment received. We'll let you know when it ships.</p>")
      (= s "pending") "<p class=notice>Confirming your payment with Stripe…</p>"
      (= s "refunded") "<p class=notice>This order was refunded.</p>"
      true "<p class=notice>This checkout expired before payment. Nothing was charged.</p>")))

(defn order (store data)
  (let ((o (map/get data "order")))
    (shell store (str "Order #" (map/get o "number")) nil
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
  (shell store (map/get store "name") nil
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
*{box-sizing:border-box}
html{-webkit-text-size-adjust:100%;scroll-padding-top:18px}
body{--serif:'Iowan Old Style',Georgia,serif;--gutter:clamp(22px,5vw,84px);--max:1560px;margin:0;background:var(--paper);color:var(--ink);font:16px/1.5 -apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;overflow-wrap:anywhere}
body,button,input,select{font-variant-numeric:tabular-nums}
h1,h2,h3{font:normal 38px/1.1 var(--serif);text-wrap:balance;margin:0}
p{text-wrap:pretty}
a{color:inherit;text-underline-offset:4px}
input,select,button{font:inherit;color:inherit;min-width:0}
button,summary{cursor:pointer}
button{background:none;border:0;padding:0}
:focus-visible{outline:3px solid var(--accent);outline-offset:3px}
button:active,.primary:hover{opacity:.86}
main,.top,.foot{max-width:var(--max);margin:auto;padding:0 var(--gutter)}
main{min-height:55dvh;padding-bottom:84px}
.primary,.secondary{display:inline-flex;align-items:center;justify-content:center;gap:22px;min-height:46px;padding:0 23px;font-size:15px;font-weight:550;text-decoration:none;border-radius:6px}
.primary{background:var(--accent);color:var(--on-accent);border:1px solid transparent}
.primary svg{width:19px}
.secondary{border:1px solid var(--line)}
.secondary:hover,.save button:hover{background:var(--paper2)}
.announcement{display:grid;place-items:center;text-align:center;background:var(--accent);color:var(--on-accent);font-size:13px;line-height:1.4;padding:8px 16px}
.announcement>*{font:inherit;margin:0}
.top,.top nav,.brand,.top nav a,.search,.pages,.foot,.toolbar,.filters,.filters nav,.sort summary,.shipping summary,.save button,.cart-item{display:flex;align-items:center}
.top{justify-content:space-between;gap:24px;min-height:88px}
.brand,.top nav a{gap:9px;text-decoration:none}
.brand{font:normal clamp(22px,2.05vw,32px)/1.1 var(--serif)}
.mark{flex:none;width:39px;height:39px;color:var(--accent)}
.search{background:#f2f1ec;border-radius:30px;padding:0 18px 0 5px;width:min(36vw,510px);font-size:15px}
.search button{width:44px;height:44px;display:grid;place-items:center;flex:none}
.search svg{width:20px}
.search input{width:100%;height:44px;padding:0;border:none;background:none}
.search input::placeholder{color:#68685f}
.top nav{gap:28px;font-size:15px}
.top nav a{min-height:42px}
.top nav a:hover,.filters nav a:hover{text-decoration:underline}
.badge{display:inline-block;min-width:20px;line-height:20px;padding:0 5px;text-align:center;background:var(--accent);color:white;border-radius:20px;font-size:12px}
.hero{margin:0 calc(-1 * var(--gutter));background:var(--paper2);color:var(--ink)}
.studio .hero{display:grid;grid-template-columns:43% 57%}
.intro{padding:clamp(35px,3.7vw,62px) var(--gutter);align-self:center}
.kicker{display:flex;align-items:center;gap:12px;color:var(--accent);font-size:12px;line-height:1.3;font-weight:650;text-transform:uppercase;margin:0 0 20px}
.kicker:before{content:'';width:32px;height:1px;background:currentColor}
.hero h1{font-size:clamp(36px,3.8vw,60px);line-height:1.07;max-width:24ch;margin:0 0 28px;text-wrap:pretty}
.scene{width:100%;height:100%;min-height:0;object-fit:cover;object-position:center}
#collection{margin-top:46px}
.trail{margin:20px 0 28px;color:var(--muted);font-size:14px}
.trail+#collection{margin-top:20px}
.toolbar,.filters,.pages,.foot,.shipping summary{justify-content:space-between;gap:16px}
.toolbar h2{font-size:clamp(30px,2.8vw,42px)}
.sort{position:relative;flex:none;font-size:14px;z-index:2}
summary{list-style:none}
summary::-webkit-details-marker{display:none}
.tools summary{list-style:revert}
.sort summary{gap:6px;border:1px solid var(--line);border-radius:6px;padding:10px 14px}
.sort svg,.shipping svg{width:16px;height:16px}
details[open] summary svg{transform:rotate(180deg)}
.sort div{position:absolute;right:0;top:calc(100% + 6px);padding:5px;width:194px;background:var(--paper);border:1px solid var(--line);border-radius:6px;box-shadow:0 6px 16px #28180012}
.sort a{display:block;text-decoration:none;padding:10px;border-radius:3px}
.sort a:hover,.sort a[aria-current]{background:var(--paper2)}
.filters{border-bottom:1px solid var(--line);margin:10px 0 24px;gap:6px}
.filters nav{gap:clamp(16px,2.2vw,34px);flex-wrap:wrap;row-gap:0;color:var(--muted)}
.filters nav a{text-decoration:none;padding:12px 0;border-bottom:2px solid transparent;margin-bottom:-1px;font-size:15px}
.filters a[aria-current]{border-color:var(--accent);color:var(--accent);font-weight:600}
.filters>span,.muted,.meta small,.desc,.foot,.link{color:var(--muted)}
.filters>span{font-size:14px;white-space:nowrap}
.catalog{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:36px 24px}
.grid,.rows{display:contents}
.toolbar+.catalog{margin-top:24px}
.listing,.frame{position:relative}
.card,.row{display:block;text-decoration:none}
.frame{display:block;overflow:hidden;background:var(--paper2);aspect-ratio:1;border-radius:8px}
.art,.photo{display:block;width:100%;height:100%}
.art .bg{fill:var(--paper2)}.art .a{fill:var(--accent)}.art .b{fill:var(--ink)}
.photo{position:absolute;top:0;left:0;width:302%;height:201%;max-width:none}
.bud-vase,.arch-planter{left:-101%}.serving-bowl,.tile-coasters{left:-202%}
.linen-napkins,.arch-planter,.tile-coasters{top:-101%}
.feature,.listing .save{position:absolute;top:14px}
.feature{left:14px;background:var(--paper);border-radius:4px;padding:6px 10px}
.feature h2{font:600 12px/1.3 -apple-system,sans-serif}
.listing .save{right:14px}
.save button{justify-content:center;gap:10px}
.listing .save button{width:40px;height:40px;border-radius:50%;background:var(--paper)}
.listing .save button:hover{background:var(--paper2)}
.save svg{width:20px;height:20px}
.save [aria-pressed=true] svg{fill:var(--accent);stroke:var(--accent)}
.meta{display:grid;grid-template-columns:minmax(0,1fr) auto;gap:4px 12px;align-items:baseline;padding:16px 0 0}
.meta h2{font-size:clamp(20px,1.8vw,28px)}
.listing a:hover h2{text-decoration:underline;text-underline-offset:5px;text-decoration-thickness:1px}
.meta p{margin:0}.meta .price{font-weight:550}
.meta>:nth-child(n+3){grid-column:1/-1;font-size:14px}
.pages{margin-top:40px}
.empty{grid-column:1/-1;padding:48px 0;color:var(--muted)}
.foot{flex-wrap:wrap;padding-block:28px;font-size:14px;border-top:1px solid var(--line)}
.product{display:grid;grid-template-columns:1.1fr 1fr;gap:7%;align-items:start;max-width:1220px;margin:auto}
.info{padding-top:5%;max-width:470px}
.info .price{font-size:22px;margin:12px 0 20px}
.info h1,.cart h1{font-size:clamp(36px,4vw,56px)}
.desc{white-space:pre-line}
.buy{display:grid;gap:16px;margin-top:24px}
label{display:grid;gap:6px;font-weight:550;font-size:14px}
input,select{padding:10px 12px;min-height:44px;border:1px solid var(--line);border-radius:6px;background:var(--paper)}
.info .save button{width:100%;padding:15px}
.shipping{margin-top:16px;border-block:1px solid var(--line)}
.shipping summary{padding:16px 0}
.cart{max-width:860px;margin:42px auto 0}
.cart h1{margin-bottom:24px}
.cart .muted{font-size:14px}
table{width:100%;border-collapse:collapse;margin:16px 0}
th,td{text-align:left;padding:14px 10px;border-bottom:1px solid var(--line)}
th{font-size:14px}
td input{width:74px}
.cart-item{gap:14px}.cart-item .frame{width:74px;flex:none}
.num{text-align:right}
.totals{display:grid;grid-template-columns:1fr auto;gap:10px 24px;margin:28px 0}
.totals dd{margin:0;text-align:right}
.total{font-weight:650;font-size:18px}
.link{text-decoration:underline;font-size:14px;min-height:42px}
.cart .primary{width:100%}
.notice,.ok,.soldout{padding:12px 16px;border-radius:6px;background:var(--paper2)}
.ok{border-left:4px solid var(--accent)}
.accent-ink{--accent:#243c30;--on-accent:#fff}.accent-clay{--accent:#924323;--on-accent:#fff}
.accent-moss{--accent:#425c31;--on-accent:#fff}.accent-sea{--accent:#165b70;--on-accent:#fff}.accent-plum{--accent:#6d3a6e;--on-accent:#fff}
@media(max-width:960px){
.top nav{gap:16px}.top nav a:first-child span{display:none}
.meta{display:block}.meta .price{margin-top:5px;font-size:15px}
.studio .hero{grid-template-columns:48% 52%}
.hero h1{font-size:clamp(31px,4.2vw,41px)}
.catalog{gap:28px 16px}
}
@media(max-width:740px){
.top{flex-wrap:wrap;gap:8px;padding-block:10px 14px}
.brand{font-size:22px;flex:1;min-width:0;gap:6px}
.mark{width:30px;height:30px}
.top nav{gap:14px;font-size:14px}
.top nav a{gap:5px}
.search{width:100%;order:3}
.search input,.search button{height:40px;min-height:40px;font-size:16px}
.studio .hero{grid-template-columns:1fr}
.scene{height:auto;aspect-ratio:2/1;order:-1}
.intro{padding:26px var(--gutter) 30px}
.hero h1{font-size:clamp(31px,7.3vw,42px);max-width:24ch;line-height:1.08;margin-bottom:20px}
.kicker{margin-bottom:12px;font-size:11px}
#collection{margin-top:28px}
.toolbar{gap:12px;flex-wrap:wrap}
.toolbar h2{font-size:29px}
.sort{font-size:13px}
.sort summary{padding:8px 10px;gap:6px}
.filters{margin:6px 0 18px}
.filters nav{gap:0 16px}
.filters nav a{font-size:14px}
.filters>span{display:none}
.catalog{grid-template-columns:repeat(2,minmax(0,1fr));gap:24px 14px}
.listing .save,.feature{top:8px}
.listing .save{right:8px}
.listing .save button{width:36px;height:36px}
.feature{left:8px;padding:5px 7px}
.feature h2{font-size:11px}
.meta{padding-top:10px}
.meta h2{font-size:20px}
.product{grid-template-columns:1fr;gap:20px}
.info{padding:0;max-width:none}
.trail{margin:12px 0 18px}
.foot{font-size:13px}
.cart{margin-top:24px}
.cart form table th:nth-child(2),.cart form table td:nth-child(2){display:none}
.cart form table{font-size:14px}
td,th{padding:10px 3px}
.cart form thead{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
.cart form table,.cart form tbody{display:block}
.cart form tr{display:grid;grid-template-columns:1fr auto auto;align-items:center;column-gap:12px;padding:16px 0;border-bottom:1px solid var(--line)}
.cart form td{border:none;padding:0}
.cart form td:first-child{grid-row:1;grid-column:1/3}
.cart form td:nth-child(3){grid-row:2;grid-column:1;margin-left:68px}
.cart form td:nth-child(4){grid-row:1;grid-column:3;white-space:nowrap;font-weight:600}
.cart form td:last-child{grid-row:2;grid-column:3;text-align:right}
.cart .link{white-space:nowrap}
.cart .cart-item{flex-direction:row;align-items:center;gap:12px}
td input{width:54px;padding:6px}

.cart-item .frame{width:56px}
}
@media(max-width:510px){
.sort summary span{display:none}.toolbar h2{font-size:25px}
.sort summary{border:none;padding-inline:0}
.top nav{gap:12px}.cart-link span{font-size:0}.cart-link .badge{font-size:12px}
.cart-link .badge{margin-left:1px}
.foot span:first-child{width:100%;font-size:19px;font-family:var(--serif)}
.announcement{font-size:12px}
}
@media(max-width:370px){body{--gutter:14px}.brand{font-size:19px}.top nav{gap:9px}.filters nav{gap:0 11px}}
")
(def market-css "
.theme-market{--paper:#fdfcf8;--paper2:#f1ebdf;--ink:#23291f;--muted:#606158;--line:#dcdad0}
")
(def atelier-css "
.theme-atelier{--paper:#f8f6ef;--paper2:#ebe4d6;--ink:#2b261e;--muted:#666156;--line:#d8d1c5}
.theme-atelier .catalog{grid-template-columns:1fr}
.theme-atelier .row{display:grid;grid-template-columns:40% 1fr;gap:5%;align-items:center}
.theme-atelier .frame,.theme-atelier .primary{border-radius:0}
.theme-atelier .row .meta{display:block}
.theme-atelier .row .meta p{margin-top:10px}
.theme-atelier .row .meta h2{font-size:32px}
@media(max-width:740px){.theme-atelier .row{display:block}.theme-atelier .row .meta h2{font-size:26px}}
")
(defn stylesheet () (str base-css market-css atelier-css))

(def sample-store
  (object "slug" "sample" "name" "Sample <Shop>" "headline" "Hello & welcome" "theme" "market"
          "accent" "ink" "free_over" 5000 "shipping" 500 "cart_count" 2 "release" 1))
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
