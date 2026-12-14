pub(crate) mod frontend;
mod oauth_config;

pub use oauth_config::Config;
pub(crate) use oauth_config::{OAuthForm, OAuthView};

use std::{ffi::OsString, process::Stdio, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

use crate::{
    access::{digest, random_secret},
    api::ApiError,
    db::Db,
    policy, settings,
};

const SESSION: &str = "sb_session";
const SESSION_SECONDS: u64 = 7 * 86400;
const ATTEMPT_SECONDS: u64 = 600;
const MAX_DISPLAY_NAME: usize = 80;

#[derive(Clone)]
struct PublicUrl {
    base: String,
    origin: String,
    path: String,
    secure: bool,
}

impl PublicUrl {
    fn parse(base: &str) -> Result<Self, ApiError> {
        let invalid = || {
            ApiError(
                StatusCode::BAD_REQUEST,
                "public URL must be HTTPS with an optional path prefix, or loopback HTTP",
            )
        };
        if base.len() > 2048 || base.contains('#') {
            return Err(invalid());
        }
        let uri: Uri = base.parse().map_err(|_| invalid())?;
        let scheme = uri.scheme_str().ok_or_else(invalid)?;
        let authority = uri.authority().ok_or_else(invalid)?;
        let secure = scheme == "https";
        let host = authority.host().to_ascii_lowercase();
        let local = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
        if !(secure || scheme == "http" && local)
            || authority.as_str().contains('@')
            || uri.query().is_some()
            || !uri
                .path()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-_".contains(&b))
        {
            return Err(invalid());
        }
        let default_port = if secure { 443 } else { 80 };
        let origin = match authority.port_u16() {
            Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
            _ => format!("{scheme}://{host}"),
        };
        let prefix = uri.path().trim_end_matches('/');
        if prefix.contains("//") {
            return Err(invalid());
        }
        Ok(Self {
            base: format!("{origin}{prefix}"),
            origin,
            path: format!("{prefix}/"),
            secure,
        })
    }

    fn cookie(&self, name: &str, value: &str, age: u64) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        HeaderValue::from_str(&format!(
            "{name}={value}; Path={}; HttpOnly; SameSite=Lax; Max-Age={age}{secure}",
            self.path
        ))
        .expect("validated cookie attributes")
    }

    fn guard_origin(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        if headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(self.origin.as_str()) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "web request origin does not match",
            ));
        }
        Ok(())
    }

    fn account_path(&self) -> String {
        format!("{}account", self.path)
    }

    fn callback(&self, provider: &str) -> String {
        format!("{}/account/callback/{provider}", self.base)
    }
}

#[derive(Clone)]
struct Web {
    db: Db,
    config: Config,
    policy: policy::Engine,
    inference_enabled: bool,
}

pub fn router(db: Db, config: Config, policy: policy::Engine, inference_enabled: bool) -> Router {
    Router::new()
        .route("/account/session", get(session))
        .route("/account/logout", post(logout))
        .route("/account/profile", post(update_profile))
        .route("/account/queue-privacy", post(queue_privacy))
        .route("/account/credentials", post(create))
        .route("/account/credentials/{id}/rotate", post(rotate))
        .route("/account/credentials/{id}/revoke", post(revoke))
        .route("/account/login/{provider}", get(login))
        .route("/account/callback/{provider}", get(callback))
        .layer(axum::middleware::from_fn(no_store))
        .with_state(Web {
            db,
            config,
            policy,
            inference_enabled,
        })
}

pub(crate) async fn no_store(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'",
    ));
    response
}

async fn login(State(web): State<Web>, Path(provider): Path<String>) -> Result<Response, ApiError> {
    let oauth = web.config.snapshot();
    let (base, client) = oauth.provider(&provider)?;
    let state = random_secret();
    let browser_cookie = login_cookie(&state);
    let browser = random_secret();
    let verifier = random_secret();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let callback = base.callback(&provider);
    let (target, scope) = if provider == "github" {
        ("https://github.com/login/oauth/authorize", "read:user")
    } else {
        (
            "https://accounts.google.com/o/oauth2/v2/auth",
            "openid profile",
        )
    };
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("client_id", client.client_id.as_str()),
            ("redirect_uri", &callback),
            ("response_type", "code"),
            ("scope", scope),
            ("prompt", "select_account"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
        .finish();
    let browser_digest = digest(&browser);
    web.db
        .write(move |db| {
            db.execute(
                "DELETE FROM oauth_attempts WHERE expires_at <= unixepoch()",
                [],
            )?;
            let outstanding: i64 =
                db.query_row("SELECT count(*) FROM oauth_attempts", [], |row| row.get(0))?;
            if outstanding >= 1024 {
                return Err(ApiError(
                    StatusCode::TOO_MANY_REQUESTS,
                    "login queue is full",
                ));
            }
            db.execute(
            "INSERT INTO oauth_attempts (digest, browser_digest, provider, verifier, expires_at)
             VALUES (?1, ?2, ?3, ?4, unixepoch() + ?5)",
            params![digest(&state), browser_digest, provider, verifier, ATTEMPT_SECONDS],
        )?;
            Ok(())
        })
        .await?;
    Ok((
        [(
            header::SET_COOKIE,
            base.cookie(&browser_cookie, &browser, ATTEMPT_SECONDS),
        )],
        Redirect::to(&format!("{target}?{query}")),
    )
        .into_response())
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
struct Exchange<'a> {
    provider: &'a str,
    client_id: &'a str,
    client_secret: &'a str,
    code: &'a str,
    code_verifier: &'a str,
    redirect_uri: &'a str,
}

#[derive(Deserialize)]
struct Identity {
    subject: String,
    name: String,
}

async fn callback(
    State(web): State<Web>,
    Path(provider): Path<String>,
    Query(query): Query<Callback>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let oauth = web.config.snapshot();
    let (base, client) = oauth.provider(&provider)?;
    if !is_secret(&query.state) {
        return Err(invalid_login());
    }
    let browser_cookie = login_cookie(&query.state);
    let browser = cookie(&headers, &browser_cookie).ok_or(invalid_login())?;
    let old_session = cookie(&headers, SESSION).map(digest);
    let code = query
        .code
        .as_deref()
        .filter(|code| !code.is_empty() && code.len() <= 2048);
    if code.is_none() && query.error.is_none() {
        return Err(invalid_login());
    }
    let state = digest(&query.state);
    let browser = digest(browser);
    let expected_provider = provider.clone();
    let verifier = web
        .db
        .write(move |db| {
            db.query_row(
            "DELETE FROM oauth_attempts WHERE digest = ?1 AND browser_digest = ?2 AND provider = ?3
             AND expires_at > unixepoch() RETURNING verifier",
            params![state, browser, expected_provider], |row| row.get::<_, String>(0),
        ).optional()?.ok_or(invalid_login())
        })
        .await?;
    let Some(code) = code.filter(|_| query.error.is_none()) else {
        return Ok(login_outcome(base, &browser_cookie, "denied"));
    };
    let callback = base.callback(&provider);
    let identity = match exchange(
        &web.config.python,
        Exchange {
            provider: &provider,
            client_id: &client.client_id,
            client_secret: &client.client_secret,
            code,
            code_verifier: &verifier,
            redirect_uri: &callback,
        },
    )
    .await
    {
        Ok(identity) => identity,
        Err(error) if error.0 == StatusCode::BAD_GATEWAY => {
            return Ok(login_outcome(base, &browser_cookie, "provider"));
        }
        Err(error) => return Err(error),
    };
    let secret = random_secret();
    let session_digest = digest(&secret);
    web.db.write(move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx.query_row(
            "SELECT i.user_id, u.blocked FROM oauth_identities i JOIN users u ON u.id = i.user_id WHERE i.provider = ?1 AND i.subject = ?2",
            params![provider, identity.subject], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
        ).optional()?;
        let user_id = match existing {
            Some((0, _)) | Some((_, true)) => return Err(ApiError(StatusCode::FORBIDDEN, "account is blocked")),
            Some((user_id, false)) => user_id,
            None => {
                let name: String = identity.name.chars().filter(|ch| !ch.is_control()).take(MAX_DISPLAY_NAME).collect();
                tx.execute("INSERT INTO users (display_name) VALUES (?1)", [name])?;
                let user_id = tx.last_insert_rowid();
                tx.execute("INSERT INTO oauth_identities VALUES (?1, ?2, ?3)", params![provider, identity.subject, user_id])?;
                user_id
            }
        };
        tx.execute("DELETE FROM web_sessions WHERE expires_at <= unixepoch() OR digest = ?1", [old_session])?;
        tx.execute("INSERT INTO web_sessions VALUES (?1, ?2, unixepoch() + ?3)", params![session_digest, user_id, SESSION_SECONDS])?;
        tx.commit()?;
        Ok(())
    }).await?;
    let mut response = Redirect::to(&base.account_path()).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        base.cookie(SESSION, &secret, SESSION_SECONDS),
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, base.cookie(&browser_cookie, "", 0));
    Ok(response)
}

fn login_outcome(base: &PublicUrl, browser_cookie: &str, status: &str) -> Response {
    (
        [(header::SET_COOKIE, base.cookie(browser_cookie, "", 0))],
        Redirect::to(&format!("{}?login={status}", base.account_path())),
    )
        .into_response()
}

fn login_cookie(state: &str) -> String {
    format!("sb_oauth_{}", &state[..16])
}

async fn exchange(python: &OsString, request: Exchange<'_>) -> Result<Identity, ApiError> {
    let input = serde_json::to_vec(&request).map_err(ApiError::internal)?;
    let mut command = Command::new(python);
    command
        .args(["-c", include_str!("web/oauth_exchange.py")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in settings::SECRET_ENV {
        command.env_remove(key);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn().map_err(ApiError::internal)?;
    let output = timeout(Duration::from_secs(22), async {
        let mut stdin = child.stdin.take().expect("piped OAuth input");
        stdin.write_all(&input).await?;
        drop(stdin);
        child.wait_with_output().await
    })
    .await
    .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "OAuth provider timed out"))?
    .map_err(ApiError::internal)?;
    if !output.status.success() {
        return Err(ApiError(StatusCode::BAD_GATEWAY, "OAuth exchange failed"));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "OAuth provider rejected login"))
}

pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(key, value)| (key == name && is_secret(value)).then_some(value))
}

fn is_secret(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn invalid_login() -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, "login has expired or is invalid")
}

#[derive(Serialize)]
struct SessionView {
    inference_enabled: bool,
    github: bool,
    google: bool,
    public_base: Option<String>,
    account: Option<Account>,
}

#[derive(Serialize)]
struct Account {
    id: i64,
    name: String,
    show_queue_user_id: bool,
    ai_quota: AiQuotaView,
    credentials: Vec<CredentialView>,
}

#[derive(Serialize)]
struct AiQuotaView {
    used: u32,
    limit: u32,
    enabled: bool,
}

#[derive(Serialize)]
struct CredentialView {
    id: i64,
    label: String,
    allow_ai: bool,
    allow_write: bool,
    revoked: bool,
}

async fn session(
    State(web): State<Web>,
    headers: HeaderMap,
) -> Result<Json<SessionView>, ApiError> {
    let account = if let Some(session) = cookie(&headers, SESSION).map(digest) {
        web.db.read(move |db| {
            let tx = db.unchecked_transaction()?;
            let user = tx.query_row(
                "SELECT u.id, u.display_name,
                        NOT EXISTS (SELECT 1 FROM queue_hidden_users WHERE user_id = u.id)
                 FROM users u JOIN web_sessions s ON s.user_id = u.id
                 WHERE s.digest = ?1 AND s.expires_at > unixepoch() AND u.blocked = 0 AND u.id <> 0",
                [session], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?)),
            ).optional()?;
            let Some((id, name, show_queue_user_id)) = user else { return Ok(None); };
            let rules = web.policy.current(&tx, id, None)?;
            let ai_quota = AiQuotaView {
                used: rules.spent_jobs,
                limit: rules.daily_jobs,
                enabled: web.inference_enabled && rules.daily_jobs > 0 && rules.pending > 0 && rules.parallel > 0,
            };
            let mut statement = tx.prepare_cached(
                "SELECT id, label, allow_ai, allow_write, revoked_at IS NOT NULL FROM credentials WHERE user_id = ?1 ORDER BY id",
            )?;
            let credentials = statement.query_map([id], |row| Ok(CredentialView {
                id: row.get(0)?, label: row.get(1)?, allow_ai: row.get(2)?, allow_write: row.get(3)?, revoked: row.get(4)?,
            }))?.collect::<rusqlite::Result<_>>()?;
            Ok(Some(Account { id, name, show_queue_user_id, ai_quota, credentials }))
        }).await?
    } else {
        None
    };
    let oauth = web.config.snapshot();
    Ok(Json(SessionView {
        inference_enabled: web.inference_enabled,
        github: oauth.options.github.enabled,
        google: oauth.options.google.enabled,
        public_base: oauth.public.as_ref().map(|base| base.base.clone()),
        account,
    }))
}

fn guard(web: &Web, headers: &HeaderMap) -> Result<(PublicUrl, String), ApiError> {
    let oauth = web.config.snapshot();
    let base = oauth.public.as_ref().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "web login is not configured",
    ))?;
    base.guard_origin(headers)?;
    let session = cookie(headers, SESSION)
        .map(digest)
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "sign in first"))?;
    Ok((base.clone(), session))
}

fn session_user(db: &rusqlite::Connection, session: &str) -> Result<i64, ApiError> {
    db.query_row(
        "SELECT u.id FROM users u JOIN web_sessions s ON s.user_id = u.id
         WHERE s.digest = ?1 AND s.expires_at > unixepoch() AND u.blocked = 0 AND u.id <> 0",
        [session],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(ApiError(StatusCode::UNAUTHORIZED, "sign in first"))
}

#[derive(Deserialize)]
struct ProfileUpdate {
    name: String,
}

async fn update_profile(
    State(web): State<Web>,
    headers: HeaderMap,
    Json(profile): Json<ProfileUpdate>,
) -> Result<StatusCode, ApiError> {
    let (_, session) = guard(&web, &headers)?;
    let name = profile.name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_DISPLAY_NAME
        || name.chars().any(char::is_control)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "display name must contain 1 to 80 characters without control characters",
        ));
    }
    let name = name.to_owned();
    web.db
        .write(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let user = session_user(&tx, &session)?;
            tx.execute(
                "UPDATE users SET display_name = ?2 WHERE id = ?1",
                params![user, name],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct QueuePrivacy {
    show_queue_user_id: bool,
}

async fn queue_privacy(
    State(web): State<Web>,
    headers: HeaderMap,
    Json(privacy): Json<QueuePrivacy>,
) -> Result<StatusCode, ApiError> {
    let (_, session) = guard(&web, &headers)?;
    web.db.write(move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user = session_user(&tx, &session)?;
        if privacy.show_queue_user_id {
            tx.execute("DELETE FROM queue_hidden_users WHERE user_id = ?1", [user])?;
        } else {
            tx.execute("INSERT INTO queue_hidden_users (user_id) VALUES (?1) ON CONFLICT (user_id) DO NOTHING", [user])?;
        }
        tx.commit()?;
        Ok(())
    }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn logout(State(web): State<Web>, headers: HeaderMap) -> Result<Response, ApiError> {
    let (base, session) = guard(&web, &headers)?;
    web.db
        .write(move |db| {
            db.execute("DELETE FROM web_sessions WHERE digest = ?1", [session])?;
            Ok(())
        })
        .await?;
    Ok((
        [(header::SET_COOKIE, base.cookie(SESSION, "", 0))],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}

#[derive(Deserialize)]
struct Create {
    label: String,
    allow_ai: bool,
    allow_write: bool,
}

#[derive(Serialize)]
struct Issued {
    id: i64,
    token: String,
    server_url: String,
}

async fn create(
    State(web): State<Web>,
    headers: HeaderMap,
    Json(form): Json<Create>,
) -> Result<Json<Issued>, ApiError> {
    let (base, session) = guard(&web, &headers)?;
    let label = form.label.trim().to_owned();
    if label.is_empty() || label.chars().count() > 60 || label.chars().any(char::is_control) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "label must contain 1 to 60 characters",
        ));
    }
    let token = format!("sb_{}", random_secret());
    let digest = digest(&token);
    let id = web.db.write(move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user = session_user(&tx, &session)?;
        let count: i64 = tx.query_row("SELECT count(*) FROM credentials WHERE user_id = ?1 AND revoked_at IS NULL", [user], |row| row.get(0))?;
        if count >= 20 {
            return Err(ApiError(StatusCode::CONFLICT, "active credential limit reached"));
        }
        tx.execute("INSERT INTO credentials (user_id, label, token_digest, allow_ai, allow_write) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![user, label, digest, form.allow_ai, form.allow_write])?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }).await?;
    Ok(issued(&base, id, token))
}

async fn rotate(
    State(web): State<Web>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Json<Issued>, ApiError> {
    let (base, session) = guard(&web, &headers)?;
    let token = format!("sb_{}", random_secret());
    let digest = digest(&token);
    web.db.write(move |db| {
        let user = session_user(db, &session)?;
        let updated = db.execute(
            "UPDATE credentials SET token_digest = ?1, rotated_at = unixepoch() WHERE id = ?2 AND user_id = ?3 AND revoked_at IS NULL",
            params![digest, id, user],
        )?;
        if updated == 0 { return Err(ApiError(StatusCode::NOT_FOUND, "credential not found")); }
        Ok(())
    }).await?;
    Ok(issued(&base, id, token))
}

fn issued(base: &PublicUrl, id: i64, token: String) -> Json<Issued> {
    Json(Issued {
        id,
        server_url: format!("{}/t/{token}", base.base),
        token,
    })
}

async fn revoke(
    State(web): State<Web>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let (_, session) = guard(&web, &headers)?;
    web.db.write(move |db| {
        let user = session_user(db, &session)?;
        let updated = db.execute("UPDATE credentials SET revoked_at = COALESCE(revoked_at, unixepoch()) WHERE id = ?1 AND user_id = ?2", params![id, user])?;
        if updated == 0 { return Err(ApiError(StatusCode::NOT_FOUND, "credential not found")); }
        Ok(())
    }).await?;
    Ok(StatusCode::NO_CONTENT)
}
