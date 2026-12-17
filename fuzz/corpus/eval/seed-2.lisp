
; Append to shop.lisp to publish the complete next release. An existing
; renderer now calls this replacement, built with a new template macro.
(defmacro marked-price (amount)
  `(str "<mark>" (price ,amount) "</mark>"))
(defn card (p)
  (str "<li><strong>" (html/escape (map/get p "title")) "</strong> "
       (marked-price (map/get p "cents")) "</li>"))
