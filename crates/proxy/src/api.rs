//! Fake HTTP APIs. They remember what the service made them do, and they treat idempotency keys as
//! strictly as real providers: a key belongs to one request for good.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

use crate::gate::{FaultKind, Gate, Problem, Request, StepKind};
use crate::identity::StepId;
use crate::listener::ProxyHandle;
use crate::wire::shorten;

const MAX_BODY: usize = 1024 * 1024;

/// How a route treats idempotency keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Idempotency {
    /// A request with a known key gets the first answer again and has no effect.
    #[default]
    Optional,
    /// As above, and a request without a key is refused.
    Required,
    /// Keys mean nothing here, so every request has an effect.
    Ignored,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteSpec {
    pub method: String,
    /// Such as `/charges/{id}`. A part in braces matches any text without a slash.
    pub path: String,
    pub status: u16,
    /// `{{effect}}` stands for the number of the effect.
    pub response: String,
    pub idempotency: Idempotency,
    /// Whether a request changes something. Reading does not.
    pub effect: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiSpec {
    pub name: String,
    pub key_header: String,
    pub routes: Vec<RouteSpec>,
}

/// Something the service made an API do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiEffect {
    /// Counted from 1 across the scenario.
    pub number: usize,
    pub api: String,
    pub method: String,
    pub path: String,
    pub key: Option<String>,
    pub body: String,
    /// Counted from 1.
    pub delivery: usize,
    pub step: StepId,
}

#[derive(Clone, Debug)]
struct Remembered {
    request: String,
    status: u16,
    response: String,
    effect: usize,
}

/// The effects on all APIs of one scenario, in the order they happened.
#[derive(Clone, Debug, Default)]
pub struct Ledger(Arc<Mutex<Vec<ApiEffect>>>);

impl Ledger {
    fn entries(&self) -> MutexGuard<'_, Vec<ApiEffect>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn effects(&self) -> Vec<ApiEffect> {
        self.entries().clone()
    }
}

/// One API for one scenario. Its state outlives a delivery, as a real provider's would.
#[derive(Clone, Debug)]
pub struct FakeApi {
    spec: Arc<ApiSpec>,
    /// The requests that used a key, by key.
    keys: Arc<Mutex<HashMap<String, Remembered>>>,
    ledger: Ledger,
}

struct Answer {
    status: u16,
    body: String,
    note: String,
    failed: bool,
}

impl Answer {
    fn refusal(status: u16, message: &str) -> Answer {
        let body = serde_json::json!({ "error": message }).to_string();
        Answer { status, body, note: format!("{status}: {message}"), failed: true }
    }
}

impl FakeApi {
    #[must_use]
    pub fn new(spec: ApiSpec, ledger: Ledger) -> FakeApi {
        FakeApi { spec: Arc::new(spec), keys: Arc::default(), ledger }
    }

    /// Serve the API for one delivery.
    pub async fn start(&self, gate: Gate, delivery: usize) -> io::Result<ProxyHandle> {
        let api = self.clone();
        ProxyHandle::start(move |stream, number| {
            let (api, gate) = (api.clone(), gate.clone());
            async move { api.serve(stream, number, delivery, &gate).await }
        })
        .await
    }

    async fn serve(&self, stream: TcpStream, number: usize, delivery: usize, gate: &Gate) {
        let _ = stream.set_nodelay(true);
        let channel = format!("{} {number}", self.spec.name);
        let service = hyper::service::service_fn(|request| self.handle(request, &channel, delivery, gate));
        let connection = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service);
        tokio::select! {
            // An error from `handle` closes the connection without a reply.
            _ = connection => {}
            () = gate.process_dead() => {}
        }
    }

    async fn handle(
        &self,
        request: hyper::Request<Incoming>,
        channel: &str,
        delivery: usize,
        gate: &Gate,
    ) -> Result<hyper::Response<Full<Bytes>>, NoReply> {
        let (head, body) = request.into_parts();
        if head.method == Method::CONNECT {
            let message = format!(
                "the service asked for an encrypted tunnel to {}; give it the address in ${{api.{}.url}} instead",
                head.uri, self.spec.name
            );
            gate.problem(Problem::Unsupported(message.clone()));
            return Ok(respond(&Answer::refusal(501, &message)));
        }
        let Ok(body) = Limited::new(body, MAX_BODY).collect().await else {
            gate.problem(Problem::Unsupported(format!(
                "a request to {} was cut off or is larger than {MAX_BODY} bytes",
                head.uri.path()
            )));
            return Err(NoReply);
        };
        let body = String::from_utf8_lossy(&body.to_bytes()).into_owned();
        let key =
            head.headers.get(&self.spec.key_header).map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
        let method = head.method.as_str();
        let path = head.uri.path_and_query().map_or("/", |p| p.as_str());
        let route = self.spec.routes.iter().find(|r| r.method == method && path_matches(&r.path, head.uri.path()));

        // The pattern and not the path is the content: an id in the path can change on every attempt.
        let pattern = route.map_or(head.uri.path(), |route| route.path.as_str());
        let ticket = gate.begin(Request {
            kind: StepKind::Http,
            channel: channel.to_owned(),
            content: format!("http {} {method} {pattern}", self.spec.name),
            text: format!("{method} {path}"),
            values: if body.is_empty() { vec![] } else { vec![Some(shorten(&body, 2000))] },
            key: key.clone(),
        });
        let Some(ticket) = ticket else {
            gate.process_dead().await;
            return Err(NoReply);
        };
        let answer = match route {
            Some(route) => self.apply(route, path, key, body, delivery, ticket.step),
            None => {
                let message =
                    format!("the fake API '{}' has no route for {method} {}", self.spec.name, head.uri.path());
                gate.problem(Problem::Unsupported(message.clone()));
                Answer::refusal(404, &message)
            }
        };
        gate.finish(ticket, Some(answer.note.clone()), answer.failed);
        match ticket.fault {
            None => Ok(respond(&answer)),
            Some(FaultKind::LoseReply) => Err(NoReply),
            Some(FaultKind::Kill) => {
                gate.process_dead().await;
                Err(NoReply)
            }
        }
    }

    fn apply(
        &self,
        route: &RouteSpec,
        path: &str,
        key: Option<String>,
        body: String,
        delivery: usize,
        step: StepId,
    ) -> Answer {
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        let mut effects = self.ledger.entries();
        let request = format!("{} {path} {}", route.method, comparable(&body));
        let key = match route.idempotency {
            Idempotency::Ignored => None,
            Idempotency::Optional => key,
            Idempotency::Required if key.is_none() => {
                return Answer::refusal(400, &format!("the header {} is required", self.spec.key_header));
            }
            Idempotency::Required => key,
        };
        if let Some(known) = key.as_ref().and_then(|key| keys.get(key)) {
            if known.request != request {
                return Answer::refusal(422, "this idempotency key was used for a different request");
            }
            return Answer {
                status: known.status,
                body: known.response.clone(),
                note: format!("{}: known key, same answer as effect {}", known.status, known.effect),
                failed: false,
            };
        }
        let number = effects.len() + 1;
        let response = route.response.replace("{{effect}}", &number.to_string());
        let failed = route.status >= 400;
        let effect = route.effect && !failed;
        if effect {
            effects.push(ApiEffect {
                number,
                api: self.spec.name.clone(),
                method: route.method.clone(),
                path: path.to_owned(),
                key: key.clone(),
                body,
                delivery,
                step,
            });
            if let Some(key) = key {
                let remembered =
                    Remembered { request, status: route.status, response: response.clone(), effect: number };
                keys.insert(key, remembered);
            }
        }
        let note = if effect { format!("{}: effect {number}", route.status) } else { route.status.to_string() };
        Answer { status: route.status, body: response, note, failed }
    }
}

/// Two JSON bodies are equal when their data is, whatever the order of the fields.
fn comparable(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body).map_or_else(|_| body.to_owned(), |value| value.to_string())
}

/// Whether a path fits a pattern such as `/charges/{id}`.
#[must_use]
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let (mut patterns, mut parts) = (pattern.split('/'), path.split('/'));
    loop {
        match (patterns.next(), parts.next()) {
            (None, None) => return true,
            (Some(pattern), Some(part)) => {
                let any = pattern.starts_with('{') && pattern.ends_with('}') && !part.is_empty();
                if !any && pattern != part {
                    return false;
                }
            }
            (Some(_), None) | (None, Some(_)) => return false,
        }
    }
}

fn respond(answer: &Answer) -> hyper::Response<Full<Bytes>> {
    let json = serde_json::from_str::<serde::de::IgnoredAny>(&answer.body).is_ok();
    let mut response = hyper::Response::new(Full::new(Bytes::from(answer.body.clone())));
    *response.status_mut() = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::OK);
    let kind = if json { "application/json" } else { "text/plain; charset=utf-8" };
    response.headers_mut().insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static(kind));
    response
}

/// Closes the connection without an answer.
#[derive(Debug)]
struct NoReply;

impl fmt::Display for NoReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the reply is withheld")
    }
}

impl std::error::Error for NoReply {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::{Fault, Reply};
    use crate::identity::hash;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn route(path: &str, idempotency: Idempotency) -> RouteSpec {
        RouteSpec {
            method: "POST".into(),
            path: path.into(),
            status: 201,
            response: r#"{"id":"ch_{{effect}}"}"#.into(),
            idempotency,
            effect: true,
        }
    }

    fn api() -> FakeApi {
        let spec = ApiSpec {
            name: "bank".into(),
            key_header: "idempotency-key".into(),
            routes: vec![
                route("/charges", Idempotency::Optional),
                route("/refunds/{id}", Idempotency::Required),
                route("/log", Idempotency::Ignored),
            ],
        };
        FakeApi::new(spec, Ledger::default())
    }

    /// Send one request and return everything the server sent before it closed or answered.
    async fn send(port: u16, path: &str, key: Option<&str>, body: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let key = key.map(|k| format!("Idempotency-Key: {k}\r\n")).unwrap_or_default();
        let length = body.len();
        let request = format!(
            "POST {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n{key}content-length: {length}\r\n\r\n{body}"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply).await;
        reply
    }

    #[tokio::test]
    async fn a_key_belongs_to_one_request() {
        let api = api();
        let gate = Gate::new(None);
        let server = api.start(gate.clone(), 1).await.unwrap();
        let port = server.port();
        assert!(send(port, "/charges", Some("k"), r#"{"a":1,"b":2}"#).await.contains("ch_1"));
        let again = send(port, "/charges", Some("k"), r#"{"b":2, "a":1}"#).await;
        assert!(again.starts_with("HTTP/1.1 201") && again.contains("ch_1"), "{again}");
        for (path, body) in [("/charges", r#"{"a":2,"b":2}"#), ("/refunds/1", r#"{"a":1,"b":2}"#)] {
            let reply = send(port, path, Some("k"), body).await;
            assert!(reply.starts_with("HTTP/1.1 422"), "{reply}");
        }
        assert!(send(port, "/charges", Some("other"), "{}").await.contains("ch_2"));
        assert!(send(port, "/charges", None, "{}").await.contains("ch_3"));
        assert!(send(port, "/charges", None, "{}").await.contains("ch_4"));
        assert_eq!(api.ledger.effects().len(), 4);
        assert!(gate.record().problems.is_empty());
    }

    #[tokio::test]
    async fn keys_can_be_required_or_ignored() {
        let api = api();
        let server = api.start(Gate::new(None), 1).await.unwrap();
        assert!(send(server.port(), "/refunds/7", None, "{}").await.starts_with("HTTP/1.1 400"));
        assert!(send(server.port(), "/refunds/7", Some("r"), "{}").await.starts_with("HTTP/1.1 201"));
        for _ in 0..2 {
            assert!(send(server.port(), "/log", Some("same"), "{}").await.starts_with("HTTP/1.1 201"));
        }
        let effects = api.ledger.effects();
        assert_eq!(effects.len(), 3);
        assert_eq!((effects[0].path.as_str(), effects[0].key.as_deref()), ("/refunds/7", Some("r")));
        assert_eq!(effects[2].key, None);
    }

    #[tokio::test]
    async fn state_survives_a_delivery_and_a_lost_reply() {
        let api = api();
        let step = StepId { content: hash("http bank POST /charges"), occurrence: 1 };
        let gate = Gate::new(Some(Fault { kind: FaultKind::LoseReply, step }));
        let server = api.start(gate.clone(), 1).await.unwrap();
        assert_eq!(send(server.port(), "/charges", Some("k"), "{}").await, "");
        server.finish(std::time::Duration::from_secs(1)).await;
        let record = gate.record();
        assert!(record.fired);
        assert_eq!(record.steps[0].reply, Reply::Lost);

        let server = api.start(Gate::new(None), 2).await.unwrap();
        assert!(send(server.port(), "/charges", Some("k"), "{}").await.contains("ch_1"));
        assert_eq!(api.ledger.effects().len(), 1);
    }

    #[tokio::test]
    async fn an_unknown_route_is_a_problem() {
        let gate = Gate::new(None);
        let server = api().start(gate.clone(), 1).await.unwrap();
        assert!(send(server.port(), "/nothing", None, "").await.starts_with("HTTP/1.1 404"));
        assert_eq!(gate.record().problems.len(), 1);
    }

    #[test]
    fn patterns_match_whole_parts() {
        for (pattern, path, expected) in [
            ("/charges", "/charges", true),
            ("/charges", "/charges/", false),
            ("/charges/{id}", "/charges/9", true),
            ("/charges/{id}", "/charges/", false),
            ("/charges/{id}/refund", "/charges/9/refund", true),
            ("/charges/{id}", "/charges/9/refund", false),
        ] {
            assert_eq!(path_matches(pattern, path), expected, "{pattern} {path}");
        }
    }
}
