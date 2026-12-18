(ns classic)
; HTML fragments are immutable artwork and copy supplied by the host.
; Anything coming from a request or catalog passes through text.
(defmacro text (obj key) `(html/escape (map/get ,obj ,key)))
(defmacro choose (& pairs)
  (if (= pairs '()) "" `(if ,(first pairs) ,(first (rest pairs)) (choose ,@(rest (rest pairs))))))
(defn join (f xs out)
  (if (= xs '()) out (join f (rest xs) (str out (f (first xs))))))
(defn each (xs f) (join f xs ""))

(defn tab (active key label)
  (str "<a href='" (if (= key "Welcome") "/classic" (str "/classic/search?dept=" key))
       "'" (if (= key active) " aria-current='page'" "") ">" label "</a>"))

(defmacro tabs (active & entries)
  `(str ,@(seq/map (fn (e)
    (let ((key (first e)) (label (if (second e) (second e) (first e))))
      `(if (= ,active ,key) ,(tab key key label) ,(tab "" key label)))) entries)))

(defn masthead (active)
  (str "<header><a class=badge href=/classic/help>Bazaar · 2000 replica<br>Mock shopping only</a>"
       "<nav aria-label=Stores class=tabs><div class=top>"
       (tabs active ("Auctions") ("Art" "Art &amp; Collectibles") ("zShops")
                    ("Tools" "Tools &amp; Hardware") ("Garden" "Lawn &amp; Patio"))
       "</div><div class=bottom>"
       (tabs active ("Welcome") ("Books") ("Music") ("Video" "DVD &amp; Video")
                    ("Electronics") ("Software") ("Toys" "Toys &amp; Video Games"))
       "</div></nav>" header))

; Build both safe option labels once. Only the selection depends on the request.
(defmacro options (selected & names)
  `(str ,@(seq/map (fn (name)
    (let ((start (str "<option value='" (html/escape name) "'"))
          (end (str ">" (if (= name "") "All Products" (html/escape name)) "</option>")))
      `(if (= ,selected ,name) ,(str start " selected" end) ,(str start end)))) names)))

(defn search-box (q dept)
  (str "<section class=lookup><h2 class=art>Search</h2><form class=search action=/classic/search>"
       "<select name=dept aria-label=Department>"
       (options dept "" "Books" "Music" "Video" "Electronics" "Software" "Toys"
                     "Games" "Tools" "Garden" "Auctions" "Art" "zShops")
       "</select><div><input name=q aria-label=Keywords maxlength=128 value='" (html/escape q) "'><button class=art>Go!</button></div>"
       "Search of the Day:<br><a href='/classic/search?q=fleece'>fleece</a></form></section>"))

(defn home (data)
  (str "<div class=date>Friday, April 7, 2000</div><div class=columns><aside class=left>"
       "<div class=pokemon><span class=art></span>Catch Pokémon in zShops' <a href='/classic/search?dept=zShops&amp;q=toys'>Toys Shop</a>.</div>"
       (search-box "" "") browse "</aside>" feature
       "<aside class=news><h2 class='art whats'>What's new at Amazon.com</h2><div class=sign>"
       (if (map/get data "signed")
           "<b>Hello, Alex!</b><br>Visit <a href=/classic/account>Your Account</a><br>or <a href=/classic/wish>your Wish List</a>."
           "<b>Already a customer?</b><br><a href=/classic/account>Sign in</a> to see what's<br><a href='/classic/search?dept=New'><strong>New for You</strong></a>.")
       "</div>" news "</aside></div>"))

(defn item-path (item)
  (str "/classic/item/" (text item "id")
       (if (map/get item "from") (str "?dept=" (text item "from")) "")))

(defn link (item)
  (str "<a href='" (item-path item) "'>" (text item "title") "</a>"))

(defn action (item verb label)
  (str "<form method=post action=/classic/" verb "><input type=hidden name=id value='" (text item "id")
       "'><button>" label "</button></form>"))

(defn save (item)
  (if (map/get item "saved") (action item "remove" "Remove from Wish List")
      (action item "save" "Add to my Wish List")))

(defn buy (item)
  (if (map/get item "auction")
      (action item "bid" "Raise mock bid by $1")
      (action item "add" "Add to Shopping Cart")))

(defn price (item)
  (if (map/get item "auction")
      (str "<b>Current bid:</b> <em>" (text item "bid") "</em>")
      (str "<b>Our Price:</b> <em>" (text item "amount") "</em>")))

(defn photo-url (item) (map/get photos (map/get item "id")))

; Keep the first screen eager. Later rows load near the viewport, including
; cart and receipt rows. Pass hints separately from persisted shopping data.
(defn thumbnails (rows draw left out)
  (if (empty? rows) out
    (let ((row (first rows)))
      (thumbnails (rest rows) draw (- left 1)
        (str out (draw (if (< 0 left) (map/assoc row "eager" true) row)))))))

(defn cover (item)
  (str "<a href='" (item-path item) "' class=cover aria-label='" (text item "title")
       "'><img src='" (photo-url item) "' width=96 height=142 decoding=async "
       (choose (map/get item "primary") "fetchpriority=high"
               (map/get item "eager") "loading=eager"
               true "loading=lazy")
       " alt='" (text item "title") "'></a>"))

(defn result (item)
  (str "<article class=result>" (cover item)
       "<div><h3>" (link item) "</h3>by " (text item "maker") "<br>" (text item "format")
       "<p>" (text item "description") "</p>" (price item)
       (if (map/get item "rating") (str " · Your rating: " (map/get item "rating") "/5") "")
       "</div><div>" (buy item) (save item) "</div></article>"))

(defn results (view data)
  (str "<h1>" (choose
                (= view "wish") "Your Wish List"
                (= view "community") "Community · Your ratings"
                true (str "Search Results · " (map/get data "count") " matches "
                          (if (= (map/get data "dept") "") "in All Products" (str "in " (text data "dept")))
                          (if (= (map/get data "q") "") "" (str " for “" (text data "q") "”"))))
       "</h1>"
       (if (= (map/get data "count") 0)
         (str "<p>" (choose
                    (= view "wish") "Your Wish List is empty. Save an item to find it here."
                    (= view "community") "Rate a product on its detail page to start your private collection of reviews."
                    true "We found no matches. Try fewer words or choose All Products.")
              "</p><p>Try <a href=/classic/item/hearts>Hearts in Atlantis</a> or <a href=/classic/search>browse all products</a>.</p>")
         (thumbnails (map/get data "rows") result 5 ""))))

(defn related-link (item) (str "<li>" (link item) "&#59; " (text item "maker") "</li>"))

(defn product (item related dept)
  (let ((book (= (map/get item "id") "hearts")))
    (str (if (= dept "Books") bookhead (masthead dept)) "<div class=detail><aside><b>Product Information</b><nav><b>at a glance</b>"
         "<a href=#reviews>reviews</a><a href=#about>about this item</a><a href=#related>if you like this item…</a>"
         "<a href=/classic/wish>my wish list</a><a href=/classic/cart>shopping cart</a></nav>"
         "<b>Keyword Search</b>" (search-box "" dept)
         "Full search: <a href='/classic/search?dept=Books'>Books</a>, <a href='/classic/search?dept=Music'>Music</a>, <a href='/classic/search?dept=Video'>Video</a>, <a href='/classic/search?dept=Toys'>Toys</a>, or <a href='/classic/search?dept=Electronics'>Electronics</a></aside>"
         "<main><h1>" (text item "title") "</h1>by <a href='#about'>" (text item "maker") "</a>"
         "<div class=info><div class=buy><div>" (buy item)
         (if (map/get item "auction") "Private practice auction" "<b>Simulated shopping<br>No real charges.</b>")
         "<br><a href=/classic/help>Learn more.</a></div>" (save item)
         "<p>(We'll set one up for you)<br><a href=/classic/wish>View my Wish List</a></p></div>"
         (cover (map/assoc item "primary" true))
         (if book "<b>List Price:</b> <s>$28.00</s><br>" "") (price item)
         (if book "<br><b>You Save:</b> <em>$14.00 (50%)</em>" "")
         "<p><b>Availability:</b> " (if (map/get item "auction") "Open for mock bids." "Usually ships within 24 hours.") "</p>"
         "<div class=spec>" (if book "<b>Hardcover</b> – 523 pages (September 14, 1999)" (text item "format")) "</div>"
         (if book "<small>Scribner&#59; ISBN: 0684853515 &#59; Dimensions (in inches): 1.73 x 9.69 x 6.53</small><br><b>Other Editions:</b> Audio Cassette (Unabridged), Audio CD (Unabridged), Large Print<p><b>Amazon.com Sales Rank:</b> 37<br><small><b>Avg. Customer Review:</b> <span class=stars>★★★★☆</span><br>Number of Reviews: 107</small></p>" "")
         "</div><div id=reviews><a href=#rate><b>Rate this item</b></a> and save your rating in this browser."
         (if (map/get item "rating") (str " Your rating: " (map/get item "rating") "/5") "") "</div>"
         "<h2 id=related>Customers who bought this " (if book "book" "item") " also bought:</h2><ul>"
         (each related related-link) "</ul><div class=right><a href=/classic/search>Click here for more suggestions…</a></div>"
         "<h2>Our auction &amp; zShops sellers recommend:</h2><ul>"
         (if book "<li><a href=/classic/item/dark>**The Dark Half**STEPHEN KING!* 1st Edition HC!*</a></li><li><a href=/classic/item/cujo>Stephen King: Cujo</a></li><li><a href=/classic/item/tommy>Stephen King: The Tommyknockers</a></li>"
             "<li><a href='/classic/search?dept=Auctions'>View auction lots</a></li><li><a href='/classic/search?dept=zShops'>Browse zShops</a></li>")
         "</ul><h2 id=about>About this item</h2>" (text item "description")
         "<h2 id=rate>Rate this item</h2><form action=/classic/rate method=post><input type=hidden name=id value='" (text item "id")
         "'><label>Your rating <select name=stars><option>5</option><option>4</option><option>3</option><option>2</option><option>1</option></select> out of 5 </label>"
         "<button>Save private rating</button></form></main></div>")))

(defn line (row edit)
  (str "<tr><td>" (cover row) (link row) "<br>" (text row "format") "</td><td>"
       (if edit
         (str "<form method=post action=/classic/quantity><input type=hidden name=id value='" (text row "id")
              "'><input type=number aria-label=Quantity name=quantity min=0 max=99 required value=" (map/get row "quantity") "><button>Update</button></form>"
              "<form method=post action=/classic/quantity><input type=hidden name=quantity value=0><button name=id value='" (text row "id") "'>Delete</button></form>")
         (map/get row "quantity"))
       "</td><td>" (text row "amount") "</td></tr>"))

(defn basket (view bag rev)
  (str "<h1>" (choose (= view "cart") "Your Shopping Cart" (= view "checkout") "Review your mock order"
                     true (str "Thank you for your mock order #" (map/get bag "number"))) "</h1>"
       (if (= (map/get bag "count") 0) "<p>Your Shopping Cart is empty.</p>"
         (str "<table><thead><tr><th>Item</th><th>Quantity</th><th>Price</th></tr></thead><tbody>"
              (thumbnails (map/get bag "rows") (fn (row) (line row (= view "cart"))) 5 "")
              "</tbody></table><p class=right><b>Subtotal (" (map/get bag "count") " items): <em>" (text bag "total") "</em></b></p>"
              (choose
                (= view "cart") "<a class=proceed href=/classic/checkout>Proceed to Checkout »</a>"
                (= view "checkout") (str "<div class=notice><b>Mock checkout only</b><p>Delivery to Alex Example · Sample City, USA. Free simulated shipping. No payment or shipment will occur.</p>"
                     "<form action=/classic/place method=post><input type=hidden name=revision value=" rev "><button>Place mock order</button></form></div>")
                true "<p>Order complete. No money moved and no goods will ship.</p><a href=/classic/account>View your orders</a>")))
       "<p><a href=/classic>Continue shopping</a></p>"))

(defn account (data)
  (str "<h1>Your Account</h1><p>This historical demo uses a fictional shopper. No credentials are needed.</p>"
       (if (map/get data "signed")
           "<b>Welcome, Alex Example.</b><form action=/classic/leave method=post><button>Leave demo profile</button></form>"
           "<form action=/classic/enter method=post><button>Sign in as Alex (demo)</button></form>")
       "<p><a href=/classic/wish>Your Wish List</a> · <a href=/classic/cart>Your Shopping Cart</a> · <a href=/classic/community>Your ratings</a></p>"
       "<h2>Recent mock orders on this browser</h2>"
       (if (= (map/get data "orders") '()) "<p>No orders yet.</p>"
           (each (map/get data "orders") (fn (order)
              (str "<p><a href=/classic/order/" (map/get order "number") ">Order #" (map/get order "number") "</a> · " (text order "total") "</p>"))))))

(defn content (view data)
  (choose
    (= view "account") (account data)
    (= view "cards") (str "<h1>Free e-Cards</h1><p>Preview a greeting. No email is sent.</p>"
          "<a href='/classic/cards?card=birthday'>Birthday</a> | <a href='/classic/cards?card=thanks'>Thank you</a> | <a href=/classic/cards>Travel</a>"
          "<div class=card>★<br>" (text data "card") "</div>")
    (= view "help") "<h1>Welcome to April 2000</h1><p>Bazaar is a historical shopping demo, unaffiliated with Amazon. All prices, availability, bids, rankings and orders are simulated. Never enter real account or payment details.</p><h2 id=order>How to Order</h2><ol><li>Browse a store or search for a title.</li><li>Choose Add to Shopping Cart, then review quantities in your <a href=/classic/cart>cart</a>.</li><li>Proceed to Checkout and place a mock order.</li></ol><p>Use <a href=/classic/account>Your Account</a> to review the last ten orders in this browser. Cart contents, bids, ratings and Wish List are private to this browser session and expire after 90 days without changes.</p>"
    (map/get data "basket") (basket view (map/get data "basket") (map/get data "revision"))
    true (results view data)))

(defn layout (view data)
  (choose
    (= view "home") (str (masthead "Welcome") (home data))
    (= view "item") (product (map/get data "item") (map/get data "related") (map/get data "active"))
    true (str (masthead (map/get data "active")) "<div class=inside><aside class=left>"
              (if (= view "search") (search-box (map/get data "q") (map/get data "dept")) (search-box "" ""))
              browse "</aside><main>" (content view data) "</main></div>")))

(defn render (view data)
  (str "<!doctype html><html lang=en class='" (if (= view "item") (if (= (map/get data "active") "Books") "product" "store") "store") "'><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'>"
       "<link rel=stylesheet href='" css-url "'>"
       "<link rel=preload as=image fetchpriority=high href='"
       (if (= view "item") (photo-url (map/get data "item")) art-url) "'>"
       "<title>" (if (= view "item") (text (map/get data "item") "title") (if (= view "home") "Welcome" view)) " | Bazaar · April 2000 replica</title></head><body>"
       (layout view data)
       "<footer><a href=/classic>Welcome</a> | <a href=/classic/cart>Shopping Cart</a> | <a href=/classic/wish>Wish List</a> | <a href=/classic/help>Help</a> | <a href=/>Bazaar</a><br>Historical replica · Simulated shopping only · Unaffiliated with Amazon</footer></body></html>"))
