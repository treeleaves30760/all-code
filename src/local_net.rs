//! Connecting to a server on this machine without waiting out Windows'
//! refusal.
//!
//! On Windows a connect to a loopback port nobody listens on is not refused
//! when the refusal arrives: the stack takes the reset as a reason to send the
//! SYN again, twice, and reports `ConnectionRefused` only after about two
//! seconds - for `127.0.0.1` and `::1` alike (measured on Windows 11 26200:
//! 2.03 s for each). That is how a full listen backlog is told apart from no
//! listener, and it is what every "is the local server up?" question here
//! used to pay: `alc doctor` and a launch on a local Ollama, llama.cpp or vLLM
//! profile ran into their own 1.5 s timeout whenever the server was stopped,
//! a stale hub record cost two seconds, and `localhost` - which resolves to
//! `::1` first - cost a running IPv4-only Ollama a second per request before
//! the IPv4 address was tried.
//!
//! The answer is not a shorter timeout, which would also report a slow server
//! absent. A server that is there accepts the connection in the kernel, in
//! well under a millisecond, however busy the program behind it is; only the
//! refusal is slow. So a loopback connect is made with SYN retransmission
//! turned off (`SIO_TCP_INITIAL_RTO`), which makes a refusal come back as fast
//! as an acceptance - about a millisecond - and keeps the caller's own timeout
//! for everything else. Off loopback nothing changes: there a lost SYN is real
//! and the retransmission is what recovers it. Elsewhere than Windows a
//! refusal is immediate already.
//!
//! The one thing this gives up: a loopback server whose listen backlog is
//! full (hundreds of connections it has not accepted yet) is reported absent
//! where Windows would have retried for two seconds.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

/// The longest a loopback connect is given when the request has no budget
/// of its own. A listener answers in microseconds; this only bounds a machine
/// that is badly stuck.
const LOOPBACK_CONNECT_CAP: Duration = Duration::from_secs(10);

/// Connects to `address` within `timeout`; on a loopback address, a refusal
/// comes back at once instead of after Windows' SYN retries.
pub(crate) fn connect(address: &SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    #[cfg(windows)]
    if address.ip().is_loopback() {
        return windows::connect_without_syn_retries(address, timeout);
    }
    TcpStream::connect_timeout(address, timeout)
}

/// An HTTP agent with `config` whose connects to this machine are answered
/// at once, refused or accepted ([`LoopbackFirst`]). Every other host is
/// resolved and connected exactly as `ureq::Agent::new_with_config` would.
pub(crate) fn http_agent(config: ureq::config::Config) -> ureq::Agent {
    ureq::Agent::with_parts(
        config,
        DefaultConnector::default(),
        LoopbackFirst::default(),
    )
}

/// Resolves as ureq does, then - when every address is on this machine, as
/// `localhost` is - asks each one side by side whether anything listens
/// there, and hands ureq only those that answered: the ones that accepted
/// first, then any whose answer did not come in time, in the resolver's
/// order. A host with none left is refused at once.
///
/// Without this, `localhost` (`::1` first, then `127.0.0.1`) reaches an
/// IPv4-only server only after the `::1` attempt has used up most of the
/// request's budget, and a stopped server costs the whole budget.
///
/// What it costs a server that is there: one more connection per request,
/// opened and closed without a byte sent, about a millisecond before the real
/// one. ureq's connector cannot be handed the probe's socket without
/// reimplementing its transport, which is not part of its stable API.
#[derive(Debug, Default)]
pub(crate) struct LoopbackFirst {
    inner: DefaultResolver,
}

impl Resolver for LoopbackFirst {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.inner.resolve(uri, config, timeout)?;
        if !found.iter().all(|address| address.ip().is_loopback()) {
            return Ok(found);
        }
        let budget = (*timeout.after).min(LOOPBACK_CONNECT_CAP);
        let answers: Vec<io::Result<TcpStream>> = match &*found {
            [only] => vec![connect(only, budget)],
            several => std::thread::scope(|scope| {
                let asked: Vec<_> = several
                    .iter()
                    .map(|address| scope.spawn(move || connect(address, budget)))
                    .collect();
                asked
                    .into_iter()
                    .map(|answer| {
                        answer
                            .join()
                            .unwrap_or_else(|_| Err(io::Error::other("connect thread panicked")))
                    })
                    .collect()
            }),
        };
        let mut kept = self.empty();
        for (address, answer) in found.iter().zip(&answers) {
            if answer.is_ok() {
                kept.push(*address);
            }
        }
        for (address, answer) in found.iter().zip(&answers) {
            if answer.as_ref().is_err_and(|error| !refused(error)) {
                kept.push(*address);
            }
        }
        // The probe connections close here; ureq makes its own.
        drop(answers);
        if kept.is_empty() {
            return Err(ureq::Error::Io(io::ErrorKind::ConnectionRefused.into()));
        }
        Ok(kept)
    }
}

/// Whether `error` says nothing listens there, as opposed to not knowing.
fn refused(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused | io::ErrorKind::AddrNotAvailable
    )
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::net::{SocketAddr, TcpStream};
    use std::os::windows::io::AsRawSocket;
    use std::time::Duration;

    use socket2::{Domain, Protocol, Socket, Type};
    use windows_sys::Win32::Networking::WinSock::{
        SIO_TCP_INITIAL_RTO, TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS, TCP_INITIAL_RTO_PARAMETERS,
        WSAIoctl,
    };

    /// `TCP_INITIAL_RTO_UNSPECIFIED_RTT`: keep the stack's own initial RTT.
    const UNSPECIFIED_RTT: u16 = u16::MAX;

    pub(super) fn connect_without_syn_retries(
        address: &SocketAddr,
        timeout: Duration,
    ) -> io::Result<TcpStream> {
        let socket = Socket::new(
            Domain::for_address(*address),
            Type::STREAM,
            Some(Protocol::TCP),
        )?;
        let params = TCP_INITIAL_RTO_PARAMETERS {
            Rtt: UNSPECIFIED_RTT,
            // The header's `(UCHAR)-2`; windows-sys spells it as a u16.
            MaxSynRetransmissions: TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS as u8,
        };
        let mut returned = 0_u32;
        // A Windows too old for the option (before 10 1703) fails the call
        // and connects as it always did: slower to be refused, never wrong.
        //
        // SAFETY: a valid socket handle, an input buffer of the documented
        // type and size, no output buffer, and no overlapped I/O.
        let _ = unsafe {
            WSAIoctl(
                socket.as_raw_socket() as usize,
                SIO_TCP_INITIAL_RTO,
                std::ptr::from_ref(&params).cast(),
                std::mem::size_of_val(&params) as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
                None,
            )
        };
        socket.connect_timeout(&(*address).into(), timeout)?;
        Ok(socket.into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    /// Far below Windows' two-second refusal, far above a loopback connect.
    const PROMPT: Duration = Duration::from_millis(500);

    /// A port nothing listens on, on either loopback address.
    pub(crate) fn closed_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    /// A one-answer-per-connection HTTP server on `bind`, answering every
    /// request with `body` after `delay`. `None` when the address family is
    /// not available here (a machine with IPv6 turned off).
    pub(crate) fn serve(bind: &str, delay: Duration, body: &'static str) -> Option<u16> {
        let listener = TcpListener::bind(bind).ok()?;
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                thread::spawn(move || {
                    let mut request = [0_u8; 4096];
                    // A probe connection closes without asking anything.
                    let Ok(read) = stream.read(&mut request) else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    thread::sleep(delay);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        Some(port)
    }

    fn get(url: &str) -> Result<String, ureq::Error> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(1500)))
            .build();
        http_agent(config)
            .get(url)
            .call()?
            .body_mut()
            .read_to_string()
    }

    #[test]
    fn a_refused_loopback_connect_is_answered_at_once() {
        let port = closed_port();
        for ip in ["127.0.0.1", "::1"] {
            let address = SocketAddr::new(ip.parse().unwrap(), port);
            let started = Instant::now();
            let error = connect(&address, Duration::from_secs(5)).unwrap_err();
            let took = started.elapsed();
            assert!(
                refused(&error) || ip == "::1",
                "{address}: {error:?} is not a refusal"
            );
            assert!(took < PROMPT, "{address} was refused after {took:?}");
        }
    }

    #[test]
    fn an_accepting_loopback_listener_is_connected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        assert!(connect(&address, Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn localhost_reaches_an_ipv4_only_server_without_waiting_on_ipv6() {
        let port = serve("127.0.0.1:0", Duration::ZERO, r#"{"v":4}"#).unwrap();
        let started = Instant::now();
        assert_eq!(
            get(&format!("http://localhost:{port}/")).unwrap(),
            r#"{"v":4}"#
        );
        assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());
    }

    #[test]
    fn localhost_reaches_an_ipv6_only_server() {
        let Some(port) = serve("[::1]:0", Duration::ZERO, r#"{"v":6}"#) else {
            eprintln!("no IPv6 loopback here; skipped");
            return;
        };
        let started = Instant::now();
        assert_eq!(
            get(&format!("http://localhost:{port}/")).unwrap(),
            r#"{"v":6}"#
        );
        assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());
    }

    #[test]
    fn a_stopped_local_server_is_reported_absent_at_once() {
        let port = closed_port();
        for host in ["localhost", "127.0.0.1", "[::1]"] {
            let started = Instant::now();
            assert!(get(&format!("http://{host}:{port}/")).is_err());
            let took = started.elapsed();
            assert!(took < PROMPT, "{host}: absent after {took:?}");
        }
    }

    /// Slow to answer is not absent: the connection is accepted at once and
    /// the request keeps its whole budget.
    #[test]
    fn a_slow_local_server_is_still_heard() {
        let port = serve(
            "127.0.0.1:0",
            Duration::from_millis(800),
            r#"{"slow":true}"#,
        )
        .unwrap();
        assert_eq!(
            get(&format!("http://localhost:{port}/")).unwrap(),
            r#"{"slow":true}"#
        );
    }

    /// Nothing changes for a host that is not this machine: it is resolved
    /// and handed to ureq as it was.
    #[test]
    fn a_remote_host_is_resolved_as_before() {
        let uri: ureq::http::Uri = "http://192.0.2.1:9/".parse().unwrap();
        let config = ureq::Agent::config_builder().build();
        let found = LoopbackFirst::default()
            .resolve(&uri, &config, NextTimeout::default())
            .unwrap();
        assert_eq!(&*found, ["192.0.2.1:9".parse::<SocketAddr>().unwrap()]);
    }
}
