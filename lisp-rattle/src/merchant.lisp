; Trusted vocabulary for store programs. The host checks signatures and
; permits only finite expressions over these arguments and constructors.
(defmacro defcollection (name args test) `(defn ,name ,args ,test))
(defmacro defpromotion (name rule)
  `(defn promotion (subtotal quantity)
     (if ,(second rule) (list ,@(rest (rest rule))) '())))
(defn discount (percent) percent)
(defn free-shipping () true)
(defmacro and (a b) `(if ,a ,b false))
(defmacro or (a b) `(if ,a true ,b))
