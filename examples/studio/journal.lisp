; Publishing Journal changes the template language and recompiles its uses.
(defmacro story (item & copy)
  `(str "<li>" (picture ,item) "<article>" ,@copy "</article></li>"))
(defn card (p)
  (story p "<small>" (field p "sku") "</small><h2>" (field p "title") "</h2><p>"
         (field p "description") "</p><strong>" (money (map/get p "cents")) "</strong>"))
(defn collection () (str "<ol class=prints>" (cards (map/keys (products)) "") "</ol>"))
