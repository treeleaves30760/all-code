use super::*;

use std::fs;
use std::io::Write;
use std::sync::Arc;

use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ClientConnection, ServerConfig, ServerConnection};

fn unused_system_loader() -> Result<Arc<SystemRoots>> {
    panic!("system certificate store must not be read when ALC_SYSTEM_CA is off")
}

fn fake_system_roots(certs: Vec<CertificateDer<'static>>) -> Result<Arc<SystemRoots>> {
    parse_system_roots(certs, None).map(Arc::new)
}

fn pem_to_der(pem: &str) -> CertificateDer<'static> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .next()
        .unwrap()
        .unwrap()
}

fn vars<'a>(pairs: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|pair| pair.0 == name)
            .map(|pair| pair.1.into())
    }
}

#[test]
fn missing_unreadable_or_invalid_bundle_never_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("roots.pem");
    let get = vars(&[
        ("ALC_CA_BUNDLE", "roots.pem"),
        ("SSL_CERT_FILE", "fallback.pem"),
    ]);
    fs::write(dir.path().join("fallback.pem"), authority().0).unwrap();
    let fails = |cause: &str| {
        let error = Network::load(&get, dir.path(), &unused_system_loader)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("ALC_CA_BUNDLE")
                && error.contains(path.to_str().unwrap())
                && error.contains(cause),
            "{error}"
        );
    };
    fails("cannot read");
    fs::create_dir(&path).unwrap();
    fails("regular file");
    fs::remove_dir(&path).unwrap();
    for invalid in [
        "",
        "ordinary text",
        "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----",
    ] {
        fs::write(&path, invalid).unwrap();
        fails("no PEM certificates");
    }
    fs::write(
        &path,
        "-----BEGIN CERTIFICATE-----\nnot base64\n-----END CERTIFICATE-----",
    )
    .unwrap();
    fails("invalid PEM");
    fs::write(
        &path,
        format!(
            "{}-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----",
            authority().0
        ),
    )
    .unwrap();
    fails("invalid certificate");
    File::create(&path)
        .unwrap()
        .set_len(MAX_BUNDLE + 1)
        .unwrap();
    fails("4 MiB");
}

#[cfg(unix)]
#[test]
fn unreadable_certificate_names_the_variable_and_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("locked.pem");
    fs::write(&path, authority().0).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&path).is_ok() {
        return; // A privileged test runner can still read a mode-000 file.
    }
    let error = bundle(&vars(&[("SSL_CERT_FILE", "locked.pem")]), dir.path())
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("SSL_CERT_FILE") && error.contains("locked.pem"),
        "{error}"
    );
}

#[test]
fn the_first_bundle_wins_and_doctor_counts_all_its_certificates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("company.pem");
    fs::write(&path, format!("{}{}", authority().0, authority().0)).unwrap();
    let path = path.to_str().unwrap();
    for pairs in [
        vec![("ALC_CA_BUNDLE", path), ("SSL_CERT_FILE", "missing")],
        vec![("SSL_CERT_FILE", path)],
    ] {
        let rows = report_for(&vars(&pairs), false, &unused_system_loader);
        let ca = rows[0].1.as_ref().unwrap();
        assert!(
            ca.contains(pairs[0].0) && ca.contains(path) && ca.contains("2 certificates"),
            "{ca}"
        );
    }
    let network = Network::load(
        &vars(&[("NODE_EXTRA_CA_CERTS", "missing")]),
        dir.path(),
        &unused_system_loader,
    )
    .unwrap();
    assert!(network.bundle.is_none());
}

#[test]
fn shared_sessions_follow_the_launching_platforms_environment_rules() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("root.pem"), authority().0).unwrap();
    let env = BTreeMap::from([
        ("Ssl_Cert_File".into(), "root.pem".into()),
        ("Https_Proxy".into(), "http://proxy.example:3128".into()),
        ("No_Proxy".into(), "intranet".into()),
    ]);
    let windows = session_vars(&env, true);
    let network = Network::load(&windows, dir.path(), &unused_system_loader).unwrap();
    assert_eq!(network.bundle.unwrap().roots.len(), 1);
    assert_eq!(
        network.proxies.hosts,
        [("HTTPS_PROXY", "proxy.example:3128".to_owned())]
    );
    assert_eq!(
        exclusions(&windows, &[]),
        "intranet,127.0.0.1,localhost,::1"
    );
    let unix = Network::load(
        &session_vars(&env, false),
        dir.path(),
        &unused_system_loader,
    )
    .unwrap();
    assert!(unix.bundle.is_none() && unix.proxies.rules.is_empty());
    let native = Network::for_session(&env, dir.path()).unwrap();
    assert_eq!(native.bundle.is_some(), cfg!(windows));
    assert_eq!(!native.proxies.rules.is_empty(), cfg!(windows));
}

#[test]
fn only_loopback_literals_and_localhost_are_local() {
    for (host, local) in [
        ("localhost", true),
        ("localhost.", true),
        ("127.1.2.3", true),
        ("[::1]", true),
        ("[::ffff:127.0.0.1]", true),
        ("[::ffff:7fff:ffff]", true),
        ("[::ffff:128.0.0.1]", false),
        ("[::127.0.0.1]", false),
        ("[2001:db8::1]", false),
        ("localhost.example", false),
        ("127.0.0.1.example", false),
    ] {
        let url = Url::parse(&format!("http://{host}/")).unwrap();
        assert_eq!(loopback(&url), local, "{host}");
    }
}

#[test]
fn exclusions_keep_both_lists_in_order_and_add_loopback_once() {
    assert_eq!(exclusions(&vars(&[]), &[]), "127.0.0.1,localhost,::1");
    assert_eq!(
        exclusions(&vars(&[("no_proxy", " .corp,::1, ,vpn ")]), &[]),
        ".corp,::1,vpn,127.0.0.1,localhost"
    );
    assert_eq!(
        exclusions(
            &vars(&[
                ("NO_PROXY", "A,localhost,a,10.0.0.0/8"),
                ("no_proxy", "a,B,LOCALHOST,127.0.0.1")
            ]),
            &[]
        ),
        "A,localhost,10.0.0.0/8,B,127.0.0.1,::1"
    );
    assert!(
        proxies(&vars(&[("NO_PROXY", "*"), ("ALL_PROXY", "http://proxy")]))
            .unwrap()
            .rules
            .is_empty()
    );
}

#[test]
fn the_whole_route_names_every_proxy_variable() {
    let of = |shell: &[(&'static str, &'static str)]| {
        whole(&vars(shell))
            .into_iter()
            .map(|(name, value)| format!("{name}={}", value.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    // Nothing in the shell: each is empty, so that a file cannot fill it in.
    assert_eq!(
        of(&[]),
        "NO_PROXY=127.0.0.1,localhost,::1 no_proxy=127.0.0.1,localhost,::1 \
         HTTPS_PROXY= https_proxy= HTTP_PROXY= http_proxy= ALL_PROXY= all_proxy="
    );
    // One spelling fills in the other, and two that differ stay as they are.
    assert_eq!(
        of(&[
            ("https_proxy", "http://a"),
            ("HTTP_PROXY", "http://b"),
            ("http_proxy", "http://c"),
            ("NO_PROXY", ".corp"),
        ]),
        "NO_PROXY=.corp,127.0.0.1,localhost,::1 no_proxy=.corp,127.0.0.1,localhost,::1 \
         HTTPS_PROXY=http://a https_proxy=http://a HTTP_PROXY=http://b http_proxy=http://c \
         ALL_PROXY= all_proxy="
    );
}

#[test]
fn the_route_to_an_address_stays_the_one_the_shell_gives() {
    use ProxyReader::{EachKind, FirstOfFour};

    let text = |vars: Vec<(&str, OsString)>| {
        vars.into_iter()
            .map(|(name, value)| format!("{name}={}", value.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let lists = |hosts: &str| format!("NO_PROXY={hosts} no_proxy={hosts}");
    let address = "http://llm.corp.example:8080/v1";
    let direct = lists("llm.corp.example,127.0.0.1,localhost,::1");

    // No proxy in the shell: the address joins both lists, after the user's.
    for reader in [EachKind, FirstOfFour] {
        assert_eq!(text(route(&vars(&[]), address, reader)), direct);
        assert_eq!(
            text(route(
                &vars(&[("no_proxy", ".corp, LLM.corp.example")]),
                address,
                reader
            )),
            lists(".corp,LLM.corp.example,127.0.0.1,localhost,::1")
        );
        // An empty variable names no proxy.
        assert_eq!(
            text(route(&vars(&[("HTTPS_PROXY", "")]), address, reader)),
            direct
        );
        assert_eq!(
            text(route(&vars(&[]), "http://[2001:db8::7]:8080/v1", reader)),
            lists("2001:db8::7,127.0.0.1,localhost,::1")
        );
        for address in ["", "not an address", "unix:/run/llm.sock"] {
            assert_eq!(text(route(&vars(&[]), address, reader)), "", "{address}");
        }
    }

    // A proxy in the shell: the address is not added, and a name given in
    // one spelling is given in the other.
    let proxy = "http://proxy.corp.example:3128";
    let other = "http://other.corp.example:3128";
    let unlisted = lists("127.0.0.1,localhost,::1");
    let shell = [
        ("https_proxy", proxy),
        ("HTTP_PROXY", proxy),
        ("no_proxy", ".corp"),
    ];
    let kept = lists(".corp,127.0.0.1,localhost,::1");
    assert_eq!(
        text(route(&vars(&shell), address, EachKind)),
        format!("{kept} HTTPS_PROXY={proxy} http_proxy={proxy} ALL_PROXY= all_proxy=")
    );
    assert_eq!(
        text(route(&vars(&shell), address, FirstOfFour)),
        format!("{kept} HTTPS_PROXY={proxy} http_proxy={proxy}")
    );

    // A kind the shell leaves out. The first reader gets it empty, so no
    // file can supply it. The second reads `HTTPS_PROXY` first: left out,
    // it gets the proxy that reader takes from the shell anyway. The other
    // names cannot change its choice.
    for (shell, each, first) in [
        (
            &[("HTTP_PROXY", proxy)][..],
            format!(
                "{unlisted} HTTPS_PROXY= https_proxy= http_proxy={proxy} ALL_PROXY= all_proxy="
            ),
            format!("{unlisted} HTTPS_PROXY={proxy} https_proxy={proxy} http_proxy={proxy}"),
        ),
        (
            &[("http_proxy", proxy), ("ALL_PROXY", other)][..],
            format!("{unlisted} HTTPS_PROXY= https_proxy= HTTP_PROXY={proxy} all_proxy={other}"),
            format!("{unlisted} HTTPS_PROXY={proxy} https_proxy={proxy} HTTP_PROXY={proxy}"),
        ),
        (
            &[("https_proxy", proxy)][..],
            format!("{unlisted} HTTPS_PROXY={proxy} HTTP_PROXY= http_proxy= ALL_PROXY= all_proxy="),
            format!("{unlisted} HTTPS_PROXY={proxy}"),
        ),
        // Two proxies: each kind keeps its own in both spellings.
        (
            &[
                ("HTTPS_PROXY", proxy),
                ("http_proxy", other),
                ("ALL_PROXY", other),
            ][..],
            format!("{unlisted} https_proxy={proxy} HTTP_PROXY={other} all_proxy={other}"),
            format!("{unlisted} https_proxy={proxy} HTTP_PROXY={other}"),
        ),
        // Both spellings set, even to different proxies: left as they are.
        (
            &[("HTTPS_PROXY", proxy), ("https_proxy", other)][..],
            format!("{unlisted} HTTP_PROXY= http_proxy= ALL_PROXY= all_proxy="),
            unlisted.clone(),
        ),
    ] {
        assert_eq!(
            text(route(&vars(shell), address, EachKind)),
            each,
            "{shell:?}"
        );
        assert_eq!(
            text(route(&vars(shell), address, FirstOfFour)),
            first,
            "{shell:?}"
        );
    }

    // Only `ALL_PROXY`: the second reader does not read it, so its route to
    // the address is the direct one, and stays that.
    let all = [("ALL_PROXY", "socks5://a.example:1080")];
    assert_eq!(
        text(route(&vars(&all), address, EachKind)),
        format!(
            "{unlisted} HTTPS_PROXY= https_proxy= HTTP_PROXY= http_proxy= all_proxy=socks5://a.example:1080"
        )
    );
    assert_eq!(text(route(&vars(&all), address, FirstOfFour)), direct);

    // Under CGI the upper-case `HTTP_PROXY` may be a stranger's request
    // header: it names no proxy and is never copied to another name.
    let stranger = "http://stranger.example:8080";
    let header = [("REQUEST_METHOD", "GET"), ("HTTP_PROXY", stranger)];
    for reader in [EachKind, FirstOfFour] {
        assert_eq!(text(route(&vars(&header), address, reader)), direct);
    }
    assert_eq!(first_of_four(&vars(&header)), None);
    if cfg!(not(windows)) {
        let own = [
            ("REQUEST_METHOD", "GET"),
            ("HTTP_PROXY", stranger),
            ("http_proxy", proxy),
        ];
        assert_eq!(first_of_four(&vars(&own)), Some(proxy.into()));
        assert_eq!(
            text(route(&vars(&own), address, EachKind)),
            format!(
                "{unlisted} HTTPS_PROXY= https_proxy= HTTP_PROXY={proxy} ALL_PROXY= all_proxy="
            )
        );
        assert_eq!(
            text(route(&vars(&own), address, FirstOfFour)),
            format!("{unlisted} HTTPS_PROXY={proxy} https_proxy={proxy} HTTP_PROXY={proxy}")
        );
    }
}

#[test]
fn doctor_counts_exclusion_variables_by_name_not_value() {
    let check = |names: &[&str], case_insensitive, expected: &str| {
        let env = names
            .iter()
            .map(|name| (OsString::from(name), OsString::from("intranet")))
            .collect();
        let get = session_vars(&env, case_insensitive);
        let rows = report_for(&get, case_insensitive, &unused_system_loader);
        let (_, loopback) = rows.iter().find(|(name, _)| *name == "Loopback").unwrap();
        assert_eq!(loopback.as_deref().unwrap(), expected);
    };
    for name in ["NO_PROXY", "no_proxy", "No_Proxy"] {
        check(&[name], true, "exempt (automatic, merged with NO_PROXY)");
    }
    check(
        &["no_proxy"],
        false,
        "exempt (automatic, merged with no_proxy)",
    );
    check(
        &["NO_PROXY", "no_proxy"],
        false,
        "exempt (automatic, merged with NO_PROXY and no_proxy)",
    );
    check(&[], true, "exempt (automatic)");
}

#[test]
fn doctor_shows_only_selected_proxy_names_hosts_and_ports() {
    let rows = report_for(
        &vars(&[
            ("HTTP_PROXY", "http://user:secret@http.corp:8080"),
            ("http_proxy", "http://shadowed.corp"),
            ("https_proxy", "other:p%40ss@[::1]:3128"),
            ("ALL_PROXY", "http://fallback.corp"),
            ("NO_PROXY", "do-not-print@internal"),
        ]),
        false,
        &unused_system_loader,
    );
    let report = format!("{rows:?}");
    assert_eq!(rows[0].0, "CA bundle");
    assert_eq!(rows[0].1.as_deref().unwrap(), "none");
    assert_eq!(rows[1].0, "System store");
    assert_eq!(
        rows[1].1.as_deref().unwrap(),
        "not used (set ALC_SYSTEM_CA=1 to trust it)"
    );
    assert_eq!(rows[2].0, "HTTP_PROXY");
    assert_eq!(rows[2].1.as_deref().unwrap(), "http.corp:8080");
    assert_eq!(rows[3].0, "https_proxy");
    assert_eq!(rows[3].1.as_deref().unwrap(), "[::1]:3128");
    assert!(report.contains("exempt"));
    for secret in [
        "user",
        "secret",
        "other",
        "p%40ss",
        "shadowed",
        "fallback",
        "do-not-print",
    ] {
        assert!(!report.contains(secret), "{report}");
    }
    for bad in [
        "http://user:secret@",
        "http://user:secret@proxy:bad",
        "http://proxy/secret",
        "http://user:secret@proxy/?token=private",
        "http://user:secret@bad host",
    ] {
        let rows = report_for(&vars(&[("ALL_PROXY", bad)]), false, &unused_system_loader);
        let error = rows[2].1.as_ref().unwrap_err().to_string();
        assert_eq!(error, "invalid HTTP(S) proxy in ALL_PROXY");
    }
}

#[test]
fn doctor_explains_cgi_suppression_and_includes_default_proxy_ports() {
    let settings = [
        ("REQUEST_METHOD", "GET"),
        ("HTTP_PROXY", "http://untrusted:password@plain.example"),
        ("HTTPS_PROXY", "https://secure.example"),
    ];
    let rows = report_for(&vars(&settings), false, &unused_system_loader);
    assert_eq!(
        rows[2].1.as_deref().unwrap(),
        "ignored because REQUEST_METHOD is set"
    );
    assert!(proxies(&vars(&settings)).unwrap().rules.is_empty());
    let report = format!("{rows:?}");
    assert!(!report.contains("password") && !report.contains("example"));
    let rows = report_for(&vars(&settings[1..]), false, &unused_system_loader);
    assert_eq!(rows[2].1.as_deref().unwrap(), "plain.example:80");
    assert_eq!(rows[3].1.as_deref().unwrap(), "secure.example:443");
}

// A tiny fixed X.509 template keeps the tests independent of openssl and
// avoids shipping a reusable private key. Only the names, keys, signatures
// and CA / localhost extensions differ between these two Ed25519 certificates.
fn certificate(
    issuer: &Ed25519KeyPair,
    subject: &Ed25519KeyPair,
    ca: bool,
    ca_name: &[u8; 4],
) -> CertificateDer<'static> {
    fn sequence(body: &[u8]) -> Vec<u8> {
        let len = u8::try_from(body.len()).unwrap();
        assert!(len >= 128);
        [&[0x30, 0x81, len][..], body].concat()
    }
    let algorithm = b"\x30\x05\x06\x03\x2b\x65\x70";
    let name = b"\x30\x0f\x31\x0d\x30\x0b\x06\x03\x55\x04\x03\x0c\x04";
    let extensions: &[u8] = if ca {
        b"\xa3\x13\x30\x11\x30\x0f\x06\x03\x55\x1d\x13\x01\x01\xff\x04\x05\x30\x03\x01\x01\xff"
    } else {
        b"\xa3\x1e\x30\x1c\x30\x1a\x06\x03\x55\x1d\x11\x04\x13\x30\x11\x82\x09localhost\x87\x04\x7f\x00\x00\x01"
    };
    let fields: &[&[u8]] = &[
        b"\xa0\x03\x02\x01\x02\x02\x01",
        &[if ca { 1 } else { 2 }],
        algorithm,
        name,
        ca_name,
        b"\x30\x1e\x17\x0d200101000000Z\x17\x0d491231235959Z",
        name,
        if ca { ca_name.as_slice() } else { b"leaf" },
        b"\x30\x2a",
        algorithm,
        b"\x03\x21\x00",
        subject.public_key().as_ref(),
        extensions,
    ];
    let tbs = sequence(&fields.concat());
    let signature = issuer.sign(&tbs);
    sequence(
        &[
            tbs.as_slice(),
            algorithm,
            b"\x03\x41\x00",
            signature.as_ref(),
        ]
        .concat(),
    )
    .into()
}

fn authority() -> (String, Arc<ServerConfig>) {
    authority_named(b"root")
}

fn authority_named(ca_name: &[u8; 4]) -> (String, Arc<ServerConfig>) {
    let rng = SystemRandom::new();
    let key = || Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let ca = Ed25519KeyPair::from_pkcs8(key().as_ref()).unwrap();
    let private = key();
    let leaf = Ed25519KeyPair::from_pkcs8(private.as_ref()).unwrap();
    let der = certificate(&ca, &ca, true, ca_name);
    let base64 = base64::engine::general_purpose::STANDARD.encode(der);
    let pem = format!("-----BEGIN CERTIFICATE-----\n{base64}\n-----END CERTIFICATE-----\n");
    let server = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate(&ca, &leaf, false, ca_name)],
            PrivatePkcs8KeyDer::from(private.as_ref().to_owned()).into(),
        )
        .unwrap();
    (pem, Arc::new(server))
}

// Exchange the actual TLS records in memory so this runs even where a
// sandbox denies bind(2). Both HTTP client types use this same ClientConfig.
fn request(network: &Network, server: Arc<ServerConfig>, host: &'static str) -> Result<String> {
    let mut client = ClientConnection::new(Arc::new(network.tls()?), host.try_into()?)?;
    let mut server = ServerConnection::new(server)?;
    let mut wire = Vec::new();
    client
        .writer()
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
    for _ in 0..10 {
        while client.wants_write() {
            client.write_tls(&mut wire)?;
        }
        server.read_tls(&mut wire.as_slice())?;
        wire.clear();
        let state = server.process_new_packets()?;
        if state.plaintext_bytes_to_read() > 0 {
            let mut request = vec![0; state.plaintext_bytes_to_read()];
            server.reader().read_exact(&mut request)?;
            assert!(request.starts_with(b"GET / HTTP/1.1"));
            server
                .writer()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")?;
        }
        while server.wants_write() {
            server.write_tls(&mut wire)?;
        }
        client.read_tls(&mut wire.as_slice())?;
        wire.clear();
        let state = client.process_new_packets()?;
        if state.plaintext_bytes_to_read() > 0 {
            let mut response = vec![0; state.plaintext_bytes_to_read()];
            client.reader().read_exact(&mut response)?;
            return Ok(String::from_utf8(response)?);
        }
    }
    panic!("TLS exchange did not finish");
}

#[test]
fn https_requires_the_issuing_root_and_still_verifies_the_host() {
    let (pem, server) = authority();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("root.pem"), pem).unwrap();
    let builtin = Network::load(&vars(&[]), dir.path(), &unused_system_loader).unwrap();
    let unknown = request(&builtin, server.clone(), "localhost").unwrap_err();
    let wrapped = io::Error::new(
        io::ErrorKind::InvalidData,
        unknown.downcast::<rustls::Error>().unwrap(),
    );
    assert_eq!(issuer_hint(&wrapped, RootTrust::BuiltInOnly), Some(CA_HINT));
    assert_eq!(
        issuer_hint(&wrapped, RootTrust::SystemStore),
        Some(SYSTEM_CA_HINT)
    );
    assert_eq!(issuer_hint(&wrapped, RootTrust::Bundle), None);

    let extended = Network::load(
        &vars(&[("SSL_CERT_FILE", "root.pem")]),
        dir.path(),
        &unused_system_loader,
    )
    .unwrap();
    assert!(
        request(&extended, server.clone(), "localhost")
            .unwrap()
            .ends_with("\r\n\r\nok")
    );
    assert_eq!(
        extended.roots().len(),
        webpki_roots::TLS_SERVER_ROOTS.len() + 1
    );
    let wrong_host = request(&extended, server, "other.example").unwrap_err();
    assert_eq!(
        issuer_hint(wrong_host.as_ref(), RootTrust::BuiltInOnly),
        None
    );
}

fn request_error(
    network: &Network,
    url: &str,
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // send() starts the timeout before returning a future. Calling it as
    // block_on's argument would start the timer outside the runtime.
    runtime.block_on(async {
        let http = network.client(configure).unwrap();
        let error = http.client.get(url).send().await.unwrap_err();
        http.describe(error)
    })
}

#[test]
fn reqwest_bypasses_the_proxy_for_loopback_and_propagates_the_tls_error() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!("loopback bind denied, only the in-memory TLS test can run");
            return;
        }
        Err(error) => panic!("loopback: {error}"),
    };
    let (pem, server) = authority();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ca.pem"), pem).unwrap();
    let url = format!("https://{}/", listener.local_addr().unwrap());
    let destination = TcpListener::bind("127.0.0.1:0").unwrap();
    destination.set_nonblocking(true).unwrap();
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{}/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        destination.local_addr().unwrap()
    );
    let timeout = Duration::from_secs(5);
    let thread = std::thread::spawn(move || {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let asset = "HTTP/1.1 302 Found\r\nLocation: /asset\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        for exchange in [
            None,
            Some(("/", asset)),
            Some(("/asset", ok)),
            Some(("/", redirect.as_str())),
        ] {
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(timeout)).unwrap();
            socket.set_write_timeout(Some(timeout)).unwrap();
            let tls = ServerConnection::new(server.clone()).unwrap();
            let mut request = BufReader::new(rustls::StreamOwned::new(tls, socket));
            let mut line = String::new();
            let Some((path, response)) = exchange else {
                assert!(matches!(request.read_line(&mut line), Err(_) | Ok(0)));
                continue;
            };
            request.read_line(&mut line).unwrap();
            assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
            loop {
                line.clear();
                assert_ne!(request.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            request.get_mut().write_all(response.as_bytes()).unwrap();
            request.get_mut().flush().unwrap();
        }
    });
    let proxy = ("HTTPS_PROXY", "http://127.0.0.1:1");
    let network = Network::load(&vars(&[proxy]), dir.path(), &unused_system_loader).unwrap();
    let error = request_error(&network, &url, |builder| builder.timeout(timeout));
    assert_eq!(error, CA_HINT);
    let network = Network::load(
        &vars(&[proxy, ("ALC_CA_BUNDLE", "ca.pem")]),
        dir.path(),
        &unused_system_loader,
    )
    .unwrap();
    let client = network
        .blocking(timeout, None, Redirects::ReleaseAsset)
        .unwrap();
    assert_eq!(client.get(&url).send().unwrap().text().unwrap(), "ok");

    let result = probe_with(&url, Some("probe-key"), None, || Ok(network));
    // The listener queues connections even before accept. Once the probe
    // returns there can be no redirect still in flight.
    assert_eq!(
        destination.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(result.unwrap(), (302, Vec::new()));
    thread.join().unwrap();
}

// Stop before DNS or a socket connect, while still checking the destination
// reqwest actually chose rather than just the names shown by doctor.
#[test]
fn request_routing_obeys_schemes_fallback_and_both_exclusion_lists() {
    #[derive(Default)]
    struct Destination(std::sync::Mutex<Option<String>>);
    impl reqwest::dns::Resolve for Destination {
        fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
            *self.0.lock().unwrap() = Some(name.as_str().to_owned());
            Box::pin(async { Err(io::Error::other("test resolver").into()) })
        }
    }
    let settings = [
        ("HTTP_PROXY", "http://plain.invalid:3128"),
        ("https_proxy", "http://secure.invalid:3128"),
        ("ALL_PROXY", "http://fallback.invalid:3128"),
        ("NO_PROXY", ".internal.invalid"),
        ("no_proxy", "other.invalid"),
    ];
    for (skip, url, expected) in [
        (0, "http://provider.invalid", Some("plain.invalid")),
        (0, "https://provider.invalid", Some("secure.invalid")),
        (1, "http://provider.invalid", Some("fallback.invalid")),
        (2, "https://provider.invalid", Some("fallback.invalid")),
        (
            0,
            "https://db.internal.invalid",
            Some("db.internal.invalid"),
        ),
        (0, "http://other.invalid", Some("other.invalid")),
        (0, "http://localhost", Some("localhost")),
        // Literal addresses skip DNS entirely on a direct connection.
        (0, "http://127.0.0.1:0", None),
        (0, "http://127.0.1.2:0", None),
        (0, "https://[::1]:0", None),
        (0, "https://[::ffff:127.0.0.1]:0", None),
        (0, "https://[::ffff:192.0.2.1]:0", Some("secure.invalid")),
    ] {
        let network = Network::load(
            &vars(&settings[skip..]),
            Path::new(""),
            &unused_system_loader,
        )
        .unwrap();
        let dest = Arc::new(Destination::default());
        let timeout = Duration::from_secs(1);
        let configure =
            |builder: reqwest::ClientBuilder| builder.dns_resolver(dest.clone()).timeout(timeout);
        request_error(&network, url, configure);
        assert_eq!(
            dest.0.lock().unwrap().take().as_deref(),
            expected,
            "async {url}"
        );

        // Blocking clients must be created and dropped outside the async context.
        let client = blocking::ClientBuilder::from(configure(network.builder().unwrap()))
            .timeout(timeout)
            .build()
            .unwrap();
        client.get(url).send().unwrap_err();
        assert_eq!(
            dest.0.lock().unwrap().as_deref(),
            expected,
            "blocking {url}"
        );
    }
}

#[test]
fn system_ca_switch_parses_accepted_and_rejects_unknown_values() {
    assert!(!system_ca_enabled(&vars(&[])).unwrap());
    for off in [
        "",
        "   ",
        "\t\r\n",
        "0",
        " 0 ",
        "false",
        "FALSE",
        "False",
        "off",
        "OFF",
        "Off",
        "no",
        "NO",
        " \tNo\r\n ",
    ] {
        assert!(
            !system_ca_enabled(&vars(&[("ALC_SYSTEM_CA", off)])).unwrap(),
            "{off:?}"
        );
    }
    for on in [
        "1",
        " 1 ",
        "true",
        "TRUE",
        "True",
        "on",
        "ON",
        "On",
        "yes",
        "YES",
        " \tYes\r\n ",
    ] {
        assert!(
            system_ca_enabled(&vars(&[("ALC_SYSTEM_CA", on)])).unwrap(),
            "{on:?}"
        );
    }
    for bad in ["enable", "enabled", "2", "y", "n", "t", "f", "true 1"] {
        let error = system_ca_enabled(&vars(&[("ALC_SYSTEM_CA", bad)]))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("ALC_SYSTEM_CA") && error.contains("true") && error.contains("false"),
            "{bad:?}: {error}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let non_utf8 = OsString::from_vec(vec![0xff]);
        let error = system_ca_enabled(&|name| (name == "ALC_SYSTEM_CA").then(|| non_utf8.clone()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("ALC_SYSTEM_CA"), "{error}");
    }
}

#[test]
fn system_ca_off_never_calls_the_loader() {
    use std::cell::Cell;

    let called = Cell::new(false);
    let loader = || {
        called.set(true);
        fake_system_roots(vec![pem_to_der(&authority().0)])
    };
    for pairs in [
        vec![],
        vec![("ALC_SYSTEM_CA", "")],
        vec![("ALC_SYSTEM_CA", "0")],
        vec![("ALC_SYSTEM_CA", "false")],
        vec![("ALC_SYSTEM_CA", "off")],
        vec![("ALC_SYSTEM_CA", "no")],
    ] {
        let get = vars(&pairs);
        let network = Network::load(&get, Path::new(""), &loader).unwrap();
        assert!(network.system_roots.is_none());
        let rows = report_for(&get, false, &loader);
        assert_eq!(rows[1].0, "System store");
        assert_eq!(
            rows[1].1.as_deref().unwrap(),
            "not used (set ALC_SYSTEM_CA=1 to trust it)"
        );
    }
    assert!(!called.get());
}

#[test]
fn system_ca_trusts_injected_store_and_selects_issuer_hints() {
    // Distinct issuer names ensure rustls reports UnknownIssuer rather than
    // a signature mismatch against an unrelated CA that happens to share CN=root.
    let (system_pem, system_server) = authority_named(b"sys1");
    let (other_pem, other_server) = authority_named(b"oth2");
    let system_der = pem_to_der(&system_pem);
    let loader = || fake_system_roots(vec![system_der.clone()]);

    let off = Network::load(&vars(&[]), Path::new(""), &unused_system_loader).unwrap();
    let err = request(&off, system_server.clone(), "localhost").unwrap_err();
    assert_eq!(issuer_hint(err.as_ref(), off.root_trust()), Some(CA_HINT));

    let on = Network::load(&vars(&[("ALC_SYSTEM_CA", "1")]), Path::new(""), &loader).unwrap();
    assert!(
        request(&on, system_server.clone(), "localhost")
            .unwrap()
            .ends_with("\r\n\r\nok")
    );
    assert_eq!(on.roots().len(), webpki_roots::TLS_SERVER_ROOTS.len() + 1);

    let err = request(&on, other_server.clone(), "localhost").unwrap_err();
    assert_eq!(
        issuer_hint(err.as_ref(), on.root_trust()),
        Some(SYSTEM_CA_HINT)
    );

    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("other.pem"), other_pem).unwrap();
    let both = Network::load(
        &vars(&[("ALC_SYSTEM_CA", "1"), ("ALC_CA_BUNDLE", "other.pem")]),
        dir.path(),
        &loader,
    )
    .unwrap();
    assert!(
        request(&both, system_server, "localhost")
            .unwrap()
            .ends_with("\r\n\r\nok")
    );
    assert!(
        request(&both, other_server, "localhost")
            .unwrap()
            .ends_with("\r\n\r\nok")
    );
    assert_eq!(both.roots().len(), webpki_roots::TLS_SERVER_ROOTS.len() + 2);
    assert_eq!(issuer_hint(err.as_ref(), both.root_trust()), None);
}

#[test]
fn system_store_skips_unparsable_certs_and_rejects_empty_result() {
    let (pem, server) = authority();
    let valid = pem_to_der(&pem);
    let bad_a = CertificateDer::from(vec![0xff, 0x00, 0x01]);
    let bad_b = CertificateDer::from(vec![0x30, 0x00]);
    let mixed = || fake_system_roots(vec![bad_a.clone(), valid.clone(), bad_b.clone()]);
    let network = Network::load(&vars(&[("ALC_SYSTEM_CA", "1")]), Path::new(""), &mixed).unwrap();
    let system = network.system_roots.as_ref().unwrap();
    assert_eq!(system.added, 1);
    assert_eq!(system.skipped, 2);
    assert!(
        request(&network, server, "localhost")
            .unwrap()
            .ends_with("\r\n\r\nok")
    );

    let empty = || fake_system_roots(Vec::new());
    let err = Network::load(&vars(&[("ALC_SYSTEM_CA", "1")]), Path::new(""), &empty)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("no usable certificates"), "{err}");

    let all_bad = || fake_system_roots(vec![bad_a.clone()]);
    let err = Network::load(&vars(&[("ALC_SYSTEM_CA", "1")]), Path::new(""), &all_bad)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("no usable certificates"), "{err}");

    let with_error =
        || parse_system_roots(Vec::new(), Some("keychain locked".to_owned())).map(Arc::new);
    let err = Network::load(&vars(&[("ALC_SYSTEM_CA", "1")]), Path::new(""), &with_error)
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("no usable certificates") && err.contains("keychain locked"),
        "{err}"
    );
}

#[test]
fn doctor_reports_system_store_states() {
    let cert_a = pem_to_der(&authority().0);
    let cert_b = pem_to_der(&authority().0);
    let bad = CertificateDer::from(vec![0xff, 0x00]);

    let rows = report_for(&vars(&[]), false, &unused_system_loader);
    assert_eq!(rows[0].0, "CA bundle");
    assert_eq!(rows[0].1.as_deref().unwrap(), "none");
    assert_eq!(rows[1].0, "System store");
    assert_eq!(
        rows[1].1.as_deref().unwrap(),
        "not used (set ALC_SYSTEM_CA=1 to trust it)"
    );

    let one = || fake_system_roots(vec![cert_a.clone()]);
    let rows = report_for(&vars(&[("ALC_SYSTEM_CA", "1")]), false, &one);
    assert_eq!(rows[0].1.as_deref().unwrap(), "none");
    assert_eq!(rows[1].1.as_deref().unwrap(), "1 certificate added");

    let two = || fake_system_roots(vec![cert_a.clone(), cert_b.clone()]);
    let rows = report_for(&vars(&[("ALC_SYSTEM_CA", "true")]), false, &two);
    assert_eq!(rows[1].1.as_deref().unwrap(), "2 certificates added");

    let skipped = || fake_system_roots(vec![cert_a.clone(), bad.clone(), bad.clone()]);
    let rows = report_for(&vars(&[("ALC_SYSTEM_CA", "yes")]), false, &skipped);
    assert_eq!(
        rows[1].1.as_deref().unwrap(),
        "1 certificate added, 2 skipped"
    );

    let dir = tempfile::tempdir().unwrap();
    let pem_path = dir.path().join("ca.pem");
    fs::write(&pem_path, authority().0).unwrap();
    let pem_path = pem_path.to_str().unwrap();

    let rows = report_for(
        &vars(&[("ALC_SYSTEM_CA", "1"), ("SSL_CERT_FILE", pem_path)]),
        false,
        &one,
    );
    assert_eq!(
        rows[1].1.as_deref().unwrap(),
        format!(
            "1 certificate added{}",
            source_note(&["SSL_CERT_FILE"], BYPASSED_STORE)
        )
    );

    let rows = report_for(
        &vars(&[("ALC_SYSTEM_CA", "1"), ("SSL_CERT_DIR", "/etc/ssl/certs")]),
        false,
        &one,
    );
    assert_eq!(
        rows[1].1.as_deref().unwrap(),
        format!(
            "1 certificate added{}",
            source_note(&["SSL_CERT_DIR"], BYPASSED_STORE)
        )
    );

    let rows = report_for(
        &vars(&[
            ("ALC_SYSTEM_CA", "1"),
            ("SSL_CERT_FILE", pem_path),
            ("SSL_CERT_DIR", "/etc/ssl/certs"),
        ]),
        false,
        &skipped,
    );
    assert_eq!(
        rows[1].1.as_deref().unwrap(),
        format!(
            "1 certificate added, 2 skipped{}",
            source_note(&["SSL_CERT_FILE", "SSL_CERT_DIR"], BYPASSED_STORE)
        )
    );

    let failed = || Err(anyhow::anyhow!("keychain unreadable"));
    let rows = report_for(&vars(&[("ALC_SYSTEM_CA", "1")]), false, &failed);
    assert!(
        rows[1]
            .1
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("keychain unreadable")
    );

    let rows = report_for(
        &vars(&[("ALC_SYSTEM_CA", "enable")]),
        false,
        &unused_system_loader,
    );
    let err = rows[1].1.as_ref().unwrap_err().to_string();
    assert!(err.contains("ALC_SYSTEM_CA"), "{err}");
}

#[test]
fn shared_session_system_ca_follows_platform_case_rules() {
    let (pem, server) = authority();
    let der = pem_to_der(&pem);
    let loader = || fake_system_roots(vec![der.clone()]);

    let exact = BTreeMap::from([("ALC_SYSTEM_CA".into(), "1".into())]);
    let network = Network::load(&session_vars(&exact, false), Path::new(""), &loader).unwrap();
    assert!(network.system_roots.is_some());
    assert!(
        request(&network, server.clone(), "localhost")
            .unwrap()
            .ends_with("\r\n\r\nok")
    );

    let mixed = BTreeMap::from([("Alc_System_Ca".into(), "true".into())]);
    let windows = Network::load(&session_vars(&mixed, true), Path::new(""), &loader).unwrap();
    assert!(windows.system_roots.is_some());
    assert!(
        request(&windows, server, "localhost")
            .unwrap()
            .ends_with("\r\n\r\nok")
    );
    let unix = Network::load(
        &session_vars(&mixed, false),
        Path::new(""),
        &unused_system_loader,
    )
    .unwrap();
    assert!(unix.system_roots.is_none());

    // Confirm Network::for_session reads ALC_SYSTEM_CA from the session map
    // without touching the host's certificate store.
    let invalid = BTreeMap::from([("ALC_SYSTEM_CA".into(), "enable".into())]);
    let err = Network::for_session(&invalid, Path::new(""))
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("ALC_SYSTEM_CA"), "{err}");
}

#[test]
fn system_store_cache_retries_after_failure_and_keeps_first_success() {
    use std::cell::Cell;

    let cell = OnceLock::new();
    let calls = Cell::new(0);
    let err = cached_or_load(&cell, || {
        calls.set(calls.get() + 1);
        Err(anyhow::anyhow!("keychain temporarily locked"))
    })
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("keychain temporarily locked"), "{err}");
    assert_eq!(calls.get(), 1);
    assert!(cell.get().is_none());

    let cert = pem_to_der(&authority().0);
    let first = cached_or_load(&cell, || {
        calls.set(calls.get() + 1);
        fake_system_roots(vec![cert.clone()])
    })
    .unwrap();
    assert_eq!(calls.get(), 2);

    let second = cached_or_load(&cell, || {
        calls.set(calls.get() + 1);
        panic!("cached system store must not be read again after success")
    })
    .unwrap();
    assert_eq!(calls.get(), 2);
    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn real_system_certificate_store_loads_at_least_one_certificate() {
    if env::var_os("ALC_REQUIRE_SYSTEM_CA").as_deref() != Some(OsStr::new("1")) {
        return;
    }
    // Where the platform has a store of its own, either variable would make
    // the library skip it, and a green run would not mean what CI says it
    // means. On Linux they are how the system's certificates are located, and
    // a runner sets them.
    if let Some(store) = BYPASSED_STORE {
        for name in ["SSL_CERT_FILE", "SSL_CERT_DIR"] {
            let value = env::var_os(name);
            assert!(
                value.is_none(),
                "{name} is set to {value:?}, so {store} would not be read"
            );
        }
    }
    let roots = cached_system_roots().expect("real system certificate store");
    assert!(roots.added >= 1, "expected at least one certificate");
}

#[test]
fn the_store_source_note_names_what_was_bypassed_only_where_something_was() {
    assert_eq!(source_note(&[], Some("the Keychain")), "");
    assert_eq!(source_note(&[], None), "");
    assert_eq!(
        source_note(&["SSL_CERT_FILE"], Some("the Keychain")),
        " (read from SSL_CERT_FILE, not the Keychain)"
    );
    assert_eq!(
        source_note(&["SSL_CERT_FILE", "SSL_CERT_DIR"], None),
        " (read from SSL_CERT_FILE and SSL_CERT_DIR)"
    );
}
