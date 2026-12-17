; handle stays compiled while the control socket replaces render.
(defonce visits 0)
(defn render (path n) (str "v1 " path " #" n))
(defn handle (path)
  (set! visits (+ visits 1))
  (render path visits))
