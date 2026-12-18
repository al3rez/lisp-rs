use crate::{Native, Value};

type Output = Result<Value, String>;

fn int(x: &Value) -> Result<i64, String> {
    x.as_int().ok_or_else(|| format!("expected integer, got {x}"))
}
fn list(x: &Value) -> Result<&[Value], String> {
    x.as_list().ok_or_else(|| format!("expected list, got {x}"))
}
pub(crate) fn args<const N: usize>(xs: &[Value]) -> Result<&[Value; N], String> {
    xs.try_into().map_err(|_| format!("expected {N} arguments, got {}", xs.len()))
}
fn fold(start: i64, xs: &[Value], op: fn(i64, i64) -> Option<i64>) -> Output {
    let mut n = start;
    for x in xs {
        n = op(n, int(x)?).ok_or("integer overflow")?;
    }
    Ok(Value::int(n))
}
fn subtract(xs: &[Value]) -> Output {
    match xs {
        [] => Err("expected at least one argument".into()),
        [_] => fold(0, xs, i64::checked_sub),
        [x, rest @ ..] => fold(int(x)?, rest, i64::checked_sub),
    }
}
fn join(xs: &[Value]) -> Output {
    use std::fmt::Write;
    let bytes = xs.iter().filter_map(Value::as_str).map(str::len).sum::<usize>();
    let mut s = String::with_capacity(bytes.min(crate::value::MAX_WEIGHT));
    for x in xs {
        if let Some(text) = x.as_str() {
            s.push_str(text);
        } else {
            write!(s, "{x}").unwrap();
        }
        fail_if!(s.len() > crate::value::MAX_WEIGHT, "string size limit exceeded");
    }
    Ok(Value::string(&s))
}

// A native's parameter pattern defines its arity. Variadic functions take
// the whole slice. The public Rust FFI remains a plain function pointer.
macro_rules! natives {
    ($($name:literal $params:tt => $body:expr;)*) => {
        pub const BUILTINS: &[(&str, Native)] = &[$(($name, natives!(@call $params $body))),*];
    };
    (@call [$($param:ident),*] $body:expr) => {
        |xs| { let [$($param),*] = $crate::builtins::args(xs)?; $body }
    };
    (@call $xs:ident $body:expr) => { |$xs| $body };
}
pub(crate) use natives;

natives! {
    "core/+" xs => fold(0, xs, i64::checked_add);
    "core/*" xs => fold(1, xs, i64::checked_mul);
    "core/-" xs => subtract(xs);
    "core//" [a, b] => {
        let divisor = int(b)?;
        fail_if!(divisor == 0, "division by zero");
        Ok(Value::int(int(a)?.checked_div(divisor).ok_or("integer overflow")?))
    };
    "core/=" [a, b] => Ok(Value::boolean(a == b));
    "core/<" [a, b] => Ok(Value::boolean(int(a)? < int(b)?));
    "core/not" [x] => Ok(Value::boolean(!x.truthy()));
    "core/str" xs => join(xs);
    "core/list" xs => Ok(Value::list(xs.to_vec()));
    "core/first" [x] => Ok(list(x)?.first().cloned().unwrap_or_else(Value::nil));
    "core/rest" [x] => Ok(Value::list(list(x)?.get(1..).unwrap_or_default().to_vec()));
    "core/cons" [x, y] => {
        let tail = list(y)?;
        let mut out = Vec::with_capacity(tail.len() + 1);
        out.push(x.clone());
        out.extend_from_slice(tail);
        Ok(Value::list(out))
    };
    "core/count" [x] => {
        let n = match &x.kind {
            crate::Kind::Object(m) => m.len(),
            crate::Kind::Str(s) => s.chars().count(),
            _ => list(x)?.len(),
        };
        Ok(Value::int(n as i64))
    };
    "core/error" xs => Err(join(xs)?.as_str().unwrap().into());
}
