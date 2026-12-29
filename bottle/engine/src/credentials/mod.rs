//! Credentials a bottle never holds: which it may spend, where, and on what. bottle serve attaches them
//! to its requests to the hosts their features name (serve/credentials), as said here.
//!
//! A feature declares which hosts its credential belongs to (features.rs's doc says how). It's read
//! when a bottle is bound, from its properties file's line for the host, else the Keychain, and goes
//! no further than bottle serve.
//!
//! The credential goes only on a request that asks for it: one that presents the stand-in, the fake
//! token a tool in the bottle was given, as the header's token, or as the password of Basic
//! credentials (how git sends what a credential helper gave it), or where a rewrite says (another
//! header, or a JSON body's field). Such a request gets the real one in the same form; any other goes
//! on as the bottle sent it. What the credential may be spent on is said by route: a request on one
//! of forbid's never leaves, with the credential or without; when there are allow routes, the
//! credential goes only on those (and rewrites'), and a request on another that presents the
//! stand-in is refused, saying why, to whoever reads it: often an agent.
//!
//! So a request is judged in two steps (Injection::judge, then Judged::given), as its body is read only
//! if a rewrite says the stand-in may be there. Then it's refused, or sent on with what's Given.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;

use serde_json::Value;

use crate::auth::{self, STANDIN, destination};
use crate::features::{self, Credential, Rewrite};
use crate::routes::Route;

mod encoding;

pub use encoding::base64_decode;
use encoding::{base64, fnmatch};

/// Headers a proxy or load balancer sets to tell the server where a request came from, what it was
/// for, or which method it is: on a request carrying a credential they could make the server (or
/// one in front of it) route or read it as something else, so they're dropped, as Host is replaced.
const ROUTING_HEADERS: [&str; 17] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-server",
    "x-forwarded-scheme",
    "x-forwarded-ssl",
    "x-real-ip",
    "x-original-url",
    "x-rewrite-url",
    "x-original-host",
    "x-host",
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];
/// Methods a server answers by echoing the request back, credential included.
const ECHOING_METHODS: [&str; 2] = ["TRACE", "TRACK"];

/// A credential bottle serve attaches on a bottle's behalf, for one host.
#[derive(Clone)]
pub struct Injection {
    /// A pattern, e.g. "teamcity.corp.example.com" or "*.example.com".
    pub host: String,
    pub port: u16,
    pub header: String,
    /// The whole header value, credential included.
    pub value: String,
    /// What a request presents to be given the credential.
    pub standin: String,
    /// The bare credential, for Basic and rewrites.
    pub credential: String,
    pub rewrites: Vec<Rewrite>,
    pub forbid: Vec<Route>,
    pub allow: Vec<Route>,
    /// Whose credential it is, as a refusal names it.
    pub feature: String,
}

impl Injection {
    pub fn matches(&self, host: &str, port: u16) -> bool {
        port == self.port && fnmatch(&host.to_lowercase(), &self.host.to_lowercase())
    }

    /// Whether a request for `path` (canonical) is never sent to this host.
    fn forbids(&self, method: &str, path: &str) -> bool {
        crate::routes::forbids(&self.forbid, method, path)
    }

    fn named(&self) -> String {
        if self.feature.is_empty() {
            "credential".into()
        } else {
            format!("{} credential", self.feature)
        }
    }

    /// Whether the credential may go on a request for `path` (canonical).
    fn allows(&self, method: &str, path: &str) -> bool {
        let rewritten: Vec<Route> = self.rewrites.iter().map(|w| w.route.clone()).collect();
        crate::routes::allows(&self.allow, &rewritten, method, path)
    }

    /// The value to send in place of `presented`, this injection's header as the bottle sent it;
    /// None to leave it.
    fn replacing(&self, presented: &str) -> Option<String> {
        if self.standin.is_empty() {
            return None;
        }
        let presented = presented.trim();
        let (scheme, token) = presented.split_once(' ').unwrap_or((presented, ""));
        if self.standin == scheme || self.standin == token.trim() {
            return Some(self.value.clone());
        }
        if scheme.eq_ignore_ascii_case("basic")
            && !self.credential.is_empty()
            && self.header.eq_ignore_ascii_case("authorization")
        {
            let decoded = base64_decode(token.trim())?;
            let decoded = String::from_utf8(decoded).ok()?;
            let (user, password) = decoded.split_once(':').unwrap_or((&decoded, ""));
            if password == self.standin {
                return Some(format!(
                    "Basic {}",
                    base64(format!("{user}:{}", self.credential).as_bytes(), true)
                ));
            }
        }
        None
    }
}

/// Whether `rewrite` finds the stand-in in `value`, in its encoding.
fn presents(rewrite: &Rewrite, value: &str, standin: &str) -> bool {
    if standin.is_empty() {
        return false;
    }
    if rewrite.encoding == features::BASE64 {
        value.trim().trim_end_matches('=') == base64(standin.as_bytes(), false)
    } else {
        value.trim() == standin
    }
}

fn encoded(rewrite: &Rewrite, value: &str) -> String {
    if rewrite.encoding == features::BASE64 {
        base64(value.as_bytes(), false)
    } else {
        value.to_string()
    }
}

/// Without the credential, which nothing should print.
impl fmt::Debug for Injection {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Injection")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("header", &self.header)
            .field("feature", &self.feature)
            .finish_non_exhaustive()
    }
}

// --- a request --------------------------------------------------------------------

/// Why a request isn't sent on.
#[derive(Debug)]
pub enum Refusal {
    /// The host would answer with what it was sent, credential and all.
    Echoing,
    /// Its path is one no server should be asked for.
    BadPath,
    /// Its route is one the feature forbids. Why, for whoever reads it: often an agent.
    Forbidden(String),
    /// It presents the stand-in on a route the feature doesn't allow. Why, as Forbidden's.
    NotAllowed(String),
}

/// A route's refusal, as it's said to whoever reads it.
fn policy(why: String) -> String {
    format!(
        "{why} This is the bottle's policy, not an outage or a bug: don't retry the request, or look for another \
         way to make it. If your task needs this route, stop and tell the user which request was refused and why \
         you need it: only they can allow it."
    )
}

/// A request that isn't forbidden, and where it presents the stand-in, but for its body.
pub struct Judged<'a> {
    injection: &'a Injection,
    /// How a refusal names it: its method, its path, and its host.
    asked: String,
    method: &'a str,
    route: String,
    /// The value of the injection's own header, with the credential.
    value: Option<String>,
    /// The other headers with the credential, by lowercase name: each its own name, and its value.
    rewritten: BTreeMap<String, (String, String)>,
    /// The rewrites of its body.
    fields: Vec<&'a Rewrite>,
}

/// What's sent on in place of what the bottle sent, the credential in it: not to be printed.
pub struct Given {
    /// The headers dropped, by lowercase name.
    pub dropped: Vec<String>,
    /// The headers put in.
    pub set: Vec<(String, String)>,
    /// Its body, if it was read.
    pub body: Option<Vec<u8>>,
    /// Whether the credential is in it.
    pub injected: bool,
}

impl Injection {
    /// Judges a request to `host`, one of this injection's, for `path` (as it was sent), with
    /// `headers` (by lowercase name, each as often as it was sent).
    pub fn judge<'a>(
        &'a self,
        host: &str,
        method: &'a str,
        path: &str,
        headers: &[(String, String)],
    ) -> Result<Judged<'a>, Refusal> {
        if ECHOING_METHODS.contains(&method.to_uppercase().as_str()) {
            return Err(Refusal::Echoing);
        }
        let route = crate::routes::canonical(path).ok_or(Refusal::BadPath)?;
        let asked = format!("{method} {path} on {host}");
        if self.forbids(method, &route) {
            return Err(Refusal::Forbidden(policy(format!(
                "bottle refused {asked}: the {}'s feature forbids this route, with the credential or without.",
                self.named()
            ))));
        }
        let values_of = |wanted: &str| {
            let wanted = wanted.to_lowercase();
            headers
                .iter()
                .filter(move |(name, _)| *name == wanted)
                .map(|(_, value)| value.as_str())
        };
        // The credential, if the bottle presented the stand-in under this name.
        let value = values_of(&self.header).find_map(|v| self.replacing(v));
        // And where else this route's tool presents it.
        let rewrites: Vec<&Rewrite> = if self.credential.is_empty() {
            vec![]
        } else {
            self.rewrites
                .iter()
                .filter(|r| r.route.matches(method, &route))
                .collect()
        };
        let mut rewritten = BTreeMap::new();
        for r in rewrites.iter().filter(|r| !r.header.is_empty()) {
            if values_of(&r.header).any(|v| presents(r, v, &self.standin)) {
                rewritten.insert(
                    r.header.to_lowercase(),
                    (r.header.clone(), encoded(r, &self.credential)),
                );
            }
        }
        Ok(Judged {
            injection: self,
            asked,
            method,
            route,
            value,
            rewritten,
            fields: rewrites
                .into_iter()
                .filter(|r| !r.json.is_empty())
                .collect(),
        })
    }
}

impl Judged<'_> {
    /// Whether its body must be read, as the stand-in may be in it.
    pub fn reads_body(&self) -> bool {
        !self.fields.is_empty()
    }

    /// What's sent on, given its `body` if that was read.
    pub fn given(self, body: Option<Vec<u8>>) -> Result<Given, Refusal> {
        let (body, in_body) = match body {
            Some(read) => {
                let (with, did) = json_with_credential(&read, &self.fields, self.injection);
                (Some(with), did)
            }
            None => (None, false),
        };
        let injected = self.value.is_some() || !self.rewritten.is_empty() || in_body;
        if injected && !self.injection.allows(self.method, &self.route) {
            return Err(Refusal::NotAllowed(policy(format!(
                "bottle refused {}: the {} goes only on the routes its feature allows, and this isn't one of them.",
                self.asked,
                self.injection.named()
            ))));
        }
        // The routing headers go whether it carries the credential or not, so nothing else differs
        // between the requests that do and those that don't.
        let mut dropped: Vec<String> = ROUTING_HEADERS.iter().map(|s| s.to_string()).collect();
        if self.value.is_some() {
            dropped.push(self.injection.header.to_lowercase());
        }
        dropped.extend(self.rewritten.keys().cloned());
        let mut set: Vec<(String, String)> = self.rewritten.into_values().collect();
        set.extend(self.value.map(|v| (self.injection.header.clone(), v)));
        Ok(Given {
            dropped,
            set,
            body,
            injected,
        })
    }
}

/// `body` with the credential in each rewrite's field that holds the stand-in, and whether one did:
/// only a JSON object's own fields, and only one that is exactly the stand-in.
fn json_with_credential(
    body: &[u8],
    rewrites: &[&Rewrite],
    injection: &Injection,
) -> (Vec<u8>, bool) {
    let Ok(Value::Object(mut document)) = serde_json::from_slice::<Value>(body) else {
        return (body.to_vec(), false);
    };
    let mut any = false;
    for r in rewrites {
        if let Some(Value::String(v)) = document.get(&r.json)
            && presents(r, v, &injection.standin)
        {
            document.insert(r.json.clone(), encoded(r, &injection.credential).into());
            any = true;
        }
    }
    if any {
        (serde_json::to_vec(&Value::Object(document)).unwrap(), true)
    } else {
        (body.to_vec(), false)
    }
}

/// Whether a credential's host may be reached at `ip`: anywhere but this machine itself and its
/// link. A private address is expected: naming the host is what configuring the credential means.
pub fn reachable(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_loopback() || v4.is_link_local() || v4.is_multicast() || v4.is_unspecified())
        }
        IpAddr::V6(v6) => {
            !(v6.is_loopback()
                || v6.is_multicast()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

// --- reading credentials ----------------------------------------------------------

/// What's attached to `host` for `credential`: its properties file's line for the host (by the
/// host, or a URL of it; a host with a port its host:port line, else its bare host's), else the
/// Keychain's (`keychain`).
fn value_for(
    credential: &Credential,
    host: &str,
    keychain: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    match auth::from_properties(credential, host)? {
        Some(value) => Ok(Some(value)),
        None => Ok(keychain(&credential.name)),
    }
}

/// What bottle serve attaches for a bottle with these features: one per injected credential's host.
/// A credential that isn't logged in is left out (the bottle then reaches the host
/// unauthenticated, and the server says so); two credentials claiming a host is a mistake in the
/// features, refused rather than resolved arbitrarily.
pub fn injections_for(
    specs: &[String],
    keychain: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<Injection>, String> {
    let mut credentials = Vec::new();
    for feature in features::resolve(specs)? {
        credentials.extend(feature.resolved_credentials()?);
    }
    injections_of(credentials, keychain)
}

/// What's attached for `credentials`, their values from their properties files or `keychain`.
fn injections_of(
    credentials: Vec<Credential>,
    keychain: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<Injection>, String> {
    let mut claimed: BTreeMap<String, String> = BTreeMap::new();
    let mut injections = Vec::new();
    for credential in credentials {
        for host in &credential.inject.hosts {
            let owner = claimed
                .entry(host.to_lowercase())
                .or_insert_with(|| credential.name.clone());
            if *owner != credential.name {
                return Err(format!(
                    "credentials {} and {} both claim {host}",
                    crate::quoted(owner),
                    crate::quoted(&credential.name)
                ));
            }
        }
        for host in &credential.inject.hosts {
            let Some(value) = value_for(&credential, host, keychain)? else {
                continue;
            };
            let (pattern, port) = destination(host)?;
            injections.push(Injection {
                host: pattern,
                port,
                header: credential.inject.header.clone(),
                value: credential
                    .inject
                    .value
                    .replace(features::CREDENTIAL_PLACEHOLDER, &value),
                standin: STANDIN.into(),
                credential: value,
                rewrites: credential.inject.rewrites.clone(),
                forbid: credential.inject.forbid.clone(),
                allow: credential.inject.allow.clone(),
                feature: credential.name.clone(),
            });
        }
    }
    Ok(injections)
}

#[cfg(test)]
mod tests {
    use super::encoding::{base64, base64_decode};
    use super::*;

    fn injection() -> Injection {
        Injection {
            host: "*.example.com".into(),
            port: 443,
            header: "Authorization".into(),
            value: "Bearer real".into(),
            standin: STANDIN.into(),
            credential: "real".into(),
            rewrites: vec![],
            forbid: vec![Route::parse("POST /api/auth/token").unwrap()],
            allow: vec![],
            feature: "x".into(),
        }
    }

    #[test]
    fn the_stand_in_is_replaced_as_a_token_or_a_basic_password() {
        let i = injection();
        assert_eq!(
            i.replacing(&format!("Bearer {STANDIN}")).as_deref(),
            Some("Bearer real")
        );
        let basic = base64(format!("x-access-token:{STANDIN}").as_bytes(), true);
        assert_eq!(
            i.replacing(&format!("Basic {basic}")),
            Some(format!("Basic {}", base64(b"x-access-token:real", true)))
        );
        assert_eq!(i.replacing("Bearer something-else"), None);
        assert!(i.matches("API.example.com", 443) && !i.matches("example.org", 443));
    }

    #[test]
    fn a_forbidden_route_is_forbidden_with_an_extension_too() {
        let i = injection();
        assert!(i.forbids("POST", "/api/auth/token"));
        assert!(i.forbids("post", "/api/auth/token.json"));
        assert!(!i.forbids("GET", "/api/auth/token"));
    }

    fn headers(given: &[(&str, &str)]) -> Vec<(String, String)> {
        given
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_request_gets_the_credential_where_it_presents_the_stand_in_and_is_allowed() {
        let mut i = injection();
        i.allow = vec![Route::parse("GET /api/**").unwrap()];
        let presents = headers(&[("authorization", &format!(" Bearer {STANDIN}"))]);
        let judged = i
            .judge("a.example.com", "GET", "/api/x", &presents)
            .unwrap();
        assert!(!judged.reads_body());
        let given = judged.given(None).unwrap();
        assert_eq!(given.set, headers(&[("Authorization", "Bearer real")]));
        assert!(given.injected && given.dropped.contains(&"authorization".to_string()));
        assert!(given.dropped.contains(&"x-forwarded-host".to_string()));
        // Elsewhere it's refused if it presents the stand-in, and else goes as it is.
        let judge = |headers| {
            i.judge("a.example.com", "GET", "/other", headers)
                .unwrap()
                .given(None)
        };
        let refused = judge(&presents).err().unwrap();
        assert!(
            matches!(&refused, Refusal::NotAllowed(why) if why.contains("GET /other on a.example.com")),
            "{refused:?}"
        );
        let own = headers(&[("authorization", " Bearer mine")]);
        let given = judge(&own).unwrap();
        assert!(!given.injected && given.set.is_empty());
        assert!(!given.dropped.contains(&"authorization".to_string()));
    }

    #[test]
    fn what_never_leaves() {
        let i = injection();
        let refused = |method, path| i.judge("a.example.com", method, path, &[]).err();
        assert!(matches!(refused("trace", "/"), Some(Refusal::Echoing)));
        assert!(matches!(refused("GET", "/\u{1}"), Some(Refusal::BadPath)));
        assert!(matches!(
            refused("POST", "/api/x/../auth/%74oken"),
            Some(Refusal::Forbidden(_))
        ));
        assert!(refused("GET", "/api/auth/token").is_none());
    }

    #[test]
    fn a_body_is_read_only_where_a_rewrite_says() {
        let mut i = injection();
        i.rewrites = vec![Rewrite {
            route: Route::parse("POST /publish").unwrap(),
            header: String::new(),
            json: "key".into(),
            encoding: String::new(),
        }];
        let judged = i.judge("a.example.com", "POST", "/publish", &[]).unwrap();
        assert!(judged.reads_body());
        let body = format!("{{\"key\":\"{STANDIN}\"}}").into_bytes();
        let given = judged.given(Some(body)).unwrap();
        assert_eq!(given.body.unwrap(), b"{\"key\":\"real\"}");
        assert!(given.injected);
        assert!(
            !i.judge("a.example.com", "POST", "/", &[])
                .unwrap()
                .reads_body()
        );
    }

    #[test]
    fn a_credential_isnt_printed() {
        let mut i = injection();
        (i.value, i.credential) = ("Bearer s3cret".into(), "s3cret".into());
        let printed = format!("{i:?}");
        assert!(
            printed.contains("*.example.com") && !printed.contains("s3cret"),
            "{printed}"
        );
    }

    #[test]
    fn base64_both_ways_and_properties() {
        assert_eq!(base64(b"ab", true), "YWI=");
        assert_eq!(base64(b"ab", false), "YWI");
        assert_eq!(base64_decode("YWI=").unwrap(), b"ab");
        let dir = std::env::temp_dir().join(format!("props-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("keys.properties");
        std::fs::write(&file, "# c\nhttps\\://ge.example.com=one\nplain:two\n").unwrap();
        let read = auth::read_properties(file.to_str().unwrap()).unwrap();
        assert_eq!(read["https://ge.example.com"], "one");
        assert_eq!(read["plain"], "two");
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            destination("a.example.com:8443").unwrap(),
            ("a.example.com".into(), 8443)
        );
        assert!(destination("a:x").is_err());
    }

    fn credentials(specs: &[&str]) -> Vec<Credential> {
        let specs: Vec<String> = specs.iter().map(|s| s.to_string()).collect();
        let mut credentials = Vec::new();
        for feature in features::resolve(&specs).unwrap() {
            credentials.extend(feature.resolved_credentials().unwrap());
        }
        credentials
    }

    fn logged_in(value: &'static str) -> impl Fn(&str) -> Option<String> {
        move |_| Some(value.to_string())
    }

    fn logged_out(_: &str) -> Option<String> {
        None
    }

    const TEAMCITY: [&str; 2] = ["teamcity:server=https://ci.corp.example.com", "tools"];

    #[test]
    fn only_the_bottles_features_are_injected() {
        let [claude] =
            &injections_of(credentials(&["claude", "tools"]), &logged_in("tok")).unwrap()[..]
        else {
            panic!("one injection")
        };
        assert_eq!(
            (claude.host.as_str(), claude.value.as_str()),
            ("api.anthropic.com", "Bearer tok")
        );
        assert!(
            injections_of(credentials(&["tools"]), &logged_in("tok"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_proxy_gets_the_real_one_in_place_of_the_stand_in() {
        let [i] = &injections_of(credentials(&TEAMCITY), &logged_in("tc-token")).unwrap()[..]
        else {
            panic!("one injection")
        };
        assert_eq!(
            (i.host.as_str(), i.port, i.header.as_str(), i.value.as_str()),
            (
                "ci.corp.example.com",
                443,
                "Authorization",
                "Bearer tc-token"
            )
        );
        // Given in place of the stand-in only, and bare for Basic credentials.
        assert_eq!(
            (i.standin.as_str(), i.credential.as_str()),
            (STANDIN, "tc-token")
        );
    }

    #[test]
    fn nothing_is_injected_until_it_is_logged_in() {
        assert!(
            injections_of(credentials(&TEAMCITY), &logged_out)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn one_host_belongs_to_one_credential() {
        let mut both = credentials(&TEAMCITY);
        let mut other = both[0].clone();
        other.name = "other".into();
        both.push(other);
        let error = injections_of(both, &logged_in("tok")).err().unwrap();
        assert!(error.contains("both claim ci.corp.example.com"), "{error}");
    }

    #[test]
    fn a_properties_files_line_for_each_server_else_the_keychain() {
        let dir = std::env::temp_dir().join(format!("keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let keys = dir.join("keys.properties");
        std::fs::write(
            &keys,
            "# written by provisionDevelocityAccessKey\nge.example.com=ge-key\n\
             https://dv.corp.example.com/ = dv-key\nother.example.com\\:8443:port-key\n\
             \n! another comment\nempty.example.com=\n",
        )
        .unwrap();
        let keys = keys.display();
        let values =
            |servers: &str, keychain: &dyn Fn(&str) -> Option<String>| -> Vec<(String, String)> {
                let spec = format!("develocity:server={servers},keyFile={keys}");
                injections_of(credentials(&[&spec]), keychain)
                    .unwrap()
                    .into_iter()
                    .map(|i| (i.host, i.value))
                    .collect()
            };
        let unread = |_: &str| -> Option<String> { panic!("the file has it") };
        let pair = |h: &str, v: &str| (h.to_string(), v.to_string());
        assert_eq!(
            values("https://dv.corp.example.com", &unread),
            [pair("dv.corp.example.com", "Bearer dv-key")]
        );
        assert_eq!(
            values(
                "https://ge.example.com,https://dv.corp.example.com",
                &logged_out
            ),
            [
                pair("ge.example.com", "Bearer ge-key"),
                pair("dv.corp.example.com", "Bearer dv-key")
            ]
        );
        assert_eq!(
            values("other.example.com:8443", &unread),
            [pair("other.example.com", "Bearer port-key")]
        );
        assert_eq!(
            values("https://new.example.com", &logged_in("stored-key")),
            [pair("new.example.com", "Bearer stored-key")]
        );
        assert_eq!(values("https://new.example.com", &logged_out), []);
        // An empty line is no credential: the Keychain's, if any.
        assert_eq!(values("empty.example.com", &logged_out), []);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
