(defmacro badge (n) `(str "visit " ,n))
(defn render (path n) (str "v2 " path " (" (badge n) ")"))
