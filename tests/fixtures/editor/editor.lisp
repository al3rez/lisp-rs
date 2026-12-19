; Compose the editor with the API. The operator publishes this whole bundle.
; Compare the last product the merchant saw with the current version before
; accepting an edit. Another tab may have changed it in the meantime.
(defn edit-product (body)
  (if (object? body)
    (let ((expected (map/get body "expected"))
          (next (map/get body "next")))
      (if (all (= (map/keys body) '("expected" "next"))
               (if expected (valid-product expected) (= expected nil))
               (if next (valid-product next) (all (= next nil) expected))
               (if (all expected next)
                   (= (map/get expected "sku") (map/get next "sku")) true))
        (let ((sku (map/get (if next next expected) "sku")))
          (if (= expected (map/get state sku))
            (if next (put-product next) (delete-product expected))
            (list 409 "text" "catalog changed")))
        (list 422 "text" "invalid edit")))
    (list 422 "text" "expected an edit")))
(defn page ()
  (str "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">"
       "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">"
       "<link rel=\"stylesheet\" href=\"/store.css\"><title>Store</title>"
       "<main><h1>Store</h1>"
       (if (= (count state) 0) "<p>New products coming soon.</p>"
           (str "<ul>" (cards (map/keys state) "") "</ul>"))
       "</main></html>"))

(def api-request request)
(defn request (method path body)
  (let ((key (str method " " path)))
    (if (= key "GET /edit") (list 200 "editor" editor-html)
      (if (= key "GET /editor.js") (list 200 "javascript" editor-js)
        (if (= key "GET /store.css") (list 200 "css" editor-css)
          (if (= key "POST /edit") (edit-product body)
            (api-request method path body)))))))
