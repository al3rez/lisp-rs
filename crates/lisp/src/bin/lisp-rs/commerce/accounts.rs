//! Sign-up, login and cookie sessions. Password hashing stays off the owner thread.
use super::{Ctx, Req, Resp, Result, clean, db, field, pages, random_token, same, sha256, slug_ok};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

// Behind a loopback proxy the remote address and forwarding headers are
// unsuitable as identity. Bound aggregate admissions independently of email.
#[derive(Default)]
pub(super) struct Admission(Mutex<VecDeque<Instant>>);

impl Admission {
    pub(super) fn admit(&self, now: Instant) -> bool {
        let Ok(mut recent) = self.0.lock() else { return false };
        while recent.front().is_some_and(|&start| now.saturating_duration_since(start).as_secs() >= 60) {
            recent.pop_front();
        }
        if recent.len() >= 60 {
            return false;
        }
        recent.push_back(now);
        true
    }
}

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

/// A valid hash to compare against for unknown accounts, so response time
/// does not reveal which emails are registered.
const DUMMY_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$6S9Vb8Bq3JbQOhNeTQK1d8b6h1u6l5BUN9hEMOtw0YQ";

// Reserve before dispatch. A cancellation consumes one attempt, while a
// successful login returns only its own place in the same window.
#[derive(Default)]
pub(super) struct Attempts(std::collections::HashMap<String, (u8, i64)>);

impl Attempts {
    fn reserve(&mut self, email: &str, now: i64) -> Option<i64> {
        self.0.retain(|_, (_, start)| now.saturating_sub(*start) < 900);
        if self.0.len() >= 10_000 && !self.0.contains_key(email) {
            return None;
        }
        let (count, window) = self.0.entry(email.into()).or_insert((0, now));
        if *count >= 8 {
            return None;
        }
        *count += 1;
        Some(*window)
    }

    fn success(&mut self, email: &str, window: i64) {
        if let Some((count, start)) = self.0.get_mut(email)
            && *start == window
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.0.remove(email);
            }
        }
    }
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
    let email = field(f, "email").trim().to_lowercase();
    let password = field(f, "password").to_owned();
    let slug = field(f, "slug").trim().to_lowercase();
    let name = clean(field(f, "name"), 60, false).unwrap_or_default();
    let error = if email.len() > 254
        || email.chars().any(char::is_whitespace)
        || !email.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.contains('.'))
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

    #[test]
    fn rotating_identities_cannot_bypass_aggregate_limit() {
        let limit = Admission::default();
        let at = Instant::now();
        for _ in 0..60 {
            assert!(limit.admit(at));
        }
        assert!(!limit.admit(at + std::time::Duration::from_secs(59)));
        assert!(limit.admit(at + std::time::Duration::from_secs(60)));
    }

    #[test]
    fn attempts_cannot_oversubscribe_or_reset_active_windows() {
        let mut a = Attempts::default();
        for _ in 0..8 {
            assert_eq!(a.reserve("active", 5), Some(5));
        }
        assert_eq!(a.reserve("active", 6), None);
        a.success("active", 5);
        assert_eq!(a.reserve("active", 6), Some(5));
        for n in 0..9999 {
            a.0.insert(n.to_string(), (1, 10));
        }
        assert_eq!(a.reserve("overflow", 11), None);
        assert_eq!(a.reserve("active", 11), None);
        assert_eq!(a.reserve("active", 905), Some(905));
        a.success("active", 5);
        assert_eq!(a.0["active"], (1, 905));
    }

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
