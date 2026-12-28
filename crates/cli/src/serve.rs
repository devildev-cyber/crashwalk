//! The timeline: a small web server for one report, reachable only from this computer.

use std::io::Write as _;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use crashwalk_explore::report::FORMAT;
use crashwalk_explore::Report;
use crashwalk_supervisor::signals::Interrupts;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{HeaderValue, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, X_CONTENT_TYPE_OPTIONS};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

include!(concat!(env!("OUT_DIR"), "/web_files.rs"));

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
                      connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

struct Site {
    port: u16,
    report: Bytes,
}

pub async fn serve(mut interrupts: Interrupts, file: &Path, port: u16) -> Result<u8, String> {
    let report = load(file)?;
    if FILES.is_empty() {
        return Err("this program was built without the timeline; build web/ first (see README.md)".into());
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|error| format!("cannot listen on port {port}: {error}"))?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let site = Arc::new(Site { port, report });
    println!("The timeline is at http://127.0.0.1:{port}/  (press Ctrl-C to stop)");
    let _ = std::io::stdout().flush();
    loop {
        tokio::select! {
            _ = interrupts.next() => return Ok(0),
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                };
                let site = site.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request| {
                        let response = site.answer(&request);
                        async move { Ok::<_, std::convert::Infallible>(response) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        }
    }
}

/// Read the report and check that it is one, so that a wrong file is named here and not in the browser.
fn load(file: &Path) -> Result<Bytes, String> {
    let text = std::fs::read_to_string(file).map_err(|error| format!("cannot read {}: {error}", file.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|error| format!("{} is not JSON: {error}", file.display()))?;
    let format = value.get("format").and_then(serde_json::Value::as_u64);
    if format != Some(u64::from(FORMAT)) {
        return Err(match format {
            Some(other) => format!("{} has the format {other}, but this version reads format {FORMAT}", file.display()),
            None => format!("{} is not a Crashwalk report; write one with --json", file.display()),
        });
    }
    serde_json::from_value::<Report>(value).map_err(|error| format!("{} is damaged: {error}", file.display()))?;
    Ok(Bytes::from(text))
}

impl Site {
    fn answer(&self, request: &Request<Incoming>) -> Response<Full<Bytes>> {
        // Another web site could point its own name at this computer. The report is not for it.
        let host = request.headers().get(HOST).and_then(|host| host.to_str().ok()).unwrap_or_default();
        let known = [format!("127.0.0.1:{}", self.port), format!("localhost:{}", self.port)];
        if !known.iter().any(|name| name == host) {
            return respond(StatusCode::FORBIDDEN, "text/plain; charset=utf-8", "unknown host".into());
        }
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return respond(StatusCode::METHOD_NOT_ALLOWED, "text/plain; charset=utf-8", "only GET".into());
        }
        let path = match request.uri().path() {
            "/" => "/index.html",
            "/report.json" => return respond(StatusCode::OK, "application/json", self.report.clone()),
            path => path,
        };
        match FILES.iter().find(|(name, _)| *name == path) {
            Some((_, content)) => respond(StatusCode::OK, kind(path), Bytes::from_static(content)),
            None => respond(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "not found".into()),
        }
    }
}

fn kind(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some(_) | None => "application/octet-stream",
    }
}

fn respond(status: StatusCode, kind: &'static str, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    for (name, value) in [
        (CONTENT_TYPE, kind),
        (CONTENT_SECURITY_POLICY, POLICY),
        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (CACHE_CONTROL, "no-store"),
    ] {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    response
}
