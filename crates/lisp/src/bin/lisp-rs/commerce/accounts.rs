//! Sign-up, login and cookie sessions. Password hashing stays off the owner thread.
use super::{Ctx, Req, Resp, Result, clean, db, field, pages, random_token, same, sha256, slug_ok};
use std::sync::Arc;
#[path = "../../../../../../lisp-rattle/cli/src/identity.rt"]
mod identity;
pub(super) use identity::{Admission, Attempts};
use identity::{DUMMY_HASH, Registration};

fn hash_password(password: &str) -> Result<String> {
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt)?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
    Ok(Argon2::default().hash_password(password.as_bytes(), &salt).map_err(|e| e.to_string())?.to_string())
}

fn verify_password(password: &str, hash: &str) -> bool {
    use argon2::{Argon2, PasswordHash, PasswordVerifier};
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

async fn hashed<T: Send + 'static>(
    limit: &Arc<tokio::sync::Semaphore>,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let permit = limit.clone().acquire_owned().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .ok()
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
    let Registration { email, name, slug } = match identity::registration(f) {
        Ok(input) => input,
        Err(error) => return Resp::html(422, pages::signup(Some(error), f)),
    };
    let password = field(f, "password").to_owned();
    let Some(Ok(hash)) = hashed(&ctx.hashing, move || hash_password(&password)).await else {
        return Resp::busy();
    };
    let outcome = on_owner!(ctx, "signup", move |c| {
        db::sign_up(&mut c.db, &email, &hash, &name, &slug, &c.release.program.themes[0])
    });
    match outcome {
        Ok(merchant) => {
            eprintln!("event=signup merchant={merchant}");
            start_session(ctx, merchant).await
        }
        Err(message) => Resp::html(409, pages::signup(Some(&message), f)),
    }
}

pub(super) async fn login(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let email = field(&r.form, "email").trim().to_lowercase();
    let password = field(&r.form, "password").to_owned();
    if email.len() > 254 || password.len() > 200 {
        return Resp::html(422, pages::login(Some("Email or password is incorrect."), ""));
    }
    let key = email.clone();
    let found = on_owner!(ctx, "login", move |c| {
        let Some(window) = c.attempts.reserve(&key, db::now()) else { return Ok(None) };
        db::password_hash(&c.db, &key).map(|found| Some((window, found)))
    });
    let Some((window, found)) = found else {
        return Resp::html(429, pages::login(Some("Too many attempts. Try again in 15 minutes."), &email));
    };
    let (merchant, hash) = found.unwrap_or((0, DUMMY_HASH.into()));
    let Some(ok) = hashed(&ctx.hashing, move || verify_password(&password, &hash)).await else {
        return Resp::busy();
    };
    if ok && merchant > 0 {
        ctx.owner.run(move |c| c.attempts.success(&email, window)).await;
        return start_session(ctx, merchant).await;
    }
    Resp::html(401, pages::login(Some("Email or password is incorrect."), &email))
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

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[tokio::test]
    async fn canceled_waiter_cannot_release_running_hash() {
        let limit = Arc::new(tokio::sync::Semaphore::new(2));
        let held = limit.try_acquire().unwrap();
        let other = limit.clone();
        let (entered, rx) = tokio::sync::oneshot::channel();
        let (exit, wait) = std::sync::mpsc::channel();
        let job = tokio::spawn(async move {
            hashed(&other, move || {
                entered.send(()).unwrap();
                let _ = wait.recv_timeout(std::time::Duration::from_secs(5));
            })
            .await
        });
        rx.await.unwrap();
        job.abort();
        let _ = job.await;
        assert!(limit.try_acquire().is_err());
        exit.send(()).unwrap();
        drop(held);
        let _both = limit.acquire_many(2).await.unwrap();
    }
}
