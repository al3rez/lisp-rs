; A private preview until you choose Publish. Amounts are in cents.
(defcomponent banner (headline)
  (element p (element strong "Summer sale")
             " · 15% off and free shipping from $30"))

(defcomponent caption (title price available)
  (if available
    (element small "Ready to ship")
    (element em "Back soon")))

(defcollection featured (title price available)
  (and available (<= price 2000)))

(defpromotion summer-sale
  (when (>= subtotal 3000)
    (discount 15)
    (free-shipping)))
