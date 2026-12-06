//! Dashboard accounts: users, setup links, two-step sign-in, sessions.
//!
//! - Users are created by an admin on the command line, which prints a one-time setup
//!   link (valid 1 hour) where the user chooses a password and pairs an authenticator
//!   app. Resetting a user clears both and prints a new link.
//! - Sign-in has two steps: the password gives a short-lived `password` session (5
//!   minutes) that can only submit a code; a valid code replaces it with a `full`
//!   session under a new token. Codes can't be reused.
//! - Every failure looks the same to the person signing in ("wrong login, password or
//!   code"); unknown logins take as long as wrong passwords.
//! - Sessions end after 12 hours without use and 7 days at most; disabling a user or
//!   resetting them ends all their sessions. Only hashes of tokens are stored.

use std::time::Duration;

use halite_auth::{password, token, totp};
use sqlx::PgPool;

use crate::ca::unix_now;

/// How long a setup link works.
pub const SETUP_LIFETIME: Duration = Duration::from_hours(1);
/// How long the code step may take after the password step.
pub const PASSWORD_STAGE_LIFETIME: Duration = Duration::from_mins(5);
/// A session unused this long ends.
pub const IDLE_LIFETIME: Duration = Duration::from_hours(12);
/// No session lasts longer than this.
pub const ABSOLUTE_LIFETIME: Duration = Duration::from_hours(7 * 24);
/// `last_seen_at` is written at most this often per session.
const TOUCH_EVERY: i64 = 60;
/// The message for every sign-in failure.
pub const SIGN_IN_FAILED: &str = "wrong login, password or code";

/// What a user may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// View status, history and logs.
    Viewer,
    /// Also deploy and roll back.
    Deployer,
    /// Also manage users, agents and projects.
    Admin,
}

impl Role {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Deployer => "deployer",
            Self::Admin => "admin",
        }
    }
}

impl std::str::FromStr for Role {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "viewer" => Ok(Self::Viewer),
            "deployer" => Ok(Self::Deployer),
            "admin" => Ok(Self::Admin),
            other => Err(format!("unknown role {other:?} (admin, deployer or viewer)")),
        }
    }
}

/// One user.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct UserRow {
    /// Database ID.
    pub id: i64,
    /// Login (same rule as agent logins: a-z 0-9 -, 1-39).
    pub login: String,
    /// admin, deployer or viewer.
    pub role: String,
    /// Whether this admin is the owner: the one who makes, demotes, disables and resets
    /// admins.
    pub owner: bool,
    /// Whether setup was completed.
    pub ready: bool,
    /// When they were disabled, if so.
    pub disabled_at: Option<i64>,
}

impl UserRow {
    /// The user's role.
    #[must_use]
    pub fn role(&self) -> Role {
        self.role.parse().unwrap_or(Role::Viewer)
    }
}

/// A signed-in (or half signed-in) session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The user.
    pub user: UserRow,
    /// `password` (waiting for the code) or `full`.
    pub stage: String,
    /// The CSRF token forms must send back.
    pub csrf: String,
    /// When it last passed a second-factor check (Unix seconds), if known.
    pub confirmed_at: Option<i64>,
}

/// How long a second-factor check counts for actions that need a recent one, such as
/// skipping a chain's gates (seconds).
pub const CONFIRM_FOR: i64 = 300;

impl Session {
    /// Whether it passed a second-factor check within [`CONFIRM_FOR`].
    #[must_use]
    pub fn recently_confirmed(&self) -> bool {
        let now = now();
        self.confirmed_at.is_some_and(|at| at <= now + 60 && now - at <= CONFIRM_FOR)
    }
}

/// Logins no account may have: they name the control plane's own actions in the job
/// history and the audit log (`auto-deploy`: a chain's first stage getting a new version;
/// `auto-promote`: a version moving on through a chain by itself).
pub const RESERVED_LOGINS: &[&str] = &["auto-deploy", "auto-promote"];

/// An account operation failed.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// The login is taken.
    #[error("a user named {0} already exists")]
    Exists(String),
    /// The login names one of the control plane's own actions.
    #[error("{0} is reserved for the control plane's own actions; choose another login")]
    Reserved(String),
    /// No such user.
    #[error("no user named {0}")]
    NotFound(String),
    /// The owner can't be demoted or disabled until someone else is the owner.
    #[error("{0} is the owner: make another admin the owner first")]
    Owner(String),
    /// Only an enabled admin can become the owner.
    #[error("only an enabled admin can become the owner, and {0} isn't one")]
    NotAdmin(String),
    /// The setup link doesn't work (unknown, used, expired, or the user is disabled).
    #[error("this setup link doesn't work any more; ask an admin for a new one")]
    BadSetup,
    /// The chosen password isn't acceptable.
    #[error("password: {0}")]
    Password(String),
    /// The confirmation code didn't match the new secret.
    #[error("the code doesn't match; check the authenticator app's time and try again")]
    BadCode,
    /// Sign-in failed (deliberately vague).
    #[error("{SIGN_IN_FAILED}")]
    SignIn,
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

fn secs(d: Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

/// `SELECT <UserRow columns> FROM users <rest>`, at compile time.
macro_rules! select_users {
    ($rest:literal) => {
        concat!(
            "SELECT id, login, role, is_owner AS owner, (password_hash IS NOT NULL AND totp_secret IS NOT NULL) AS ready, disabled_at FROM users ",
            $rest
        )
    };
}

/// Adds a user and returns their setup token.
///
/// # Errors
/// [`AccountError::Exists`].
pub async fn add(pool: &PgPool, login: &str, role: Role) -> Result<String, AccountError> {
    if RESERVED_LOGINS.contains(&login) {
        return Err(AccountError::Reserved(login.to_owned()));
    }
    // The first admin becomes the owner.
    let inserted = sqlx::query(
        "INSERT INTO users (login, role, created_at, is_owner) \
         VALUES ($1, $2, $3, $4 = 'admin' AND NOT EXISTS (SELECT 1 FROM users WHERE is_owner))",
    )
    .bind(login)
    .bind(role.as_str())
    .bind(now())
    .bind(role.as_str())
    .execute(pool)
    .await;
    match inserted {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(AccountError::Exists(login.to_owned()));
        }
        other => {
            other?;
        }
    }
    setup_link(pool, login).await
}

/// Clears a user's password and two-factor, ends their sessions, and returns a new
/// setup token (also re-enables them).
///
/// # Errors
/// [`AccountError::NotFound`].
pub async fn reset(pool: &PgPool, login: &str) -> Result<String, AccountError> {
    let user = find(pool, login).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE users SET password_hash = NULL, totp_secret = NULL, totp_last_step = NULL, disabled_at = NULL WHERE id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    tx.commit().await?;
    setup_link(pool, login).await
}

async fn setup_link(pool: &PgPool, login: &str) -> Result<String, AccountError> {
    let user = find(pool, login).await?;
    let secret = token::new_token("hs1_");
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM user_setups WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO user_setups (token_hash, user_id, created_at, expires_at) VALUES ($1, $2, $3, $4)",
    )
    .bind(token::hash(&secret))
    .bind(user.id)
    .bind(now())
    .bind(now() + secs(SETUP_LIFETIME))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(secret)
}

/// Disables a user and ends their sessions.
///
/// # Errors
/// [`AccountError::NotFound`].
pub async fn disable(pool: &PgPool, login: &str) -> Result<(), AccountError> {
    let user = find(pool, login).await?;
    if user.owner {
        return Err(AccountError::Owner(login.to_owned()));
    }
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE users SET disabled_at = coalesce(disabled_at, $1) WHERE id = $2")
        .bind(now())
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM user_setups WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// The user with this login.
///
/// # Errors
/// [`AccountError::NotFound`].
pub async fn find(pool: &PgPool, login: &str) -> Result<UserRow, AccountError> {
    sqlx::query_as::<_, UserRow>(select_users!("WHERE login = $1"))
        .bind(login)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AccountError::NotFound(login.to_owned()))
}

/// Whether a user with this login exists (used to decide what the audit log may record:
/// a typed login that matches no account might be a mistyped password).
///
/// # Errors
/// The database error.
pub async fn exists(pool: &PgPool, login: &str) -> Result<bool, sqlx::Error> {
    let row: Option<(i64,)> = sqlx::query_as("SELECT 1::bigint FROM users WHERE login = $1")
        .bind(login)
        .fetch_optional(pool)
        .await?;
    Ok(row.is_some())
}

/// Every user, by login.
///
/// # Errors
/// The database error.
pub async fn list(pool: &PgPool) -> Result<Vec<UserRow>, AccountError> {
    Ok(sqlx::query_as::<_, UserRow>(select_users!("ORDER BY login")).fetch_all(pool).await?)
}

/// The user a setup token belongs to, if it still works.
///
/// # Errors
/// [`AccountError::BadSetup`].
pub async fn setup_user(pool: &PgPool, setup_token: &str) -> Result<UserRow, AccountError> {
    let row: Option<(i64,)> = sqlx::query_as(
        "SELECT s.user_id FROM user_setups s JOIN users u ON u.id = s.user_id \
         WHERE s.token_hash = $1 AND s.used_at IS NULL AND s.expires_at > $2 AND u.disabled_at IS NULL",
    )
    .bind(token::hash(setup_token))
    .bind(now())
    .fetch_optional(pool)
    .await?;
    let Some((id,)) = row else { return Err(AccountError::BadSetup) };
    sqlx::query_as::<_, UserRow>(select_users!("WHERE id = $1"))
        .bind(id)
        .fetch_one(pool)
        .await
        .map_err(Into::into)
}

/// Completes setup: checks the token, the password rules and a code from the new
/// secret, then stores the password hash and secret and uses up the token.
///
/// # Errors
/// [`AccountError::BadSetup`], [`AccountError::Password`] or [`AccountError::BadCode`].
pub async fn complete_setup(
    pool: &PgPool,
    setup_token: &str,
    new_password: String,
    secret_b32: &str,
    code: &str,
) -> Result<UserRow, AccountError> {
    let user = setup_user(pool, setup_token).await?;
    if let Some(problem) = password::problem(&new_password) {
        return Err(AccountError::Password(problem));
    }
    let secret = totp::base32_decode(secret_b32).filter(|s| s.len() >= 16).ok_or(AccountError::BadCode)?;
    let step = totp::verify(&secret, code, unix_now(), None).ok_or(AccountError::BadCode)?;
    let hash = tokio::task::spawn_blocking(move || password::hash(&new_password))
        .await
        .map_err(|_| AccountError::SignIn)?;
    let mut tx = pool.begin().await?;
    let consumed =
        sqlx::query("UPDATE user_setups SET used_at = $1 WHERE token_hash = $2 AND used_at IS NULL")
            .bind(now())
            .bind(token::hash(setup_token))
            .execute(&mut *tx)
            .await?;
    if consumed.rows_affected() != 1 {
        return Err(AccountError::BadSetup);
    }
    sqlx::query("UPDATE users SET password_hash = $1, totp_secret = $2, totp_last_step = $3 WHERE id = $4")
        .bind(hash)
        .bind(totp::base32_encode(&secret))
        .bind(i64::try_from(step).unwrap_or(i64::MAX))
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    find(pool, &user.login).await
}

/// id, password hash, disabled at, TOTP secret.
type SignInRow = (i64, Option<String>, Option<i64>, Option<String>);

/// Where a sign-in comes from (stored with the session).
#[derive(Debug, Clone, Default)]
pub struct Origin {
    /// Client address.
    pub address: Option<String>,
    /// Browser user agent (cut to 200 characters).
    pub user_agent: Option<String>,
}

async fn new_session(
    pool: &PgPool,
    user_id: i64,
    stage: &str,
    origin: &Origin,
) -> Result<String, sqlx::Error> {
    let secret = token::new_token("hc1_");
    let lifetime = if stage == "full" { ABSOLUTE_LIFETIME } else { PASSWORD_STAGE_LIFETIME };
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, stage, csrf, created_at, last_seen_at, expires_at, address, user_agent, confirmed_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(token::hash(&secret))
    .bind(user_id)
    .bind(stage)
    .bind(token::hex(&token::random::<32>()))
    .bind(now())
    .bind(now())
    .bind(now() + secs(lifetime))
    .bind(&origin.address)
    .bind(origin.user_agent.as_deref().map(|u| u.chars().take(200).collect::<String>()))
    .bind(if stage == "full" { now() } else { 0 })
    .execute(pool)
    .await?;
    Ok(secret)
}

/// Records a second-factor check for a session, by its cookie value, at `at` (Unix seconds).
///
/// # Errors
/// The database error.
pub async fn set_confirmed(pool: &PgPool, secret: &str, at: i64) -> Result<(), sqlx::Error> {
    set_confirmed_by_hash(pool, &token::hash(secret), at).await
}

/// [`set_confirmed`] by the session's token hash.
///
/// # Errors
/// The database error.
pub async fn set_confirmed_by_hash(pool: &PgPool, hash: &str, at: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE sessions SET confirmed_at = $1 WHERE token_hash = $2 AND stage = 'full'")
        .bind(at)
        .bind(hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Checks a fresh authenticator code for a local account (marking it used) and records the
/// check for its session.
///
/// # Errors
/// [`AccountError::SignIn`] for a wrong, reused or missing code; database errors.
pub async fn confirm_with_code(
    pool: &PgPool,
    secret: &str,
    user_id: i64,
    code: &str,
) -> Result<(), AccountError> {
    use_code(pool, user_id, code).await?;
    set_confirmed(pool, secret, now()).await?;
    Ok(())
}

/// The account tied to a Halite ID subject, if any.
///
/// # Errors
/// The database error.
pub async fn by_subject(pool: &PgPool, subject: &str) -> Result<Option<i64>, sqlx::Error> {
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM users WHERE oidc_subject = $1 AND disabled_at IS NULL")
            .bind(subject)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(id,)| id))
}

/// The password step. Returns a `password`-stage session token on success.
///
/// # Errors
/// [`AccountError::SignIn`] for any failure (unknown, disabled, not set up, wrong password).
pub async fn sign_in_password(
    pool: &PgPool,
    login: &str,
    given: String,
    origin: &Origin,
) -> Result<String, AccountError> {
    let row: Option<SignInRow> =
        sqlx::query_as("SELECT id, password_hash, disabled_at, totp_secret FROM users WHERE login = $1")
            .bind(login)
            .fetch_optional(pool)
            .await?;
    let stored = row.as_ref().and_then(|(_, h, disabled, totp)| {
        (disabled.is_none() && totp.is_some()).then(|| h.clone()).flatten()
    });
    let ok = tokio::task::spawn_blocking(move || {
        if let Some(hash) = stored {
            password::verify(&given, &hash)
        } else {
            password::verify_nothing(&given);
            false
        }
    })
    .await
    .unwrap_or(false);
    match (ok, row) {
        (true, Some((id, ..))) => Ok(new_session(pool, id, "password", origin).await?),
        _ => Err(AccountError::SignIn),
    }
}

/// The code step: turns a `password` session into a `full` one under a new token.
///
/// # Errors
/// [`AccountError::SignIn`] for any failure (expired step, wrong or reused code).
pub async fn sign_in_code(
    pool: &PgPool,
    pending: &str,
    code: &str,
    origin: &Origin,
) -> Result<String, AccountError> {
    let row: Option<(i64, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT u.id, u.totp_secret, u.totp_last_step FROM sessions s JOIN users u ON u.id = s.user_id \
         WHERE s.token_hash = $1 AND s.stage = 'password' AND s.expires_at > $2 AND u.disabled_at IS NULL",
    )
    .bind(token::hash(pending))
    .bind(now())
    .fetch_optional(pool)
    .await?;
    let Some((user_id, Some(secret), last)) = row else { return Err(AccountError::SignIn) };
    let secret = totp::base32_decode(&secret).ok_or(AccountError::SignIn)?;
    let last = last.and_then(|l| u64::try_from(l).ok());
    let step = totp::verify(&secret, code, unix_now(), last).ok_or(AccountError::SignIn)?;
    let mut tx = pool.begin().await?;
    // Record the step only if it's newer: two submissions of one code can't both pass.
    let used = sqlx::query(
        "UPDATE users SET totp_last_step = $1 WHERE id = $2 AND (totp_last_step IS NULL OR totp_last_step < $3)",
    )
    .bind(i64::try_from(step).unwrap_or(i64::MAX))
    .bind(user_id)
    .bind(i64::try_from(step).unwrap_or(i64::MAX))
    .execute(&mut *tx)
    .await?;
    if used.rows_affected() != 1 {
        return Err(AccountError::SignIn);
    }
    sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
        .bind(token::hash(pending))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(new_session(pool, user_id, "full", origin).await?)
}

/// Why a verified Halite ID sign-in can't become a session here.
#[derive(Debug, thiserror::Error)]
pub enum SsoRefusal {
    /// The account is disabled in Halite Deploy.
    #[error("this account is disabled in Halite Deploy")]
    Disabled,
    /// Halite ID didn't send a usable login (the `profile` scope's `preferred_username`).
    #[error("Halite ID didn't send a usable login name")]
    NoLogin,
    /// The login belongs to an account already tied to another Halite ID identity.
    #[error("the account {0} is tied to a different Halite ID identity")]
    Conflict(String),
    /// A database error.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// How a Halite ID sign-in found its account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsoAccount {
    /// Already tied to this Halite ID identity.
    Known,
    /// An existing account with the same login, now tied to this identity.
    Linked,
    /// A new account, created by this sign-in.
    Created,
}

/// Halite Deploy's login rule (a-z 0-9 -, 1–39 characters).
fn usable_login(login: &str) -> bool {
    (1..=39).contains(&login.len())
        && !RESERVED_LOGINS.contains(&login)
        && login.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Signs in someone Halite ID verified: finds their account by Halite ID subject, or
/// links the account with their login the first time (it's then bound to the subject,
/// so another identity can't take it), or creates one. Their role follows Halite ID,
/// except for the configured local admin, whose role Halite ID never changes. Returns
/// a full session token, the account's login, and how the account was found.
///
/// # Errors
/// [`SsoRefusal`] for a disabled account, a missing login, or a login tied to another
/// identity.
pub async fn sign_in_sso(
    pool: &PgPool,
    subject: &str,
    login: Option<&str>,
    role: Role,
    local_admin: &str,
    origin: &Origin,
) -> Result<(String, String, SsoAccount), SsoRefusal> {
    let (id, login, how) = link_sso(pool, subject, login, role, local_admin).await?;
    Ok((new_session(pool, id, "full", origin).await?, login, how))
}

/// The account of someone Halite ID verified, found, linked or created as for
/// [`sign_in_sso`], without a session (for the API): its ID, login and how it was found.
///
/// # Errors
/// As [`sign_in_sso`].
pub async fn link_sso(
    pool: &PgPool,
    subject: &str,
    login: Option<&str>,
    role: Role,
    local_admin: &str,
) -> Result<(i64, String, SsoAccount), SsoRefusal> {
    let mut tx = pool.begin().await?;
    let by_subject: Option<(i64, String, Option<i64>)> =
        sqlx::query_as("SELECT id, login, disabled_at FROM users WHERE oidc_subject = $1")
            .bind(subject)
            .fetch_optional(&mut *tx)
            .await?;
    let (id, login, how) = if let Some((id, login, disabled)) = by_subject {
        if disabled.is_some() {
            return Err(SsoRefusal::Disabled);
        }
        (id, login, SsoAccount::Known)
    } else {
        let login = login.map(str::to_lowercase).filter(|l| usable_login(l)).ok_or(SsoRefusal::NoLogin)?;
        let by_login: Option<(i64, Option<String>, Option<i64>)> =
            sqlx::query_as("SELECT id, oidc_subject, disabled_at FROM users WHERE login = $1")
                .bind(&login)
                .fetch_optional(&mut *tx)
                .await?;
        match by_login {
            Some((_, Some(_), _)) => return Err(SsoRefusal::Conflict(login)),
            Some((_, None, Some(_))) => return Err(SsoRefusal::Disabled),
            Some((id, None, None)) => {
                sqlx::query("UPDATE users SET oidc_subject = $1 WHERE id = $2")
                    .bind(subject)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                (id, login, SsoAccount::Linked)
            }
            None => {
                let (id,): (i64,) = sqlx::query_as(
                    "INSERT INTO users (login, role, created_at, oidc_subject) VALUES ($1, $2, $3, $4) RETURNING id",
                )
                .bind(&login)
                .bind(role.as_str())
                .bind(now())
                .bind(subject)
                .fetch_one(&mut *tx)
                .await?;
                (id, login, SsoAccount::Created)
            }
        }
    };
    // Halite ID never changes the local admin's or the owner's role.
    // Only when it changed: the API calls this on every request.
    sqlx::query("UPDATE users SET role = $1 WHERE id = $2 AND login != $3 AND NOT is_owner AND role != $1")
        .bind(role.as_str())
        .bind(id)
        .bind(local_admin)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((id, login, how))
}

/// Whether an account signs in through Halite ID (it's tied to a Halite ID identity).
///
/// # Errors
/// The database error.
pub async fn uses_halite_id(pool: &PgPool, user_id: i64) -> Result<bool, sqlx::Error> {
    let row: Option<(Option<String>,)> = sqlx::query_as("SELECT oidc_subject FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.is_some_and(|(s,)| s.is_some()))
}

/// The session for a cookie value, if it's valid (not expired, idle or of a disabled
/// user). Refreshes its last use at most once a minute.
///
/// # Errors
/// The database error.
pub async fn session(pool: &PgPool, secret: &str) -> Result<Option<Session>, sqlx::Error> {
    let hash = token::hash(secret);
    let row: Option<(i64, String, String, i64, i64)> = sqlx::query_as(
        "SELECT s.user_id, s.stage, s.csrf, s.last_seen_at, s.confirmed_at FROM sessions s JOIN users u ON u.id = s.user_id \
         WHERE s.token_hash = $1 AND s.expires_at > $2 AND s.last_seen_at > $3 AND u.disabled_at IS NULL",
    )
    .bind(&hash)
    .bind(now())
    .bind(now() - secs(IDLE_LIFETIME))
    .fetch_optional(pool)
    .await?;
    let Some((user_id, stage, csrf, last_seen, confirmed_at)) = row else { return Ok(None) };
    if now() - last_seen >= TOUCH_EVERY {
        sqlx::query("UPDATE sessions SET last_seen_at = $1 WHERE token_hash = $2")
            .bind(now())
            .bind(&hash)
            .execute(pool)
            .await?;
    }
    let user =
        sqlx::query_as::<_, UserRow>(select_users!("WHERE id = $1")).bind(user_id).fetch_one(pool).await?;
    Ok(Some(Session { user, stage, csrf, confirmed_at: (confirmed_at > 0).then_some(confirmed_at) }))
}

/// Ends a session.
///
/// # Errors
/// The database error.
pub async fn sign_out(pool: &PgPool, secret: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = $1").bind(token::hash(secret)).execute(pool).await?;
    Ok(())
}

/// Changes a user's role.
///
/// # Errors
/// [`AccountError::NotFound`].
pub async fn set_role(pool: &PgPool, login: &str, role: Role) -> Result<(), AccountError> {
    if role != Role::Admin && find(pool, login).await?.owner {
        return Err(AccountError::Owner(login.to_owned()));
    }
    let r = sqlx::query("UPDATE users SET role = $1 WHERE login = $2")
        .bind(role.as_str())
        .bind(login)
        .execute(pool)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AccountError::NotFound(login.to_owned()));
    }
    Ok(())
}

/// Makes an enabled admin the owner (the previous owner stays an admin).
///
/// # Errors
/// [`AccountError::NotFound`] or [`AccountError::NotAdmin`].
pub async fn transfer_ownership(pool: &PgPool, login: &str) -> Result<(), AccountError> {
    let user = find(pool, login).await?;
    if user.role() != Role::Admin || user.disabled_at.is_some() {
        return Err(AccountError::NotAdmin(login.to_owned()));
    }
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE users SET is_owner = false WHERE is_owner").execute(&mut *tx).await?;
    sqlx::query("UPDATE users SET is_owner = true WHERE id = $1").bind(user.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// How many enabled admins exist (the last one can't be demoted or disabled).
///
/// # Errors
/// The database error.
pub async fn active_admins(pool: &PgPool) -> Result<i64, sqlx::Error> {
    let (n,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL")
            .fetch_one(pool)
            .await?;
    Ok(n)
}

/// Checks a user's current password and a fresh code (marking the code used), for
/// changes to the account itself.
async fn reauthenticate(pool: &PgPool, user_id: i64, given: String, code: &str) -> Result<(), AccountError> {
    let row: Option<(Option<String>,)> =
        sqlx::query_as("SELECT password_hash FROM users WHERE id = $1 AND disabled_at IS NULL")
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    let Some((Some(hash),)) = row else { return Err(AccountError::SignIn) };
    let ok = tokio::task::spawn_blocking(move || password::verify(&given, &hash)).await.unwrap_or(false);
    if !ok {
        return Err(AccountError::SignIn);
    }
    use_code(pool, user_id, code).await
}

/// Checks a fresh authenticator code for an account and marks it used, so it can't pass
/// twice.
async fn use_code(pool: &PgPool, user_id: i64, code: &str) -> Result<(), AccountError> {
    let row: Option<(Option<String>, Option<i64>)> =
        sqlx::query_as("SELECT totp_secret, totp_last_step FROM users WHERE id = $1 AND disabled_at IS NULL")
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    let Some((Some(secret), last)) = row else { return Err(AccountError::SignIn) };
    let secret = totp::base32_decode(&secret).ok_or(AccountError::SignIn)?;
    let step = totp::verify(&secret, code, unix_now(), last.and_then(|l| u64::try_from(l).ok()))
        .ok_or(AccountError::SignIn)?;
    let step = i64::try_from(step).unwrap_or(i64::MAX);
    let used = sqlx::query(
        "UPDATE users SET totp_last_step = $1 WHERE id = $2 AND (totp_last_step IS NULL OR totp_last_step < $3)",
    )
    .bind(step)
    .bind(user_id)
    .bind(step)
    .execute(pool)
    .await?;
    if used.rows_affected() == 1 { Ok(()) } else { Err(AccountError::SignIn) }
}

/// Changes a user's password after checking the current one and a code, and ends their
/// other sessions (`keep` is the current session's cookie value).
///
/// # Errors
/// [`AccountError::SignIn`] (wrong password or code) or [`AccountError::Password`].
pub async fn change_password(
    pool: &PgPool,
    user_id: i64,
    current: String,
    code: &str,
    new_password: String,
    keep: &str,
) -> Result<(), AccountError> {
    if let Some(problem) = password::problem(&new_password) {
        return Err(AccountError::Password(problem));
    }
    reauthenticate(pool, user_id, current, code).await?;
    let hash = tokio::task::spawn_blocking(move || password::hash(&new_password))
        .await
        .map_err(|_| AccountError::SignIn)?;
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
        .bind(hash)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_hash != $2")
        .bind(user_id)
        .bind(token::hash(keep))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Replaces a user's authenticator: checks the password and a code from the current
/// authenticator, then a code from the new secret; ends their other sessions.
///
/// # Errors
/// [`AccountError::SignIn`] (wrong password or current code) or
/// [`AccountError::BadCode`] (the new code doesn't match the new secret).
pub async fn replace_totp(
    pool: &PgPool,
    user_id: i64,
    current: String,
    code: &str,
    new_secret_b32: &str,
    new_code: &str,
    keep: &str,
) -> Result<(), AccountError> {
    let secret =
        totp::base32_decode(new_secret_b32).filter(|s| s.len() >= 16).ok_or(AccountError::BadCode)?;
    let new_step = totp::verify(&secret, new_code, unix_now(), None).ok_or(AccountError::BadCode)?;
    reauthenticate(pool, user_id, current, code).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE users SET totp_secret = $1, totp_last_step = $2 WHERE id = $3")
        .bind(totp::base32_encode(&secret))
        .bind(i64::try_from(new_step).unwrap_or(i64::MAX))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_hash != $2")
        .bind(user_id)
        .bind(token::hash(keep))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// One of a user's signed-in sessions.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionInfo {
    /// Row ID (to end it).
    pub id: i64,
    /// When it signed in.
    pub created_at: i64,
    /// Last request.
    pub last_seen_at: i64,
    /// Client address at sign-in.
    pub address: Option<String>,
    /// Browser at sign-in.
    pub user_agent: Option<String>,
    /// Whether it's the session asking.
    pub current: bool,
}

/// A user's full sessions, most recently used first.
///
/// # Errors
/// The database error.
pub async fn user_sessions(
    pool: &PgPool,
    user_id: i64,
    current: &str,
) -> Result<Vec<SessionInfo>, sqlx::Error> {
    sqlx::query_as::<_, SessionInfo>(
        "SELECT id, created_at, last_seen_at, address, user_agent, token_hash = $1 AS current FROM sessions \
         WHERE user_id = $2 AND stage = 'full' AND expires_at > $3 AND last_seen_at > $4 ORDER BY last_seen_at DESC",
    )
    .bind(token::hash(current))
    .bind(user_id)
    .bind(now())
    .bind(now() - secs(IDLE_LIFETIME))
    .fetch_all(pool)
    .await
}

/// Ends one of a user's sessions (not the current one); true if it existed.
///
/// # Errors
/// The database error.
pub async fn end_session(
    pool: &PgPool,
    user_id: i64,
    session_id: i64,
    current: &str,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query("DELETE FROM sessions WHERE id = $1 AND user_id = $2 AND token_hash != $3")
        .bind(session_id)
        .bind(user_id)
        .bind(token::hash(current))
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Ends all of a user's sessions but the current one; returns how many.
///
/// # Errors
/// The database error.
pub async fn end_other_sessions(pool: &PgPool, user_id: i64, current: &str) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_hash != $2")
        .bind(user_id)
        .bind(token::hash(current))
        .execute(pool)
        .await?;
    Ok(r.rows_affected())
}

/// Deletes expired sessions and setup links (run now and then).
///
/// # Errors
/// The database error.
pub async fn prune(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sessions WHERE expires_at <= $1 OR last_seen_at <= $2")
        .bind(now())
        .bind(now() - secs(IDLE_LIFETIME))
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM user_setups WHERE expires_at <= $1 AND used_at IS NULL")
        .bind(now())
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    async fn pool() -> (tempfile::TempDir, PgPool) {
        let dir = tempfile::tempdir().unwrap();
        let pool =
            db::open(&dir.path().join("data"), &halite_db::testing::database_url().await).await.unwrap();
        (dir, pool)
    }

    /// The current time, never in the last few seconds of a TOTP step, so a code for an
    /// earlier step (offset -1) can't age out between computing and checking it.
    fn settled_now() -> u64 {
        loop {
            let now = unix_now();
            if now % totp::STEP < totp::STEP - 5 {
                return now;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    #[tokio::test]
    async fn halite_id_never_changes_the_owners_role() {
        let (_d, pool) = pool().await;
        add(&pool, "boss", Role::Admin).await.unwrap();
        assert!(find(&pool, "boss").await.unwrap().owner, "the first admin is the owner");
        // Not the configured local admin, but the owner: Halite ID's viewer role doesn't apply.
        sign_in_sso(&pool, "sub-boss", Some("boss"), Role::Viewer, "someone-else", &Origin::default())
            .await
            .unwrap();
        assert_eq!(find(&pool, "boss").await.unwrap().role, "admin");
    }

    #[tokio::test]
    async fn halite_id_sign_ins_find_link_or_create_accounts() {
        let (_d, pool) = pool().await;
        let o = Origin::default();
        // A new person: an account is created with Halite ID's role.
        let (token, login, how) =
            sign_in_sso(&pool, "7", Some("Mario-F"), Role::Deployer, "ensui", &o).await.unwrap();
        assert_eq!((login.as_str(), how), ("mario-f", SsoAccount::Created));
        let s = session(&pool, &token).await.unwrap().unwrap();
        assert_eq!((s.stage.as_str(), s.user.role.as_str()), ("full", "deployer"));
        assert!(uses_halite_id(&pool, s.user.id).await.unwrap());
        // Next time by subject, even if the login changed at Halite ID; the role follows.
        let (_, login, how) =
            sign_in_sso(&pool, "7", Some("renamed"), Role::Viewer, "ensui", &o).await.unwrap();
        assert_eq!((login.as_str(), how), ("mario-f", SsoAccount::Known));
        assert_eq!(find(&pool, "mario-f").await.unwrap().role, "viewer");

        // The local admin links by login, keeps its role and its own sign-in.
        add(&pool, "ensui", Role::Admin).await.unwrap();
        let (_, _, how) = sign_in_sso(&pool, "1", Some("ensui"), Role::Viewer, "ensui", &o).await.unwrap();
        assert_eq!(how, SsoAccount::Linked);
        assert_eq!(
            find(&pool, "ensui").await.unwrap().role,
            "admin",
            "Halite ID never changes the local admin's role"
        );
        // Another identity can't take a linked login.
        let other = sign_in_sso(&pool, "99", Some("ensui"), Role::Admin, "ensui", &o).await;
        assert!(matches!(other, Err(SsoRefusal::Conflict(_))));
        assert!(matches!(
            sign_in_sso(&pool, "100", None, Role::Viewer, "ensui", &o).await,
            Err(SsoRefusal::NoLogin)
        ));
        assert!(matches!(
            sign_in_sso(&pool, "101", Some("bad login!"), Role::Viewer, "ensui", &o).await,
            Err(SsoRefusal::NoLogin)
        ));
        disable(&pool, "mario-f").await.unwrap();
        assert!(matches!(
            sign_in_sso(&pool, "7", Some("mario-f"), Role::Viewer, "ensui", &o).await,
            Err(SsoRefusal::Disabled)
        ));
    }

    fn code_for(secret_b32: &str, offset_steps: i64) -> String {
        let secret = totp::base32_decode(secret_b32).unwrap();
        let step = u64::try_from(i64::try_from(settled_now() / totp::STEP).unwrap() + offset_steps).unwrap();
        format!("{:06}", totp::code_at(&secret, step))
    }

    /// Adds a user and completes setup; returns the TOTP secret.
    async fn ready_user(pool: &PgPool, login: &str, role: Role) -> String {
        let link = add(pool, login, role).await.unwrap();
        let secret = totp::base32_encode(&totp::new_secret());
        complete_setup(pool, &link, "a long enough passphrase".into(), &secret, &code_for(&secret, -1))
            .await
            .unwrap();
        secret
    }

    #[tokio::test]
    async fn setup_then_two_step_sign_in_then_session() {
        let (_d, pool) = pool().await;
        let secret = ready_user(&pool, "mario-f", Role::Admin).await;
        let user = find(&pool, "mario-f").await.unwrap();
        assert!(user.ready);
        assert_eq!(user.role(), Role::Admin);

        let origin = Origin { address: Some("203.0.113.9".into()), user_agent: Some("test".into()) };
        let pending =
            sign_in_password(&pool, "mario-f", "a long enough passphrase".into(), &origin).await.unwrap();
        let half = session(&pool, &pending).await.unwrap().unwrap();
        assert_eq!(half.stage, "password");
        let full = sign_in_code(&pool, &pending, &code_for(&secret, 0), &origin).await.unwrap();
        assert!(session(&pool, &pending).await.unwrap().is_none(), "the password-stage token is gone");
        let s = session(&pool, &full).await.unwrap().unwrap();
        assert_eq!((s.stage.as_str(), s.user.login.as_str(), s.csrf.len()), ("full", "mario-f", 64));
        sign_out(&pool, &full).await.unwrap();
        assert!(session(&pool, &full).await.unwrap().is_none());
    }

    /// The code for an absolute step.
    fn code_at_step(secret_b32: &str, step: u64) -> String {
        format!("{:06}", totp::code_at(&totp::base32_decode(secret_b32).unwrap(), step))
    }

    #[tokio::test]
    async fn every_sign_in_failure_looks_the_same() {
        let (_d, pool) = pool().await;
        // Steps are fixed once, so a 30-second boundary passing mid-test can't change them.
        let base = settled_now() / totp::STEP;
        let link = add(&pool, "mario-f", Role::Viewer).await.unwrap();
        let secret = totp::base32_encode(&totp::new_secret());
        complete_setup(
            &pool,
            &link,
            "a long enough passphrase".into(),
            &secret,
            &code_at_step(&secret, base - 1),
        )
        .await
        .unwrap();
        let o = Origin::default();
        for (login, pw) in [("mario-f", "wrong password!!"), ("nobody", "a long enough passphrase")] {
            let err = sign_in_password(&pool, login, pw.into(), &o).await.unwrap_err();
            assert_eq!(err.to_string(), SIGN_IN_FAILED);
        }
        add(&pool, "not-set-up", Role::Viewer).await.unwrap();
        assert!(matches!(
            sign_in_password(&pool, "not-set-up", "anything at all".into(), &o).await,
            Err(AccountError::SignIn)
        ));

        let pending =
            sign_in_password(&pool, "mario-f", "a long enough passphrase".into(), &o).await.unwrap();
        assert!(matches!(sign_in_code(&pool, &pending, "000000", &o).await, Err(AccountError::SignIn)));
        // The code used at setup can't be used again; the next step's can, once.
        assert!(matches!(
            sign_in_code(&pool, &pending, &code_at_step(&secret, base - 1), &o).await,
            Err(AccountError::SignIn)
        ));
        // The step current now, not `base`: under load the hashing above can take longer
        // than a step, and any current step is still newer than the one setup used.
        let fresh = code_at_step(&secret, settled_now() / totp::STEP);
        sign_in_code(&pool, &pending, &fresh, &o).await.unwrap();
        let again = sign_in_password(&pool, "mario-f", "a long enough passphrase".into(), &o).await.unwrap();
        assert!(
            matches!(sign_in_code(&pool, &again, &fresh, &o).await, Err(AccountError::SignIn)),
            "no replay"
        );
    }

    #[tokio::test]
    async fn setup_links_are_single_use_and_checked() {
        let (_d, pool) = pool().await;
        let link = add(&pool, "new-person", Role::Deployer).await.unwrap();
        assert!(matches!(add(&pool, "new-person", Role::Viewer).await, Err(AccountError::Exists(_))));
        let secret = totp::base32_encode(&totp::new_secret());
        let code = code_for(&secret, 0);
        assert!(matches!(
            complete_setup(&pool, &link, "short".into(), &secret, &code).await,
            Err(AccountError::Password(_))
        ));
        assert!(matches!(
            complete_setup(&pool, &link, "a long enough passphrase".into(), &secret, "123456").await,
            Err(AccountError::BadCode)
        ));
        complete_setup(&pool, &link, "a long enough passphrase".into(), &secret, &code).await.unwrap();
        assert!(matches!(
            complete_setup(&pool, &link, "another long passphrase".into(), &secret, &code).await,
            Err(AccountError::BadSetup)
        ));
        let expired = reset(&pool, "new-person").await.unwrap();
        sqlx::query("UPDATE user_setups SET expires_at = 0").execute(&pool).await.unwrap();
        assert!(matches!(setup_user(&pool, &expired).await, Err(AccountError::BadSetup)));
    }

    #[tokio::test]
    async fn disabling_or_resetting_ends_sessions_and_idle_sessions_expire() {
        let (_d, pool) = pool().await;
        // A deployer: the first admin would be the owner, who can't be disabled.
        let secret = ready_user(&pool, "mario-f", Role::Deployer).await;
        let o = Origin::default();
        let sign_in = || async {
            let p = sign_in_password(&pool, "mario-f", "a long enough passphrase".into(), &o).await.unwrap();
            // A fresh step each time is needed (codes are single-use): fake the last step back.
            sqlx::query("UPDATE users SET totp_last_step = 0").execute(&pool).await.unwrap();
            sign_in_code(&pool, &p, &code_for(&secret, 0), &o).await.unwrap()
        };
        let s = sign_in().await;
        disable(&pool, "mario-f").await.unwrap();
        assert!(session(&pool, &s).await.unwrap().is_none());
        assert!(matches!(
            sign_in_password(&pool, "mario-f", "a long enough passphrase".into(), &o).await,
            Err(AccountError::SignIn)
        ));
        let link = reset(&pool, "mario-f").await.unwrap();
        assert!(!find(&pool, "mario-f").await.unwrap().ready);
        complete_setup(&pool, &link, "a long enough passphrase".into(), &secret, &code_for(&secret, 1))
            .await
            .unwrap();
        let s = sign_in().await;
        sqlx::query("UPDATE sessions SET last_seen_at = 0").execute(&pool).await.unwrap();
        assert!(session(&pool, &s).await.unwrap().is_none(), "idle too long");
        prune(&pool).await.unwrap();
        let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM sessions").fetch_one(&pool).await.unwrap();
        assert_eq!(n, 0);
    }
}
