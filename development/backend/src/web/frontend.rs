use std::{io::ErrorKind, path::PathBuf};

use axum::{
    Router,
    http::{StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Redirect},
    routing::{MethodRouter, get},
};

pub fn router(root: PathBuf) -> Router {
    let mut routes = Router::new()
        .route(
            "/",
            asset(root.join("home/index.html"), "text/html; charset=utf-8"),
        )
        .route(
            "/home/style.css",
            asset(root.join("home/style.css"), "text/css; charset=utf-8"),
        )
        .route(
            "/assets/ui.css",
            asset(root.join("assets/ui.css"), "text/css; charset=utf-8"),
        )
        .route(
            "/assets/ui.js",
            asset(root.join("assets/ui.js"), "text/javascript; charset=utf-8"),
        );
    for page in ["account", "dashboard", "about", "admindashboard"] {
        routes = routes.route(
            &format!("/{page}"),
            get(move |uri: Uri| async move {
                // Keep the proxy prefix and OAuth result when adding the trailing slash.
                let mut target = format!("./{page}/");
                if let Some(query) = uri.query() {
                    target.push('?');
                    target.push_str(query);
                }
                Redirect::temporary(&target)
            }),
        );
        for (url, file, mime) in [
            ("", "index.html", "text/html; charset=utf-8"),
            ("style.css", "style.css", "text/css; charset=utf-8"),
            ("app.js", "app.js", "text/javascript; charset=utf-8"),
        ] {
            let path = root.join(page).join(file);
            routes = routes.route(&format!("/{page}/{url}"), asset(path, mime));
        }
    }
    routes.layer(middleware::from_fn(crate::web::no_store))
}

fn asset(path: PathBuf, mime: &'static str) -> MethodRouter {
    get(move || async move {
        match tokio::fs::read(&path).await {
            Ok(bytes) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
            Err(e) if e.kind() == ErrorKind::NotFound => StatusCode::NOT_FOUND.into_response(),
            Err(e) => {
                eprintln!("Could not read {}: {e}", path.display());
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    })
}
