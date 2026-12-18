; Remove the leading semicolons to try a section.
; (defcomponent banner (headline)
;   (element p (element strong "New arrivals") " · Made in small batches"))

; (defcomponent caption (title price available)
;   (if available (element small "In stock") (element em "Back soon")))

; (defcollection featured (title price available)
;   (and available (<= price 5000)))

; Prices and subtotal are in cents. Discount is a percentage.
; (defpromotion summer-sale
;   (when (>= subtotal 10000)
;     (discount 15)
;     (free-shipping)))
