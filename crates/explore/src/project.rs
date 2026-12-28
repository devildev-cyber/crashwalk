//! The project file, `crashwalk.toml`. Every mistake in it is reported, all of them at once.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crashwalk_proxy::{ApiSpec, Idempotency, RouteSpec};
use crashwalk_supervisor::process::MARKER;
use crashwalk_world::Invariant;
use serde::Deserialize;

/// A project that has been checked.
#[derive(Clone, Debug)]
pub struct Project {
    pub name: String,
    /// The folder of the project file. Paths in the file start here.
    pub folder: PathBuf,
    pub command: Vec<Template>,
    /// Where the service runs.
    pub service_folder: PathBuf,
    pub env: Vec<(String, Template)>,
    pub time_limit: Duration,
    /// How often a job that did not succeed is delivered again.
    pub retries: usize,
    pub setup: Vec<PathBuf>,
    pub apis: Vec<ApiSpec>,
    pub invariants: Vec<Invariant>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("cannot read {0}: {1}")]
    Read(PathBuf, io::Error),
    #[error("{0} is not a valid project file:\n{1}")]
    Syntax(PathBuf, String),
    #[error("{0} is not a valid project file:{list}", list = .1.iter().map(|m| format!("\n  - {m}")).collect::<String>())]
    Mistakes(PathBuf, Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    service: Service,
    #[serde(default)]
    database: Database,
    #[serde(default, rename = "api")]
    apis: Vec<Api>,
    #[serde(default, rename = "invariant")]
    invariants: Vec<InvariantEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    command: Vec<String>,
    folder: Option<PathBuf>,
    #[serde(default = "default_time_limit")]
    time_limit_seconds: u64,
    #[serde(default = "default_retries")]
    retries: usize,
    /// Variables to take over from the environment of Crashwalk.
    #[serde(default)]
    pass: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn default_time_limit() -> u64 {
    15
}

fn default_retries() -> usize {
    1
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Database {
    #[serde(default)]
    setup: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Api {
    name: String,
    #[serde(default = "default_key_header")]
    key_header: String,
    #[serde(default, rename = "route")]
    routes: Vec<Route>,
}

fn default_key_header() -> String {
    "Idempotency-Key".to_owned()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    method: String,
    path: String,
    #[serde(default = "default_status")]
    status: u16,
    #[serde(default = "default_response")]
    response: String,
    #[serde(default)]
    idempotency: Idempotency,
    /// By default, everything except GET and HEAD changes something.
    effect: Option<bool>,
}

fn default_status() -> u16 {
    200
}

fn default_response() -> String {
    "{}".to_owned()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvariantEntry {
    name: String,
    sql: String,
}

/// A text with places that are only known when a scenario runs, such as `${database.url}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template(Vec<Piece>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Text(String),
    Place(Place),
}

/// Something that a scenario provides.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    DatabaseUrl,
    DatabaseHost,
    DatabasePort,
    DatabaseName,
    DatabaseUser,
    ApiUrl(String),
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::DatabaseUrl => f.write_str("database.url"),
            Place::DatabaseHost => f.write_str("database.host"),
            Place::DatabasePort => f.write_str("database.port"),
            Place::DatabaseName => f.write_str("database.name"),
            Place::DatabaseUser => f.write_str("database.user"),
            Place::ApiUrl(name) => write!(f, "api.{name}.url"),
        }
    }
}

impl Template {
    /// `$${` stands for the text `${`.
    fn parse(text: &str, apis: &[Api]) -> Result<Template, String> {
        let mut pieces = Vec::new();
        let mut plain = String::new();
        let mut rest = text;
        while let Some(at) = rest.find("${") {
            if rest[..at].ends_with('$') {
                plain.push_str(&rest[..at]);
                plain.push('{');
                rest = &rest[at + 2..];
                continue;
            }
            plain.push_str(&rest[..at]);
            let Some(end) = rest[at..].find('}') else {
                return Err(format!("'{text}' has a ${{ without a }}"));
            };
            let name = &rest[at + 2..at + end];
            let place = [
                Place::DatabaseUrl,
                Place::DatabaseHost,
                Place::DatabasePort,
                Place::DatabaseName,
                Place::DatabaseUser,
            ]
            .into_iter()
            .chain(apis.iter().map(|api| Place::ApiUrl(api.name.clone())))
            .find(|place| place.to_string() == name)
            .ok_or_else(|| {
                let apis: String = apis.iter().map(|api| format!(", ${{api.{}.url}}", api.name)).collect();
                format!("${{{name}}} is unknown; use ${{database.url}}, .host, .port, .name or .user{apis}")
            })?;
            if !plain.is_empty() {
                pieces.push(Piece::Text(std::mem::take(&mut plain)));
            }
            pieces.push(Piece::Place(place));
            rest = &rest[at + end + 1..];
        }
        plain.push_str(rest);
        if !plain.is_empty() {
            pieces.push(Piece::Text(plain));
        }
        Ok(Template(pieces))
    }

    fn places(&self) -> impl Iterator<Item = &Place> {
        self.0.iter().filter_map(|piece| match piece {
            Piece::Text(_) => None,
            Piece::Place(place) => Some(place),
        })
    }

    pub fn fill(&self, value: impl Fn(&Place) -> String) -> String {
        self.0
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => text.clone(),
                Piece::Place(place) => value(place),
            })
            .collect()
    }
}

impl Project {
    pub fn load(path: &Path) -> Result<Project, ProjectError> {
        let text = fs::read_to_string(path).map_err(|e| ProjectError::Read(path.to_owned(), e))?;
        // The service runs in its own folder, so relative paths have to become absolute.
        let absolute = std::path::absolute(path).map_err(|e| ProjectError::Read(path.to_owned(), e))?;
        let folder = absolute.parent().unwrap_or(Path::new("/"));
        Project::parse(&text, path, folder, &|name| std::env::var(name).ok())
    }

    fn parse(
        text: &str,
        path: &Path,
        folder: &Path,
        variable: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Project, ProjectError> {
        let file: File =
            toml::from_str(text).map_err(|e| ProjectError::Syntax(path.to_owned(), e.to_string().trim_end().into()))?;
        let mut mistakes = Vec::new();
        let project = check(file, folder, variable, &mut mistakes);
        if mistakes.is_empty() {
            Ok(project)
        } else {
            Err(ProjectError::Mistakes(path.to_owned(), mistakes))
        }
    }
}

fn check(file: File, folder: &Path, variable: &dyn Fn(&str) -> Option<String>, mistakes: &mut Vec<String>) -> Project {
    let mut wrong = |message: String| mistakes.push(message);
    if file.name.trim().is_empty() {
        wrong("name is empty".into());
    }

    let service = file.service;
    let mut template = |what: &str, text: &str| match Template::parse(text, &file.apis) {
        Ok(template) => template,
        Err(message) => {
            wrong(format!("{what}: {message}"));
            Template(vec![])
        }
    };
    let command: Vec<Template> = service.command.iter().map(|part| template("service.command", part)).collect();
    let mut env: Vec<(String, Template)> = Vec::new();
    for (name, value) in &service.env {
        env.push((name.clone(), template(&format!("service.env.{name}"), value)));
    }
    if service.command.first().is_none_or(|program| program.is_empty()) {
        wrong("service.command is empty; write it as a list, such as [\"node\", \"worker.js\"]".into());
    }
    let service_folder = service.folder.map_or_else(|| folder.to_owned(), |inner| folder.join(inner));
    if !service_folder.is_dir() {
        wrong(format!("service.folder: {} is not a folder", service_folder.display()));
    }
    for name in service.env.keys().chain(&service.pass) {
        if name.is_empty() || name.contains(['=', '\0']) {
            wrong(format!("'{name}' cannot be the name of an environment variable"));
        } else if name == MARKER {
            wrong(format!("{MARKER} is reserved: it marks the processes of a run"));
        }
    }
    for name in &service.pass {
        if service.env.contains_key(name) {
            wrong(format!("{name} is in both service.pass and service.env"));
        } else if let Some(value) = variable(name) {
            env.push((name.clone(), Template(vec![Piece::Text(value)])));
        } else {
            wrong(format!("service.pass: {name} is not set in this environment"));
        }
    }
    // Without these, few programs can be found or print text correctly.
    for name in ["PATH", "LANG"] {
        if let Some(value) = variable(name).filter(|_| !env.iter().any(|(known, _)| known == name)) {
            env.push((name.to_owned(), Template(vec![Piece::Text(value)])));
        }
    }
    if command.iter().chain(env.iter().map(|(_, value)| value)).all(|text| text.places().next().is_none()) {
        wrong(
            "the service is not told where to connect; for example, set DATABASE_URL = \"${database.url}\" \
             in [service.env]"
                .into(),
        );
    }
    if !(1..=600).contains(&service.time_limit_seconds) {
        wrong(format!("service.time_limit_seconds is {}; use 1 to 600", service.time_limit_seconds));
    }
    if !(1..=5).contains(&service.retries) {
        wrong(format!("service.retries is {}; use 1 to 5", service.retries));
    }

    let setup: Vec<PathBuf> = file.database.setup.iter().map(|path| folder.join(path)).collect();
    for path in setup.iter().filter(|path| !path.is_file()) {
        wrong(format!("database.setup: {} is not a file", path.display()));
    }

    let mut names = HashSet::new();
    for api in &file.apis {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if api.name.is_empty() || !api.name.chars().all(plain) {
            wrong(format!("the api name '{}' may contain only letters, digits, - and _", api.name));
        }
        if !names.insert(api.name.as_str()) {
            wrong(format!("there are two apis named '{}'", api.name));
        }
        if api.routes.is_empty() {
            wrong(format!("the api '{}' has no [[api.route]]", api.name));
        }
        if api.key_header.is_empty() || !api.key_header.chars().all(plain) {
            wrong(format!("the api '{}' has an impossible key_header '{}'", api.name, api.key_header));
        }
        check_routes(api, &mut wrong);
    }

    if file.invariants.is_empty() {
        wrong("there is no [[invariant]], so nothing could ever fail".into());
    }
    let mut names = HashSet::new();
    for invariant in &file.invariants {
        if invariant.name.trim().is_empty() || invariant.sql.trim().is_empty() {
            wrong("an [[invariant]] needs a name and sql".into());
        }
        if !names.insert(invariant.name.as_str()) {
            wrong(format!("there are two invariants named '{}'", invariant.name));
        }
    }

    Project {
        name: file.name,
        folder: folder.to_owned(),
        command,
        service_folder,
        env,
        time_limit: Duration::from_secs(service.time_limit_seconds),
        retries: service.retries,
        setup,
        apis: file.apis.into_iter().map(api_spec).collect(),
        invariants: file.invariants.into_iter().map(|i| Invariant { name: i.name, sql: i.sql }).collect(),
    }
}

fn check_routes(api: &Api, wrong: &mut impl FnMut(String)) {
    let mut seen = HashSet::new();
    for route in &api.routes {
        let shown = format!("{} {} of the api '{}'", route.method, route.path, api.name);
        if route.method.is_empty() || !route.method.chars().all(|c| c.is_ascii_uppercase()) {
            wrong(format!("{shown}: write the method in capital letters, such as POST"));
        }
        if !route.path.starts_with('/') || route.path.contains(['?', '#', ' ']) {
            wrong(format!("{shown}: the path starts with / and has no query"));
        }
        for part in route.path.split('/').filter(|part| part.contains(['{', '}'])) {
            let inner = part.strip_prefix('{').and_then(|p| p.strip_suffix('}'));
            if inner.is_none_or(|name| name.is_empty() || name.contains(['{', '}'])) {
                wrong(format!("{shown}: '{part}' must be a whole part in braces, such as {{id}}"));
            }
        }
        if !(200..=599).contains(&route.status) {
            wrong(format!("{shown}: status {} is not between 200 and 599", route.status));
        }
        if route.effect == Some(true) && route.status >= 400 {
            wrong(format!("{shown}: a request that is refused with {} has no effect", route.status));
        }
        if !seen.insert((route.method.as_str(), route.path.as_str())) {
            wrong(format!("{shown} is there twice"));
        }
    }
}

fn api_spec(api: Api) -> ApiSpec {
    let routes = api.routes.into_iter().map(|route| RouteSpec {
        effect: route.effect.unwrap_or(!matches!(route.method.as_str(), "GET" | "HEAD")),
        method: route.method,
        path: route.path,
        status: route.status,
        response: route.response,
        idempotency: route.idempotency,
    });
    ApiSpec { routes: routes.collect(), name: api.name, key_header: api.key_header }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
        name = "checkout"
        [service]
        command = ["node", "worker.js"]
        [service.env]
        DATABASE_URL = "${database.url}?a=1"
        BANK = "${api.bank.url}/v1"
        PRICE = "$${x}"
        [[api]]
        name = "bank"
        [[api.route]]
        method = "POST"
        path = "/v1/charges/{id}"
        [[api.route]]
        method = "GET"
        path = "/v1/charges"
        [[invariant]]
        name = "one charge"
        sql = "SELECT 1"
    "#;

    fn parse(text: &str) -> Result<Project, ProjectError> {
        let variable = |name: &str| (name == "PATH").then(|| "/bin".to_owned());
        Project::parse(text, Path::new("crashwalk.toml"), Path::new("/"), &variable)
    }

    #[test]
    fn a_good_file_gets_its_defaults() {
        let project = parse(GOOD).unwrap();
        assert_eq!((project.time_limit.as_secs(), project.retries), (15, 1));
        let bank = &project.apis[0];
        assert_eq!(bank.key_header, "Idempotency-Key");
        assert_eq!((bank.routes[0].status, bank.routes[0].effect, bank.routes[1].effect), (200, true, false));
        let env: Vec<(String, String)> =
            project.env.iter().map(|(name, value)| (name.clone(), value.fill(|place| format!("<{place}>")))).collect();
        let expected = [
            ("BANK", "<api.bank.url>/v1"),
            ("DATABASE_URL", "<database.url>?a=1"),
            ("PRICE", "${x}"),
            ("PATH", "/bin"),
        ];
        assert_eq!(env, expected.map(|(a, b)| (a.to_owned(), b.to_owned())));
    }

    /// Change the good file and return the complaint.
    fn complaint(from: &str, to: &str) -> String {
        assert!(GOOD.contains(from), "{from}");
        parse(&GOOD.replacen(from, to, 1)).unwrap_err().to_string()
    }

    #[test]
    fn mistakes_are_named() {
        for (from, to, expected) in [
            ("name = \"checkout\"", "name = \"checkout\"\ncolour = 1", "unknown field `colour`"),
            ("[service]", "[service]\ntimelimit = 3", "unknown field `timelimit`"),
            ("[service]", "[service]\ntime_limit_seconds = 0", "use 1 to 600"),
            ("[service]", "[service]\nretries = 9", "use 1 to 5"),
            ("[service]", "[service]\nfolder = \"no/such\"", "is not a folder"),
            ("[service]", "[service]\npass = [\"NOPE\"]", "NOPE is not set"),
            ("[\"node\", \"worker.js\"]", "[]", "service.command is empty"),
            ("[\"node\", \"worker.js\"]", "\"node\"", "expected a sequence"),
            ("${api.bank.url}", "${api.bnk.url}", "${api.bnk.url} is unknown"),
            ("${api.bank.url}", "${api.bank.url", "without a }"),
            ("PRICE", "CRASHWALK_RUN", "reserved"),
            ("name = \"bank\"", "name = \"my bank\"", "only letters"),
            ("\"POST\"", "\"post\"", "capital letters"),
            ("/{id}", "/x{id}", "whole part in braces"),
            ("\"/v1/charges\"", "\"v1\"", "starts with /"),
            ("path = \"/v1/charges\"", "path = \"/v1/charges\"\nstatus = 99", "between 200 and 599"),
            ("path = \"/v1/charges\"", "path = \"/v1/charges\"\nidempotency = \"maybe\"", "unknown variant `maybe`"),
            ("sql = \"SELECT 1\"", "sql = \" \"", "needs a name and sql"),
            ("[service.env]", "[database]\nsetup = [\"no.sql\"]\n[service.env]", "no.sql is not a file"),
        ] {
            let text = complaint(from, to);
            assert!(text.contains(expected), "{to}: {text}");
        }
    }

    #[test]
    fn all_mistakes_are_reported_together() {
        let text = "name = ''\n[service]\ncommand = ['x']\nretries = 0";
        let ProjectError::Mistakes(_, mistakes) = parse(text).unwrap_err() else {
            panic!("not a list");
        };
        assert_eq!(mistakes.len(), 4, "{mistakes:?}");
    }
}
