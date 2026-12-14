use std::{
    collections::HashMap,
    error::Error,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Action, Audit, DEFAULT_POLICY_ID, Operator, Pending, execute, pending, records, totp};
use crate::{
    access::{Access, digest, random_secret},
    analysis::Analysis,
    api::ApiError,
    cache::ResultCache,
    db::Db,
    model::VideoPart,
    settings::AdminOptions,
    web,
};

const SESSION_COOKIE: &str = "sb_admin_session";
const SESSION_SECONDS: u64 = 4 * 3600;
const ATTEMPT_SECONDS: u64 = 300;

#[derive(Clone)]
pub(crate) struct Config {
    keys: Arc<HashMap<String, totp::Key>>,
}

impl Config {
    pub(crate) fn load(options: Option<AdminOptions>) -> Result<Self, Box<dyn Error>> {
        let options = match options {
            Some(options) => options,
            None => AdminOptions::legacy()?,
        };
        let keys = totp::load_keys(&options.totp)?;
        Ok(Self {
            keys: Arc::new(keys),
        })
    }

    fn ensure_enabled(&self) -> Result<(), ApiError> {
        if self.keys.is_empty() {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "administrator login is not configured",
            ));
        }
        Ok(())
    }

    fn verify_session(&self, db: &Connection, session: &str) -> Result<Option<String>, ApiError> {
        let found: Option<(String, String)> = db.prepare_cached(
            "SELECT operator, key_id FROM admin_sessions WHERE digest = ?1 AND expires_at > unixepoch()",
        )?.query_row([session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        Ok(found.and_then(|(operator, key_id)| {
            self.keys
                .get(&operator)
                .is_some_and(|key| key.id == key_id)
                .then_some(operator)
        }))
    }
}

#[derive(Clone)]
struct Dashboard {
    db: Db,
    access: Access,
    config: Config,
    web: web::Config,
    cache: Arc<ResultCache>,
    analysis: Analysis,
    feedback: obsb_training_feedback::Store,
}

pub(crate) fn router(
    db: Db,
    access: Access,
    config: Config,
    web: web::Config,
    cache: Arc<ResultCache>,
    analysis: Analysis,
    feedback: obsb_training_feedback::Store,
) -> Router {
    let writes = Router::new()
        .route(
            "/admindashboard/login",
            post(login).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/admindashboard/logout", post(logout))
        .route("/admindashboard/actions", post(change))
        .route("/admindashboard/records", post(change_record))
        .route("/admindashboard/oauth", post(save_oauth))
        .route_layer(middleware::from_fn_with_state(config.clone(), guard_write));
    Router::new()
        .route("/admindashboard/session", get(session_view))
        .route("/admindashboard/users", get(users))
        .route("/admindashboard/policies", get(policies))
        .route("/admindashboard/policies/{id}", get(policy_version))
        .route("/admindashboard/pending", get(pending_view))
        .route("/admindashboard/records", get(record_search))
        .route("/admindashboard/training-feedback", get(training_feedback))
        .route("/admindashboard/audit", get(audit))
        .route("/admindashboard/oauth", get(oauth))
        .merge(writes)
        .layer(DefaultBodyLimit::max(512 * 1024))
        .layer(middleware::from_fn(web::no_store))
        .with_state(Dashboard {
            db,
            access,
            config,
            web,
            cache,
            analysis,
            feedback,
        })
}

#[derive(Clone, Copy)]
enum BrowserTransport {
    Https,
    LoopbackHttp,
}

impl BrowserTransport {
    fn for_write(request: &Request) -> Result<Self, ApiError> {
        let headers = request.headers();
        // The browser computes this against the address visible to it, before any proxy rewrite.
        if headers
            .get("sec-fetch-site")
            .is_none_or(|site| site != "same-origin")
        {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "administrator requests must be same-origin",
            ));
        }
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|value| Uri::try_from(value.as_bytes()).ok())
            .filter(|uri| {
                uri.path() == "/"
                    && uri.query().is_none()
                    && uri
                        .authority()
                        .is_some_and(|host| !host.as_str().contains('@'))
            })
            .ok_or(ApiError(
                StatusCode::FORBIDDEN,
                "administrator request origin is invalid",
            ))?;
        if origin.scheme_str() == Some("https") {
            return Ok(Self::Https);
        }
        if origin.scheme_str() == Some("http")
            && origin
                .host()
                .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]"))
            && request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .is_some_and(|peer| peer.0.ip().to_canonical().is_loopback())
        {
            return Ok(Self::LoopbackHttp);
        }
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "administrator login requires HTTPS or local loopback HTTP",
        ))
    }

    fn cookie(self, value: &str, age: u64) -> HeaderValue {
        let secure = match self {
            Self::Https => "; Secure",
            Self::LoopbackHttp => "",
        };
        // The browser uses the directory of the login or logout URL, including any proxy prefix.
        HeaderValue::from_str(&format!(
            "{SESSION_COOKIE}={value}; HttpOnly; SameSite=Strict; Max-Age={age}{secure}",
        ))
        .expect("validated administrator cookie")
    }
}

async fn guard_write(
    State(config): State<Config>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    config.ensure_enabled()?;
    let transport = BrowserTransport::for_write(&request)?;
    request.extensions_mut().insert(transport);
    Ok(next.run(request).await)
}

fn session_digest(headers: &HeaderMap) -> Option<String> {
    web::cookie(headers, SESSION_COOKIE).map(digest)
}

fn unauthorized() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "administrator sign-in required")
}

#[derive(Serialize)]
struct SessionView {
    enabled: bool,
    operator: Option<String>,
}

async fn session_view(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
) -> Result<Json<SessionView>, ApiError> {
    let enabled = dashboard.config.ensure_enabled().is_ok();
    let operator = match session_digest(&headers).filter(|_| enabled) {
        Some(session) => {
            dashboard
                .db
                .read(move |db| dashboard.config.verify_session(db, &session))
                .await?
        }
        None => None,
    };
    Ok(Json(SessionView { enabled, operator }))
}

#[derive(Deserialize)]
struct SignIn {
    operator: String,
    code: String,
}

enum LoginResult {
    Accepted,
    Invalid,
    Limited,
}

async fn login(
    State(dashboard): State<Dashboard>,
    Extension(transport): Extension<BrowserTransport>,
    request: Request,
) -> Result<Response, ApiError> {
    let previous = session_digest(request.headers());
    let ip = dashboard.access.peer_ip(&request);
    let Json(form) = Json::<SignIn>::from_request(request, &dashboard)
        .await
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError(StatusCode::PAYLOAD_TOO_LARGE, "sign-in request too large")
            } else {
                ApiError(
                    StatusCode::BAD_REQUEST,
                    "invalid administrator sign-in request",
                )
            }
        })?;
    let secret = random_secret();
    let session = digest(&secret);
    let keys = dashboard.config.keys.clone();
    let result = dashboard.db.write(move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = tx.query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        let key = keys.get(&form.operator);
        let result = verify_login(&tx, now, ip, key, &form)?;
        if let LoginResult::Accepted = result {
            let key = key.expect("verified key");
            tx.execute("DELETE FROM admin_sessions WHERE digest = ?1 OR expires_at <= ?2", params![previous, now])?;
            tx.execute(
                "INSERT INTO admin_sessions (digest, operator, key_id, expires_at) VALUES (?1, ?2, ?3, ?4 + ?5)",
                params![session, form.operator, key.id, now, SESSION_SECONDS],
            )?;
            tx.execute(
                "INSERT INTO admin_audit (operator, channel, action, target, detail) VALUES (?1, 'web', 'login', '', '')",
                [&form.operator],
            )?;
        }
        tx.commit()?;
        Ok(result)
    }).await?;
    match result {
        LoginResult::Accepted => Ok((
            [(
                header::SET_COOKIE,
                transport.cookie(&secret, SESSION_SECONDS),
            )],
            StatusCode::NO_CONTENT,
        )
            .into_response()),
        LoginResult::Invalid => Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid administrator name or code",
        )),
        LoginResult::Limited => Ok((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, ATTEMPT_SECONDS.to_string())],
            "too many sign-in attempts",
        )
            .into_response()),
    }
}

fn verify_login(
    db: &Transaction<'_>,
    now: u64,
    ip: IpAddr,
    key: Option<&totp::Key>,
    form: &SignIn,
) -> Result<LoginResult, ApiError> {
    db.execute(
        "DELETE FROM admin_login_attempts WHERE expires_at <= ?1",
        [now],
    )?;
    let ip_scope = format!("ip:{ip}");
    let operator_scope = key.map(|key| format!("operator:{}", key.id));
    let mut scopes = vec![(ip_scope.as_str(), 30), ("global", 300)];
    if let Some(scope) = &operator_scope {
        scopes.push((scope.as_str(), 6));
    }
    let mut read =
        db.prepare_cached("SELECT attempts FROM admin_login_attempts WHERE scope = ?1")?;
    for (scope, limit) in &scopes {
        let attempts: Option<u64> = read.query_row([scope], |row| row.get(0)).optional()?;
        if attempts.unwrap_or(0) >= *limit {
            return Ok(LoginResult::Limited);
        }
    }
    let mut count = db.prepare_cached(
        "INSERT INTO admin_login_attempts (scope, expires_at, attempts) VALUES (?1, ?2, 1)
         ON CONFLICT (scope) DO UPDATE SET attempts = attempts + 1",
    )?;
    for (scope, _) in scopes {
        count.execute(params![scope, now + ATTEMPT_SECONDS])?;
    }
    let Some((key, counter)) = key.and_then(|key| {
        key.matching_counter(now, &form.code)
            .map(|counter| (key, counter))
    }) else {
        return Ok(LoginResult::Invalid);
    };
    let accepted = db.execute(
        "INSERT INTO admin_totp_used (key_id, counter) VALUES (?1, ?2)
         ON CONFLICT (key_id) DO UPDATE SET counter = excluded.counter
         WHERE excluded.counter > admin_totp_used.counter",
        params![key.id, counter],
    )? == 1;
    if !accepted {
        return Ok(LoginResult::Invalid);
    }
    db.execute(
        "DELETE FROM admin_login_attempts WHERE scope = ?1",
        [operator_scope],
    )?;
    Ok(LoginResult::Accepted)
}

async fn logout(
    State(dashboard): State<Dashboard>,
    Extension(transport): Extension<BrowserTransport>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(session) = session_digest(&headers) {
        dashboard
            .db
            .write(move |db| {
                db.execute("DELETE FROM admin_sessions WHERE digest = ?1", [session])?;
                Ok(())
            })
            .await?;
    }
    Ok((
        [(header::SET_COOKIE, transport.cookie("", 0))],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}

impl Dashboard {
    async fn read<T, F>(&self, headers: &HeaderMap, load: F) -> Result<Json<T>, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    {
        self.config.ensure_enabled()?;
        let session = session_digest(headers).ok_or_else(unauthorized)?;
        let config = self.config.clone();
        self.db
            .read(move |db| {
                let tx = db.unchecked_transaction()?;
                config
                    .verify_session(&tx, &session)?
                    .ok_or_else(unauthorized)?;
                Ok(Json(load(&tx)?))
            })
            .await
    }

    async fn write<T, F>(&self, headers: &HeaderMap, apply: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, &str) -> Result<T, ApiError> + Send + 'static,
    {
        let session = session_digest(headers).ok_or_else(unauthorized)?;
        let config = self.config.clone();
        self.db
            .write(move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let operator = config
                    .verify_session(&tx, &session)?
                    .ok_or_else(unauthorized)?;
                let result = apply(&tx, &operator)?;
                tx.commit()?;
                Ok(result)
            })
            .await
    }
}

async fn change(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> Result<Json<Audit>, ApiError> {
    Ok(Json(
        dashboard
            .write(&headers, move |db, operator| {
                execute(db, &action, Operator::Web(operator))
            })
            .await?,
    ))
}

async fn record_search(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Query(query): Query<records::Search>,
) -> Result<Json<records::RecordPage>, ApiError> {
    dashboard
        .read(&headers, move |db| records::search(db, &query))
        .await
}

async fn training_feedback(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Query(filters): Query<obsb_training_feedback::Search>,
) -> Result<Json<obsb_training_feedback::Page>, ApiError> {
    let _ = dashboard.read(&headers, |_| Ok(())).await?;
    if filters
        .video_id
        .as_deref()
        .is_some_and(|value| !VideoPart::valid_video_id(value))
        || filters
            .cid
            .as_deref()
            .is_some_and(|value| !VideoPart::valid_cid(value))
        || filters.before.is_some_and(|value| value <= 0)
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid feedback filter"));
    }
    let store = dashboard.feedback;
    let page = tokio::task::spawn_blocking(move || store.search(&filters))
        .await
        .map_err(ApiError::internal)?
        .map_err(|error| {
            eprintln!("could not query training feedback: {error}");
            ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "training feedback database is unavailable",
            )
        })?;
    Ok(Json(page))
}

async fn change_record(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Json(action): Json<records::Mutation>,
) -> Result<Json<Audit>, ApiError> {
    let analysis = dashboard.analysis.clone();
    let result = dashboard
        .write(&headers, move |db, operator| {
            if let records::Mutation::Purge { scope, .. } = &action
                && analysis.has_pending_for(&scope.video_id, scope.cid.as_deref())
            {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "AI analysis is in progress for this scope",
                ));
            }
            let result = records::apply(db, &action, operator)?;
            result.audit.record(db, Operator::Web(operator))?;
            db.execute(
                "UPDATE public_revision SET revision = revision + 1 WHERE id = 1",
                [],
            )?;
            Ok(result)
        })
        .await?;
    let records::Change { audit, scope } = result;
    if let Some(cid) = scope.cid {
        dashboard.cache.invalidate(&VideoPart {
            video_id: scope.video_id,
            cid,
        });
    } else {
        dashboard.cache.invalidate_video(&scope.video_id);
    }
    Ok(Json(audit))
}

async fn oauth(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
) -> Result<Json<web::OAuthView>, ApiError> {
    let web = dashboard.web.clone();
    dashboard
        .read(&headers, move |_| Ok(web.oauth_view()))
        .await
}

async fn save_oauth(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Json(form): Json<web::OAuthForm>,
) -> Result<Json<web::OAuthView>, ApiError> {
    let session = session_digest(&headers).ok_or_else(unauthorized)?;
    dashboard
        .db
        .write(move |db| {
            let operator = dashboard
                .config
                .verify_session(db, &session)?
                .ok_or_else(unauthorized)?;
            let view = dashboard.web.save_oauth(form)?;
            if let Err(error) = db.execute(
                "INSERT INTO admin_audit (operator, channel, action, target, detail)
             VALUES (?1, 'web', 'save_oauth', 'oauth', '')",
                [&operator],
            ) {
                // The file already committed. Report an audit failure separately from the save.
                eprintln!("could not record OAuth settings audit: {error}");
            }
            Ok(Json(view))
        })
        .await
}

#[derive(Deserialize)]
struct UserQuery {
    after: Option<i64>,
    id: Option<i64>,
}

#[derive(Serialize)]
struct User {
    id: i64,
    name: String,
    policy: String,
    blocked: bool,
    credentials: i64,
    flags: Vec<Flag>,
}

#[derive(Serialize)]
struct Flag {
    name: String,
    expires_at: Option<i64>,
}

#[derive(Serialize)]
struct Users {
    rows: Vec<User>,
    next: Option<i64>,
}

async fn users(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Query(query): Query<UserQuery>,
) -> Result<Json<Users>, ApiError> {
    dashboard
        .read(&headers, move |db| {
            const PAGE_SIZE: usize = 40;
            let mut statement = db.prepare_cached(
                "SELECT u.id, u.display_name, p.name, u.blocked,
              (SELECT count(*) FROM credentials c WHERE c.user_id = u.id AND c.id <> 0 AND c.revoked_at IS NULL)
             FROM users u JOIN policy_templates p ON u.policy_id = p.id
             WHERE u.id BETWEEN ?1 AND ?2 ORDER BY u.id LIMIT ?3",
            )?;
            let first = query.id.unwrap_or_else(|| query.after.map_or(0, |id| id.saturating_add(1)));
            let last = query.id.unwrap_or(i64::MAX);
            let mut users = statement
                .query_map(params![first, last, PAGE_SIZE + 1], |row| {
                    Ok(User {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        policy: row.get(2)?,
                        blocked: row.get(3)?,
                        credentials: row.get(4)?,
                        flags: Vec::new(),
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let next = if users.len() > PAGE_SIZE {
                users.pop();
                users.last().map(|user| user.id)
            } else {
                None
            };
            let mut flags = db.prepare_cached(
                "SELECT flag, expires_at FROM user_flags WHERE user_id = ?1
             AND (expires_at IS NULL OR expires_at > unixepoch()) ORDER BY flag",
            )?;
            for user in &mut users {
                user.flags = flags
                    .query_map([user.id], |row| {
                        Ok(Flag {
                            name: row.get(0)?,
                            expires_at: row.get(1)?,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
            }
            Ok(Users { rows: users, next })
        })
        .await
}

#[derive(Serialize)]
struct Policy {
    id: i64,
    name: String,
    active_version: i64,
    is_default: bool,
    assigned_accounts: i64,
}

async fn policies(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
) -> Result<Json<Vec<Policy>>, ApiError> {
    dashboard
        .read(&headers, |db| {
            Ok(db
                .prepare_cached(
                    "SELECT p.id, p.name, p.active_version,
                            (SELECT count(*) FROM users WHERE policy_id = p.id)
                     FROM policy_templates p ORDER BY p.name",
                )?
                .query_map([], |row| {
                    let id = row.get(0)?;
                    Ok(Policy {
                        id,
                        name: row.get(1)?,
                        active_version: row.get(2)?,
                        is_default: id == DEFAULT_POLICY_ID,
                        assigned_accounts: row.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
}

#[derive(Deserialize)]
struct VersionQuery {
    version: Option<i64>,
}

#[derive(Serialize)]
struct Version {
    script: String,
    version: i64,
    active_version: i64,
    versions: Vec<i64>,
}

async fn policy_version(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<VersionQuery>,
) -> Result<Json<Version>, ApiError> {
    dashboard.read(&headers, move |db| {
        let (script, version, active_version) = db.prepare_cached(
            "SELECT v.script, v.version, p.active_version FROM policy_templates p
             JOIN policy_versions v ON v.template_id = p.id AND v.version = COALESCE(?2, p.active_version)
             WHERE p.id = ?1",
        )?.query_row(params![id, query.version], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?.ok_or(ApiError(StatusCode::NOT_FOUND, "policy version not found"))?;
        let versions = db.prepare_cached("SELECT version FROM policy_versions WHERE template_id = ?1 ORDER BY version DESC")?
            .query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(Version { script, version, active_version, versions })
    }).await
}

async fn pending_view(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
) -> Result<Json<Vec<Pending>>, ApiError> {
    dashboard.read(&headers, |db| Ok(pending(db)?)).await
}

#[derive(Deserialize)]
struct AuditQuery {
    before: Option<i64>,
}

#[derive(Serialize)]
struct AuditEntry {
    id: i64,
    operator: String,
    channel: String,
    action: String,
    target: String,
    detail: String,
    created_at: i64,
}

async fn audit(
    State(dashboard): State<Dashboard>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Vec<AuditEntry>>, ApiError> {
    dashboard
        .read(&headers, move |db| {
            Ok(db
                .prepare_cached(
                    "SELECT id, operator, channel, action, target, detail, created_at
         FROM admin_audit WHERE id < ?1 ORDER BY id DESC LIMIT 50",
                )?
                .query_map([query.before.unwrap_or(i64::MAX)], |row| {
                    Ok(AuditEntry {
                        id: row.get(0)?,
                        operator: row.get(1)?,
                        channel: row.get(2)?,
                        action: row.get(3)?,
                        target: row.get(4)?,
                        detail: row.get(5)?,
                        created_at: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn write_request(origin: &str, site: Option<&str>, peer: &str) -> Request {
        let mut request = Request::builder()
            .method("POST")
            .uri("/admindashboard/login")
            .header(header::HOST, "backend.internal:8081")
            .header(header::ORIGIN, origin)
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        request.body(Body::empty()).unwrap()
    }

    #[test]
    fn proxied_https_uses_a_secure_cookie_scoped_by_the_browser() {
        let request = write_request(
            "https://public.example:8443",
            Some("same-origin"),
            "192.0.2.1:80",
        );
        let transport = BrowserTransport::for_write(&request).unwrap();
        assert_eq!(
            transport.cookie("test", SESSION_SECONDS),
            "sb_admin_session=test; HttpOnly; SameSite=Strict; Max-Age=14400; Secure",
        );
    }

    #[test]
    fn forwarded_headers_cannot_authorize_cross_origin_or_plain_http() {
        for (origin, site) in [
            ("https://public.example", Some("same-site")),
            ("https://public.example", Some("cross-site")),
            ("https://public.example", None),
            ("http://public.example", Some("same-origin")),
        ] {
            let mut request = write_request(origin, site, "127.0.0.1:80");
            request
                .headers_mut()
                .insert("x-forwarded-proto", HeaderValue::from_static("https"));
            assert!(matches!(
                BrowserTransport::for_write(&request),
                Err(ApiError(StatusCode::FORBIDDEN, _))
            ));
        }
    }

    #[test]
    fn local_http_requires_a_loopback_origin_and_peer() {
        for (origin, peer) in [
            ("http://localhost:8081", "127.0.0.1:9000"),
            ("http://127.0.0.1:8081", "[::ffff:127.0.0.1]:9000"),
            ("http://[::1]:8081", "[::1]:9000"),
        ] {
            let request = write_request(origin, Some("same-origin"), peer);
            assert!(matches!(
                BrowserTransport::for_write(&request),
                Ok(BrowserTransport::LoopbackHttp)
            ));
        }
        let remote = write_request("http://localhost:8081", Some("same-origin"), "192.0.2.1:80");
        assert!(matches!(
            BrowserTransport::for_write(&remote),
            Err(ApiError(StatusCode::FORBIDDEN, _))
        ));
    }
}
