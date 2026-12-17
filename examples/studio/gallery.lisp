(defn card (p)
  (str "<li>" (picture p) "<div class=caption><h2>" (field p "title")
       "</h2><span>" (money (map/get p "cents")) "</span></div><p>" (field p "description") "</p></li>"))
(defn collection () (str "<ul class=prints>" (cards (map/keys (products)) "") "</ul>"))
