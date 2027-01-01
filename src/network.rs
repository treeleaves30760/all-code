//! Outbound HTTP. The bridge streams, while commands such as update block,
//! but both must make the same trust and proxy decisions, including on redirects.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::{NoProxy, Proxy, Url, blocking};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use rustls::{ClientConfig, RootCertStore};

const MAX_BUNDLE: u64 = 4 * 1024 * 1024;
const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "::1"];
const CA_HINT: &str = "TLS certificate has an unknown issuer. Set ALC_SYSTEM_CA=1 to trust this machine's certificate store, or set ALC_CA_BUNDLE or SSL_CERT_FILE to a PEM file containing the issuing CA.";
const SYSTEM_CA_HINT: &str = "TLS certificate has an unknown issuer, and this machine's certificate store does not hold it either. Set ALC_CA_BUNDLE or SSL_CERT_FILE to a PEM file containing the issuing CA.";

type Lookup<'a> = dyn Fn(&str) -> Option<OsString> + 'a;
type SystemLoader<'a> = dyn Fn() -> Result<Arc<SystemRoots>> + 'a;

/// The crypto provider behind every TLS configuration alc builds, named
/// here so the choice is made in one place and not by whichever provider
/// the process happens to have installed.
///
/// rustls 0.23.48 deprecates its ring provider because ring has no
/// post-quantum key exchange. ring is still the only provider in this build
/// (`Cargo.lock` holds no other), so this allows that one deprecation.
/// Whether to move the whole binary to another provider is issue #123.
#[allow(deprecated)]
fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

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

struct SystemRoots {
    roots: RootCertStore,
    added: usize,
    skipped: usize,
}

/// The store `SSL_CERT_FILE` and `SSL_CERT_DIR` take the place of. On macOS
/// and Windows the library reads those variables and not the platform's own
/// store, which is the one a person turning the switch on meant. Elsewhere
/// they are how a system says where its certificates are, and a runner or a
/// distribution may set them to the system bundle itself.
const BYPASSED_STORE: Option<&str> = if cfg!(target_os = "macos") {
    Some("the Keychain")
} else if cfg!(windows) {
    Some("the Windows certificate store")
} else {
    None
};

fn source_note(overrides: &[&str], bypassed: Option<&str>) -> String {
    match (overrides.is_empty(), bypassed) {
        (true, _) => String::new(),
        (false, Some(store)) => format!(" (read from {}, not {store})", overrides.join(" and ")),
        (false, None) => format!(" (read from {})", overrides.join(" and ")),
    }
}

fn system_ca_enabled(get: &Lookup<'_>) -> Result<bool> {
    let Some(raw) = get("ALC_SYSTEM_CA") else {
        return Ok(false);
    };
    let Some(text) = raw.to_str() else {
        bail!("invalid ALC_SYSTEM_CA value; use 1, true, on, yes, 0, false, off or no");
    };
    let value = text.trim_ascii();
    if value.is_empty()
        || value.eq_ignore_ascii_case("0")
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("off")
        || value.eq_ignore_ascii_case("no")
    {
        return Ok(false);
    }
    if value.eq_ignore_ascii_case("1")
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("on")
        || value.eq_ignore_ascii_case("yes")
    {
        return Ok(true);
    }
    bail!("invalid ALC_SYSTEM_CA value {value:?}; use 1, true, on, yes, 0, false, off or no");
}

fn parse_system_roots(
    certs: Vec<CertificateDer<'static>>,
    first_error: Option<String>,
) -> Result<SystemRoots> {
    let mut roots = RootCertStore::empty();
    let (added, skipped) = roots.add_parsable_certificates(certs);
    if added == 0 {
        if let Some(error) = first_error {
            bail!("system certificate store yielded no usable certificates: {error}");
        }
        bail!("system certificate store yielded no usable certificates");
    }
    Ok(SystemRoots {
        roots,
        added,
        skipped,
    })
}

// Reading the platform store (notably the macOS Keychain) is slow, and a
// running hub builds clients repeatedly; keep the first successful read for
// the life of the process. Failures are not kept, so a transient error (such
// as a locked Keychain or a certificate file being replaced) does not wedge
// a long-lived hub until restart.
static SYSTEM_ROOTS: OnceLock<Arc<SystemRoots>> = OnceLock::new();

fn cached_or_load(
    cell: &OnceLock<Arc<SystemRoots>>,
    load: impl FnOnce() -> Result<Arc<SystemRoots>>,
) -> Result<Arc<SystemRoots>> {
    if let Some(roots) = cell.get() {
        return Ok(roots.clone());
    }
    let roots = load()?;
    let _ = cell.set(roots.clone());
    Ok(cell.get().cloned().unwrap_or(roots))
}

fn cached_system_roots() -> Result<Arc<SystemRoots>> {
    cached_or_load(&SYSTEM_ROOTS, || {
        let result = rustls_native_certs::load_native_certs();
        parse_system_roots(
            result.certs,
            result.errors.into_iter().next().map(|e| e.to_string()),
        )
        .map(Arc::new)
    })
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

/// The two spellings of each variable an agent may read a proxy from.
const PROXY_NAMES: [[&str; 2]; 3] = [
    ["HTTPS_PROXY", "https_proxy"],
    ["HTTP_PROXY", "http_proxy"],
    ["ALL_PROXY", "all_proxy"],
];

/// How the agent that gets the variables picks its proxy from them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProxyReader {
    /// A variable for each kind of address, and an empty variable counts as
    /// one that is set.
    EachKind,
    /// One proxy for every address: the first of `HTTPS_PROXY`,
    /// `https_proxy`, `HTTP_PROXY` and `http_proxy` that is not empty. An
    /// empty variable counts as one that is not set.
    FirstOfFour,
}

/// A proxy variable's value, when it names a proxy an agent may take. Under
/// CGI a stranger can supply `HTTP_PROXY` as a request header, and clients
/// skip that spelling for it. Windows has one variable for both spellings,
/// so there neither counts.
fn proxy_value(get: &Lookup<'_>, name: &str) -> Option<OsString> {
    let header = match cfg!(windows) {
        true => name.eq_ignore_ascii_case("HTTP_PROXY"),
        false => name == "HTTP_PROXY",
    };
    if header && get("REQUEST_METHOD").is_some() {
        return None;
    }
    get(name).filter(|value| !value.is_empty())
}

/// The proxy an agent that reads as [`ProxyReader::FirstOfFour`] takes from
/// the shell.
pub(crate) fn first_of_four(get: &Lookup<'_>) -> Option<OsString> {
    PROXY_NAMES[..2]
        .iter()
        .flatten()
        .find_map(|name| proxy_value(get, name))
}

/// Proxy variables for an agent that also takes them from a file in the
/// folder it runs in, where the file supplies what the environment leaves
/// out. They keep the route to `address` the one the shell gives:
///
/// - The shell names no proxy the agent would use: the host of `address`
///   joins both exclusion lists, so a proxy the file names is not used for
///   it.
/// - The shell names one: both exclusion lists carry what either had, and a
///   name the shell gives in one spelling is given in the other. For
///   [`ProxyReader::EachKind`], a kind the shell leaves out is set to
///   empty. For [`ProxyReader::FirstOfFour`], `HTTPS_PROXY` is read first:
///   left out, it is set to the proxy the agent takes from the shell, which
///   changes nothing for the agent and lets the programs it starts see that
///   proxy for `https://` addresses too. The other names cannot change that
///   agent's choice and are left as the shell has them.
pub(crate) fn kept_route(address: &str, reader: ProxyReader) -> Vec<(&'static str, OsString)> {
    route(&|name| env::var_os(name), address, reader)
}

fn route(get: &Lookup<'_>, address: &str, reader: ProxyReader) -> Vec<(&'static str, OsString)> {
    let value = |name: &str| proxy_value(get, name);
    let lists = |hosts: String| {
        vec![
            ("NO_PROXY", hosts.clone().into()),
            ("no_proxy", hosts.into()),
        ]
    };
    let first = first_of_four(get);
    let named = match reader {
        ProxyReader::EachKind => PROXY_NAMES
            .iter()
            .flatten()
            .any(|name| value(name).is_some()),
        ProxyReader::FirstOfFour => first.is_some(),
    };
    if !named {
        let Ok(url) = Url::parse(address) else {
            return Vec::new();
        };
        let Some(host) = url.host_str() else {
            return Vec::new();
        };
        // The lists take an IPv6 address without its brackets.
        let host = host
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(host);
        return lists(exclusions(get, &[host]));
    }
    let mut vars = lists(exclusions(get, &[]));
    for (index, [upper, lower]) in PROXY_NAMES.into_iter().enumerate() {
        match (value(upper), value(lower), reader) {
            // That reader takes nothing from `ALL_PROXY`.
            (_, _, ProxyReader::FirstOfFour) if index == 2 => {}
            (Some(proxy), None, _) => vars.push((lower, proxy)),
            (None, Some(proxy), _) => vars.push((upper, proxy)),
            (Some(_), Some(_), _) => {}
            (None, None, ProxyReader::EachKind) => {
                vars.extend([(upper, OsString::new()), (lower, OsString::new())]);
            }
            (None, None, ProxyReader::FirstOfFour) => {
                if let Some(proxy) = first.as_ref().filter(|_| index == 0) {
                    vars.extend([(upper, proxy.clone()), (lower, proxy.clone())]);
                }
            }
        }
    }
    vars
}

/// Every variable a proxy is read from, with the value the shell gives it or
/// an empty one, and both exclusion lists. For an agent that lets a file in
/// the folder it runs in replace its environment: [`kept_route`] names only
/// what the shell leaves out, and there the file replaces the rest too.
/// The lists are the ones every child gets (see `launch::process`).
pub(crate) fn whole_route() -> Vec<(&'static str, OsString)> {
    whole(&|name| env::var_os(name))
}

fn whole(get: &Lookup<'_>) -> Vec<(&'static str, OsString)> {
    let hosts: OsString = exclusions(get, &[]).into();
    let mut vars = vec![("NO_PROXY", hosts.clone()), ("no_proxy", hosts)];
    for [upper, lower] in PROXY_NAMES {
        let (first, second) = (proxy_value(get, upper), proxy_value(get, lower));
        let either = first.clone().or_else(|| second.clone()).unwrap_or_default();
        vars.push((upper, first.unwrap_or_else(|| either.clone())));
        vars.push((lower, second.unwrap_or(either)));
    }
    vars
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

pub(crate) fn loopback_address(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| loopback(&url))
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

#[derive(Clone, Copy)]
enum RootTrust {
    BuiltInOnly,
    SystemStore,
    Bundle,
}

pub(crate) struct Network {
    bundle: Option<Bundle>,
    system_roots: Option<Arc<SystemRoots>>,
    proxies: Proxies,
}

impl Network {
    pub(crate) fn current() -> Result<Self> {
        Self::load(
            &|name| env::var_os(name),
            Path::new(""),
            &cached_system_roots,
        )
    }

    pub(crate) fn for_session(vars: &BTreeMap<OsString, OsString>, cwd: &Path) -> Result<Self> {
        Self::load(
            &session_vars(vars, cfg!(windows)),
            cwd,
            &cached_system_roots,
        )
    }

    fn load(get: &Lookup<'_>, cwd: &Path, load_system: &SystemLoader<'_>) -> Result<Self> {
        Ok(Self {
            bundle: bundle(get, cwd)?,
            system_roots: system_ca_enabled(get)?.then(load_system).transpose()?,
            proxies: proxies(get)?,
        })
    }

    fn root_trust(&self) -> RootTrust {
        if self.bundle.is_some() {
            RootTrust::Bundle
        } else if self.system_roots.is_some() {
            RootTrust::SystemStore
        } else {
            RootTrust::BuiltInOnly
        }
    }

    fn roots(&self) -> RootCertStore {
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if let Some(bundle) = &self.bundle {
            roots.extend(bundle.roots.roots.iter().cloned());
        }
        if let Some(system) = &self.system_roots {
            roots.extend(system.roots.roots.iter().cloned());
        }
        roots
    }

    fn tls(&self) -> Result<ClientConfig> {
        let mut tls = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .context("the TLS provider has no cipher suite for TLS 1.2 or TLS 1.3")?
            .with_root_certificates(self.roots())
            .with_no_client_auth();
        // A preconfigured client skips reqwest's normal HTTP/1.1 negotiation.
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(tls)
    }

    fn builder(&self) -> Result<reqwest::ClientBuilder> {
        // Turn off automatic discovery even with no active rules: it would
        // otherwise re-read the hub's environment and lose our exclusions.
        let mut builder = reqwest::Client::builder()
            .use_preconfigured_tls(self.tls()?)
            .no_proxy();
        for proxy in &self.proxies.rules {
            builder = builder.proxy(proxy.clone());
        }
        Ok(builder)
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
        let builder = self.builder()?.redirect(policy).timeout(timeout);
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
            client: configure(self.builder()?).build()?,
            trust: self.root_trust(),
        })
    }
}

pub(crate) struct Http {
    pub client: reqwest::Client,
    trust: RootTrust,
}

impl Http {
    pub(crate) fn hint(&self, error: &reqwest::Error) -> Option<&'static str> {
        issuer_hint(error, self.trust)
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
            trust: RootTrust::BuiltInOnly,
        }
    }
}

fn issuer_hint(mut error: &(dyn Error + 'static), trust: RootTrust) -> Option<&'static str> {
    let hint = match trust {
        RootTrust::BuiltInOnly => CA_HINT,
        RootTrust::SystemStore => SYSTEM_CA_HINT,
        RootTrust::Bundle => return None,
    };
    loop {
        if matches!(
            error.downcast_ref::<rustls::Error>(),
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer
            ))
        ) {
            return Some(hint);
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
        let get = |name: &str| env::var_os(name);
        let trust = if bundle_path(&get).is_some() {
            RootTrust::Bundle
        } else if system_ca_enabled(&get).unwrap_or(false) {
            RootTrust::SystemStore
        } else {
            RootTrust::BuiltInOnly
        };
        match issuer_hint(&error, trust) {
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
    report_for(
        &|name| env::var_os(name),
        cfg!(windows),
        &cached_system_roots,
    )
}

fn report_for(
    get: &Lookup<'_>,
    case_insensitive: bool,
    load_system: &SystemLoader<'_>,
) -> Vec<(&'static str, Result<String>)> {
    let ca = bundle(get, Path::new("")).map(|bundle| match bundle {
        None => "none".to_owned(),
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
    let system = system_ca_enabled(get).and_then(|enabled| {
        if !enabled {
            return Ok("not used (set ALC_SYSTEM_CA=1 to trust it)".to_owned());
        }
        let roots = load_system()?;
        let suffix = if roots.added == 1 { "" } else { "s" };
        let mut line = format!("{} certificate{suffix} added", roots.added);
        if roots.skipped > 0 {
            line.push_str(&format!(", {} skipped", roots.skipped));
        }
        let overrides: Vec<_> = ["SSL_CERT_FILE", "SSL_CERT_DIR"]
            .into_iter()
            .filter(|name| get(name).is_some_and(|value| !value.is_empty()))
            .collect();
        line.push_str(&source_note(&overrides, BYPASSED_STORE));
        Ok(line)
    });
    let mut rows = vec![("CA bundle", ca), ("System store", system)];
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
