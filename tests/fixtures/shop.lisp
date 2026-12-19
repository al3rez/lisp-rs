; A single catalog, in integer cents. This is the only durable binding.
(defonce state (object))

(defmacro all (& tests)
  (if (= tests '()) true `(if ,(first tests) (all ,@(rest tests)) false)))

; Generate nested branches at compile time. The caller supplies the key
; binding, and only the selected action runs at request time.
(defn route-forms (key clauses)
  (if (= clauses '())
    '(list 404 "text" "not found")
    (let ((clause (first clauses)))
      (if (= (count clause) 2)
        `(if (= ,key ,(first clause))
             ,(first (rest clause))
             ,(route-forms key (rest clauses)))
        (error "expected (route action)")))))
(defmacro routes (key & clauses) (route-forms key clauses))

(defn valid-text (s max)
  (all (string? s) (< 0 (count s)) (< (count s) (+ max 1))))
(defn valid-product (p)
  (all (object? p) (= 3 (count p))
       (valid-text (map/get p "sku") 32)
       (valid-text (map/get p "title") 96)
       (integer? (map/get p "cents"))
       (< -1 (map/get p "cents")) (< (map/get p "cents") 100000000)))
(defn put-product (p)
  (if (valid-product p)
    (let ((next (map/assoc state (map/get p "sku") p)))
      (if (< 100 (count next))
        (list 409 "text" "catalog full")
        (do (set! state next) (list 200 "json" p))))
    (list 422 "text" "expected sku, title and integer cents")))
(defn delete-product (p)
  (if (all (object? p) (valid-text (map/get p "sku") 32))
    (do (set! state (map/dissoc state (map/get p "sku")))
        (list 200 "json" (object "removed" (map/get p "sku"))))
    (list 422 "text" "expected sku")))

(defn price (cents)
  (let ((dollars (/ cents 100)))
    (let ((fraction (- cents (* dollars 100))))
      (str "$" dollars "." (if (< fraction 10) "0" "") fraction))))
(defn card (p)
  (str "<li><strong>" (html/escape (map/get p "title")) "</strong> "
       (price (map/get p "cents")) "</li>"))
(defn cards (keys out)
  (if (= keys '()) out
    (cards (rest keys) (str out (card (map/get state (first keys)))))))
(defn page ()
  (str "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">"
       "<title>Store</title><main><h1>Store</h1><ul>"
       (cards (map/keys state) "") "</ul></main></html>"))
(defn request (method path body)
  (let ((key (str method " " path)))
    (routes key
      ("GET /" (list 200 "html" (page)))
      ("GET /products" (list 200 "json" state))
      ("PUT /products" (put-product body))
      ("DELETE /products" (delete-product body))
      ("GET /health" (list 200 "json" (object "ok" true))))))

(defn valid-catalog (keys)
  (if (= keys '()) true
    (let ((p (map/get state (first keys))))
      (all (valid-product p) (= (first keys) (map/get p "sku"))
           (valid-catalog (rest keys))))))
(defn check ()
  (all (object? state) (< (count state) 101)
       (valid-catalog (map/keys state))
       (= (price 305) "$3.05")
       (= (first (request "GET" "/" nil)) 200)
       (= (first (request "GET" "/missing" nil)) 404)))
