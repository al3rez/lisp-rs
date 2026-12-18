use crate::{Native, Value};

type Output = Result<Value, String>;

fn int(x: &Value) -> Result<i64, String> {
    x.as_int()
        .ok_or_else(|| format!("expected integer, got {x}"))
}
fn list(x: &Value) -> Result<&[Value], String> {
    x.as_list().ok_or_else(|| format!("expected list, got {x}"))
}
pub(crate) fn args<const N: usize>(xs: &[Value]) -> Result<&[Value; N], String> {
    xs.try_into()
        .map_err(|_| format!("expected {N} arguments, got {}", xs.len()))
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
fn divide(xs: &[Value]) -> Output {
    let [a, b] = args(xs)?;
    let divisor = int(b)?;
    if divisor == 0 {
        return Err("division by zero".into());
    }
    Ok(Value::int(
        int(a)?.checked_div(divisor).ok_or("integer overflow")?,
    ))
}
fn join(xs: &[Value]) -> Output {
    use std::fmt::Write;
    let bytes = xs
        .iter()
        .filter_map(Value::as_str)
        .map(str::len)
        .sum::<usize>();
    let mut s = String::with_capacity(bytes.min(crate::value::MAX_WEIGHT));
    for x in xs {
        if let Some(text) = x.as_str() {
            s.push_str(text);
        } else {
            write!(s, "{x}").unwrap();
        }
        if s.len() > crate::value::MAX_WEIGHT {
            return Err("string size limit exceeded".into());
        }
    }
    Ok(Value::string(&s))
}

pub const BUILTINS: &[(&str, Native)] = &[
    ("+", |xs| fold(0, xs, i64::checked_add)),
    ("*", |xs| fold(1, xs, i64::checked_mul)),
    ("-", subtract),
    ("/", divide),
    ("=", |xs| {
        let [a, b] = args(xs)?;
        Ok(Value::boolean(a == b))
    }),
    ("<", |xs| {
        let [a, b] = args(xs)?;
        Ok(Value::boolean(int(a)? < int(b)?))
    }),
    ("not", |xs| {
        let [x] = args(xs)?;
        Ok(Value::boolean(!x.truthy()))
    }),
    ("str", join),
    ("list", |xs| Ok(Value::list(xs.to_vec()))),
    ("first", |xs| {
        let [x] = args(xs)?;
        Ok(list(x)?.first().cloned().unwrap_or_else(Value::nil))
    }),
    ("rest", |xs| {
        let [x] = args(xs)?;
        Ok(Value::list(list(x)?.get(1..).unwrap_or_default().to_vec()))
    }),
    ("cons", |xs| {
        let [x, y] = args(xs)?;
        let mut out = vec![x.clone()];
        out.extend_from_slice(list(y)?);
        Ok(Value::list(out))
    }),
    ("count", |xs| {
        let [x] = args(xs)?;
        let n = if let Some(m) = x.as_object() {
            m.len()
        } else if let Some(s) = x.as_str() {
            s.chars().count()
        } else {
            list(x)?.len()
        };
        Ok(Value::int(n as i64))
    }),
    ("error", |xs| Err(join(xs)?.as_str().unwrap().into())),
];
