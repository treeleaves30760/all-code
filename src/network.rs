//! Outbound HTTP. The bridge streams, while commands such as update block,
//! but both must make the same trust and proxy decisions, including on redirects.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{NoProxy, Proxy, Url, blocking};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use rustls::{ClientConfig, RootCertStore};

const MAX_BUNDLE: u64 = 4 * 1024 * 1024;
const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "::1"];
const CA_HINT: &str = "TLS certificate has an unknown issuer. Set ALC_CA_BUNDLE or SSL_CERT_FILE to a PEM file containing the issuing CA.";

type Lookup<'a> = dyn Fn(&str) -> Option<OsString> + 'a;

// Environment names lose Windows' case-insensitive lookup when the
// launching shell sends the hub a map. Prefer exact launch overrides.
fn session_vars(
    vars: &BTreeMap<OsString, OsString>,
    case_insensitive: bool,
) -> impl Fn(&str) -> Option<OsString> + '_ {
    move |name| {
        let key = OsStr::new(name);
        if let Some(value) = vars.get(key) {
            return Some(value.clone());
        }
        if case_insensitive {
            return vars
                .iter()
                .find_map(|(k, v)| k.eq_ignore_ascii_case(key).then(|| v.clone()));
        }
        None
    }
}

struct Bundle {
    variable: &'static str,
    path: PathBuf,
    roots: RootCertStore,
}

fn bundle_path(get: &Lookup<'_>) -> Option<(&'static str, PathBuf)> {
    ["ALC_CA_BUNDLE", "SSL_CERT_FILE"]
        .into_iter()
        .find_map(|name| get(name).map(|value| (name, PathBuf::from(value))))
}

fn bundle(get: &Lookup<'_>, cwd: &Path) -> Result<Option<Bundle>> {
    let Some((variable, path)) = bundle_path(get) else {
        return Ok(None);
    };
    ensure!(
        !path.as_os_str().is_empty(),
        "{variable} has an empty CA bundle path"
    );
    let path = cwd.join(path);
    let roots = read_roots(&path)
        .map_err(|error| anyhow::anyhow!("{variable} ({}): {error:#}", path.display()))?;
    Ok(Some(Bundle {
        variable,
        path,
        roots,
    }))
}

fn read_roots(path: &Path) -> Result<RootCertStore> {
    // Reject devices and pipes before open, and bound the read even if the
    // file grows between the metadata check and the read.
    let metadata = path.metadata().context("cannot read CA bundle")?;
    ensure!(metadata.is_file(), "CA bundle must be a regular file");
    let mut pem = Vec::new();
    File::open(path)?
        .take(MAX_BUNDLE + 1)
        .read_to_end(&mut pem)?;
    ensure!(pem.len() as u64 <= MAX_BUNDLE, "CA bundle exceeds 4 MiB");
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&pem) {
        roots
            .add(cert.context("invalid PEM in CA bundle")?)
            .context("invalid certificate in CA bundle")?;
    }
    ensure!(!roots.is_empty(), "CA bundle contains no PEM certificates");
    Ok(roots)
}

/// Different tools prefer different spellings. Keep the first spelling
/// of each host and the order in which the user listed them.
fn exclusions(get: &Lookup<'_>, extra: &[&str]) -> String {
    let upper = get("NO_PROXY").unwrap_or_default();
    let lower = get("no_proxy").unwrap_or_default();
    let upper = upper.to_string_lossy();
    let lower = lower.to_string_lossy();
    let mut seen = HashSet::new();
    [upper.as_ref(), lower.as_ref()]
        .into_iter()
        .chain(extra.iter().copied())
        .flat_map(|list| list.split(','))
        .chain(LOOPBACK)
        .map(str::trim)
        .filter(|host| !host.is_empty() && seen.insert(host.to_ascii_lowercase()))
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn child_exclusions(extra: &[&str]) -> [(&'static str, String); 2] {
    let hosts = exclusions(&|name| env::var_os(name), extra);
    [("NO_PROXY", hosts.clone()), ("no_proxy", hosts)]
}

pub(crate) fn loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if let Some(addr) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return addr.parse::<std::net::Ipv6Addr>().is_ok_and(|ip| {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        });
    }
    matches!(host, "localhost" | "localhost.")
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

struct Proxies {
    rules: Vec<Proxy>,
    cgi: bool,
    // Never retain userinfo or URL paths for the report, even on a parse error.
    hosts: Vec<(&'static str, String)>,
}

fn proxy_url(name: &str, raw: &str) -> Result<Url> {
    let invalid = || anyhow::anyhow!("invalid HTTP(S) proxy in {name}");
    let url = if raw.contains("://") {
        Url::parse(raw)
    } else {
        Url::parse(&format!("http://{raw}"))
    }
    .map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.contains(['\\', '\r', '\n', '\t'])
    {
        return Err(invalid());
    }
    Ok(url)
}

fn proxies(get: &Lookup<'_>) -> Result<Proxies> {
    let mut result = Proxies {
        rules: Vec::new(),
        cgi: get("REQUEST_METHOD").is_some(),
        hosts: Vec::new(),
    };
    let hosts = exclusions(get, &[]);
    // Preserve reqwest's CGI safeguard: a request's Proxy header can be
    // supplied by a stranger as HTTP_PROXY.
    if result.cgi || hosts.split(',').any(|s| s == "*") {
        return Ok(result);
    }
    let bypass = NoProxy::from_string(&format!("{hosts},127.0.0.0/8,localhost.,::ffff:7f00:0/104"));
    // Keep the rules disjoint. An overlapping ALL_PROXY rule could supply
    // its credentials to a different HTTP proxy that takes none.
    for (scheme, names) in [
        ("http", ["HTTP_PROXY", "http_proxy"]),
        ("https", ["HTTPS_PROXY", "https_proxy"]),
    ] {
        let Some((name, value)) = names
            .into_iter()
            .chain(["ALL_PROXY", "all_proxy"])
            .find_map(|name| {
                get(name)
                    .filter(|s| !s.is_empty())
                    .map(|value| (name, value))
            })
        else {
            continue;
        };
        let url = proxy_url(name, &value.to_string_lossy())?;
        if !result.hosts.iter().any(|(known, _)| *known == name) {
            let host = url.host_str().expect("validated proxy host");
            let port = url.port_or_known_default().expect("HTTP(S) proxy");
            result.hosts.push((name, format!("{host}:{port}")));
        }
        let rule = if scheme == "http" {
            Proxy::http(url)
        } else {
            Proxy::https(url)
        }?;
        result.rules.push(rule.no_proxy(bypass.clone()));
    }
    Ok(result)
}

/// Only public release assets need a second origin. Account headers can
/// survive a cross-origin redirect even when Authorization is stripped.
pub(crate) enum Redirects {
    Never,
    ReleaseAsset,
}

pub(crate) struct Network {
    bundle: Option<Bundle>,
    proxies: Proxies,
}

impl Network {
    pub(crate) fn current() -> Result<Self> {
        Self::load(&|name| env::var_os(name), Path::new(""))
    }

    pub(crate) fn for_session(vars: &BTreeMap<OsString, OsString>, cwd: &Path) -> Result<Self> {
        Self::load(&session_vars(vars, cfg!(windows)), cwd)
    }

    fn load(get: &Lookup<'_>, cwd: &Path) -> Result<Self> {
        Ok(Self {
            bundle: bundle(get, cwd)?,
            proxies: proxies(get)?,
        })
    }

    fn roots(&self) -> RootCertStore {
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if let Some(bundle) = &self.bundle {
            roots.extend(bundle.roots.roots.iter().cloned());
        }
        roots
    }

    fn tls(&self) -> ClientConfig {
        let mut tls = ClientConfig::builder()
            .with_root_certificates(self.roots())
            .with_no_client_auth();
        // A preconfigured client skips reqwest's normal HTTP/1.1 negotiation.
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        tls
    }

    fn builder(&self) -> reqwest::ClientBuilder {
        // Turn off automatic discovery even with no active rules: it would
        // otherwise re-read the hub's environment and lose our exclusions.
        let mut builder = reqwest::Client::builder()
            .use_preconfigured_tls(self.tls())
            .no_proxy();
        for proxy in &self.proxies.rules {
            builder = builder.proxy(proxy.clone());
        }
        builder
    }

    pub(crate) fn blocking(
        &self,
        timeout: Duration,
        connect: Option<Duration>,
        redirects: Redirects,
    ) -> Result<blocking::Client> {
        let policy = match redirects {
            Redirects::Never => reqwest::redirect::Policy::none(),
            Redirects::ReleaseAsset => reqwest::redirect::Policy::limited(10),
        };
        // Keep the total deadline on the async request as well as the blocking
        // wait. A peer dribbling bytes must not extend a download indefinitely.
        let builder = self.builder().redirect(policy).timeout(timeout);
        let mut builder = blocking::ClientBuilder::from(builder).timeout(timeout);
        if let Some(connect) = connect {
            builder = builder.connect_timeout(connect);
        }
        Ok(builder.build()?)
    }

    pub(crate) fn client(
        &self,
        configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> Result<Http> {
        Ok(Http {
            client: configure(self.builder()).build()?,
            extra_roots: self.bundle.is_some(),
        })
    }
}

pub(crate) struct Http {
    pub client: reqwest::Client,
    extra_roots: bool,
}

impl Http {
    pub(crate) fn hint(&self, error: &reqwest::Error) -> Option<&'static str> {
        issuer_hint(error, self.extra_roots)
    }

    pub(crate) fn describe(&self, error: reqwest::Error) -> String {
        if let Some(hint) = self.hint(&error) {
            return hint.to_owned();
        }
        // The URL may carry a provider key. The useful part, e.g. a DNS
        // error or a connection refusal, lives below the request error.
        format!("{:#}", anyhow::Error::new(error.without_url()))
    }

    #[cfg(test)]
    pub(crate) fn local() -> Self {
        Self {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            extra_roots: false,
        }
    }
}

fn issuer_hint(mut error: &(dyn Error + 'static), extra_roots: bool) -> Option<&'static str> {
    if extra_roots {
        return None;
    }
    loop {
        if matches!(
            error.downcast_ref::<rustls::Error>(),
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer
            ))
        ) {
            return Some(CA_HINT);
        }
        // io::Error::source skips the wrapped error itself. For tokio-rustls
        // that very error holds the certificate failure.
        error = match error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
        {
            Some(inner) => inner,
            None => error.source()?,
        };
    }
}

pub(crate) fn send(request: blocking::RequestBuilder) -> Result<blocking::Response> {
    request.send().map_err(|error| {
        match issuer_hint(&error, bundle_path(&|name| env::var_os(name)).is_some()) {
            Some(hint) => anyhow::anyhow!(hint),
            None => error.without_url().into(),
        }
    })
}

fn read(response: blocking::Response, limit: u64) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    response.take(limit + 1).read_to_end(&mut body)?;
    ensure!(body.len() as u64 <= limit, "response exceeds {limit} bytes");
    Ok(body)
}

pub(crate) fn read_text(response: blocking::Response, limit: u64) -> Result<String> {
    Ok(String::from_utf8(read(response, limit)?)?)
}

pub(crate) fn download(
    url: &str,
    timeout: Duration,
    limit: u64,
    headers: &[(&str, &str)],
    redirects: Redirects,
) -> Result<Vec<u8>> {
    let mut request = Network::current()?
        .blocking(timeout, None, redirects)?
        .get(url)
        .header("User-Agent", concat!("alc/", env!("CARGO_PKG_VERSION")));
    for &(name, value) in headers {
        request = request.header(name, value);
    }
    let response = send(request).with_context(|| format!("GET {url} failed"))?;
    ensure!(
        response.status().is_success(),
        "GET {url} returned {}",
        response.status()
    );
    read(response, limit).with_context(|| format!("could not read {url}"))
}

/// Only plain HTTP to loopback needs the local resolver's fast refusal.
/// Disallow redirects there so that client can never leave the machine.
pub(crate) fn probe(
    url: &str,
    key: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Result<(u16, Vec<u8>)> {
    probe_with(url, key, body, Network::current)
}

fn probe_with(
    url: &str,
    key: Option<&str>,
    body: Option<&serde_json::Value>,
    network: impl FnOnce() -> Result<Network>,
) -> Result<(u16, Vec<u8>)> {
    const TIMEOUT: Duration = Duration::from_millis(1500);
    const LIMIT: u64 = 10 * 1024 * 1024;

    let url = Url::parse(url)?;
    if url.scheme() == "http" && loopback(&url) {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        let agent = crate::local_net::http_agent(config);
        let mut response = if let Some(body) = body {
            let mut request = agent
                .post(url.as_str())
                .header("Content-Type", "application/json");
            if let Some(key) = key {
                request = request.header("Authorization", format!("Bearer {key}"));
            }
            request.send(body.to_string().as_bytes())?
        } else {
            let mut request = agent.get(url.as_str());
            if let Some(key) = key {
                request = request.header("Authorization", format!("Bearer {key}"));
            }
            request.call()?
        };
        let status = response.status().as_u16();
        if !response.status().is_success() {
            return Ok((status, Vec::new()));
        }
        return Ok((
            status,
            response
                .body_mut()
                .with_config()
                .limit(LIMIT)
                .read_to_vec()?,
        ));
    }
    // A local HTTPS endpoint must not be able to forward a probe off-machine.
    let client = network()?.blocking(TIMEOUT, None, Redirects::Never)?;
    let mut request = match body {
        Some(body) => client.post(url).json(body),
        None => client.get(url),
    };
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = send(request)?;
    let status = response.status().as_u16();
    if !response.status().is_success() {
        return Ok((status, Vec::new()));
    }
    Ok((status, read(response, LIMIT)?))
}

pub(crate) fn report() -> Vec<(&'static str, Result<String>)> {
    report_for(&|name| env::var_os(name), cfg!(windows))
}

fn report_for(get: &Lookup<'_>, case_insensitive: bool) -> Vec<(&'static str, Result<String>)> {
    let ca = bundle(get, Path::new("")).map(|bundle| match bundle {
        None => "built-in roots only".to_owned(),
        Some(bundle) => {
            let count = bundle.roots.len();
            let suffix = if count == 1 { "" } else { "s" };
            format!(
                "{} = {} ({count} certificate{suffix} added)",
                bundle.variable,
                bundle.path.display()
            )
        }
    });
    let mut rows = vec![("CA bundle", ca)];
    match proxies(get) {
        Err(error) => rows.push(("Proxy", Err(error))),
        Ok(proxies) if proxies.cgi => rows.push((
            "Proxy",
            Ok("ignored because REQUEST_METHOD is set".to_owned()),
        )),
        Ok(proxies) if proxies.hosts.is_empty() => rows.push(("Proxy", Ok("none".to_owned()))),
        Ok(proxies) => rows.extend(
            proxies
                .hosts
                .into_iter()
                .map(|(name, host)| (name, Ok(host))),
        ),
    }
    // On Windows both spellings read the same variable. Equal values on
    // Unix can still come from two independently configured variables.
    let names: &[&str] = if case_insensitive {
        &["NO_PROXY"]
    } else {
        &["NO_PROXY", "no_proxy"]
    };
    let sources: Vec<_> = names
        .iter()
        .copied()
        .filter(|name| get(name).is_some_and(|s| !s.is_empty()))
        .collect();
    let source = if sources.is_empty() {
        "automatic".to_owned()
    } else {
        format!("automatic, merged with {}", sources.join(" and "))
    };
    rows.push(("Loopback", Ok(format!("exempt ({source})"))));
    rows
}

#[cfg(test)]
mod tests;
