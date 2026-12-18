//! Sign-up, login and cookie sessions. Password hashing stays off the owner thread.
use super::{Ctx, Req, Resp, Result, clean, db, field, pages, random_token, same, sha256, slug_ok};
use std::{fs::File, io::Read, sync::Arc};

fn hash_password(password: &str) -> Result<String> {
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
    let mut salt = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut salt)?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| e.to_string())?
        .to_string())
}

fn verify_password(password: &str, hash: &str) -> bool {
    use argon2::{Argon2, PasswordHash, PasswordVerifier};
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

/// A valid hash to compare against for unknown accounts, so response time
/// does not reveal which emails are registered.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$6S9Vb8Bq3JbQOhNeTQK1d8b6h1u6l5BUN9hEMOtw0YQ";

async fn hashed<T: Send + 'static>(ctx: &Ctx, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let _permit = ctx.hashing.acquire().await.ok()?;
    tokio::task::spawn_blocking(f).await.ok()
}

async fn start_session(ctx: &Arc<Ctx>, merchant: i64) -> Resp {
    let (Ok(token), Ok(csrf)) = (random_token(), random_token()) else {
        return Resp::busy();
    };
    let hashed = sha256(&token);
    let cookie = ctx.set_cookie("bz_session", &token, 14 * 86400);
    ctx.with("session", move |c| {
        db::start_session(&c.db, merchant, &hashed, &csrf)?;
        Ok(Resp::redirect("/admin").cookie(cookie))
    })
    .await
}

pub(super) async fn signup(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let f = &r.form;
    let email = field(f, "email").trim().to_lowercase();
    let password = field(f, "password").to_owned();
    let slug = field(f, "slug").trim().to_lowercase();
    let name = clean(field(f, "name"), 60, false).unwrap_or_default();
    let error = if email.len() > 254
        || email.chars().any(char::is_whitespace)
        || !email
            .split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && b.contains('.'))
    {
        Some("Enter a valid email address.")
    } else if password.chars().count() < 10 || password.len() > 200 {
        Some("Use a password of at least 10 characters.")
    } else if name.is_empty() {
        Some("Give your store a name.")
    } else if !slug_ok(&slug, 30) || slug.len() < 3 {
        Some("Store addresses use 3 to 30 lowercase letters, numbers and dashes.")
    } else {
        None
    };
    if let Some(error) = error {
        return Resp::html(422, pages::signup(Some(error), f));
    }
    let Some(Ok(hash)) = hashed(ctx, move || hash_password(&password)).await else {
        return Resp::busy();
    };
    let form = r.form.clone();
    let outcome = ctx
        .owner
        .run(move |c| {
            let theme = c.release.themes[0].clone();
            db::sign_up(
                &mut c.db,
                &db::NewStore {
                    email: &email,
                    password: &hash,
                    name: &name,
                    slug: &slug,
                    theme: &theme,
                },
            )
        })
        .await;
    match outcome {
        Some(Ok(Ok(merchant))) => {
            eprintln!("event=signup merchant={merchant}");
            start_session(ctx, merchant).await
        }
        Some(Ok(Err(message))) => Resp::html(409, pages::signup(Some(&message), &form)),
        Some(Err(e)) => Resp::failed("signup", &e),
        None => Resp::busy(),
    }
}

pub(super) async fn login(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let email = field(&r.form, "email").trim().to_lowercase();
    let password = field(&r.form, "password").to_owned();
    if email.len() > 254 || password.len() > 200 {
        return Resp::html(
            422,
            pages::login(Some("Email or password is incorrect."), ""),
        );
    }
    let key = email.clone();
    let Some(found) = ctx
        .owner
        .run(move |c| {
            if c.throttled(&key) {
                return Ok(Err(()));
            }
            db::password_hash(&c.db, &key).map(Ok)
        })
        .await
    else {
        return Resp::busy();
    };
    let found = match found {
        Ok(Ok(found)) => found,
        Ok(Err(())) => {
            return Resp::html(
                429,
                pages::login(Some("Too many attempts. Try again in 15 minutes."), &email),
            );
        }
        Err(e) => return Resp::failed("login", &e),
    };
    let (merchant, hash) = found.unwrap_or((0, DUMMY_HASH.into()));
    let Some(ok) = hashed(ctx, move || verify_password(&password, &hash)).await else {
        return Resp::busy();
    };
    if ok && merchant > 0 {
        return start_session(ctx, merchant).await;
    }
    let key = email.clone();
    ctx.owner.run(move |c| c.failed(&key)).await;
    Resp::html(
        401,
        pages::login(Some("Email or password is incorrect."), &email),
    )
}

pub(super) async fn logout(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let token = ctx.get_cookie(&r, "bz_session");
    let csrf = field(&r.form, "csrf").to_owned();
    let clear = ctx.set_cookie("bz_session", "", 0);
    ctx.with("logout", move |c| {
        if let Some((s, _)) = c.admin(&token)?
            && same(&csrf, &s.csrf)
            && let Some(t) = &token
        {
            c.db.execute("DELETE FROM sessions WHERE token=?", [sha256(t)])?;
        }
        Ok(Resp::redirect("/login").cookie(clear))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timing_decoy_is_a_parseable_argon2_hash() {
        assert!(argon2::PasswordHash::new(DUMMY_HASH).is_ok());
        assert!(!verify_password("anything", DUMMY_HASH));
        let real = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &real));
        assert!(!verify_password("correct horsE", &real));
    }
}
