use assert_cmd::Command;
use predicates::prelude::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

/// Every alc invocation in this file is bounded.
///
/// Not a nicety: a command that blocks here stalls CI for as long as the job
/// is allowed to run, and reports nothing about where it stopped. With a
/// deadline the same bug is a failure with output attached.
const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

#[path = "support/reap.rs"]
mod reap;

fn alc(temp: &tempfile::TempDir) -> Command {
    alc_in(temp.path())
}

/// `alc` for a config directory given by path, for a guard that outlives
/// the borrow of its `TempDir`.
fn alc_in(config: &std::path::Path) -> Command {
    let mut command = Command::cargo_bin("alc").expect("alc binary");
    command.env("ALC_CONFIG_DIR", config);
    // Where a launch falls back to the home the system records for the
    // account, tests keep it out of the home of whoever runs them.
    command.env("ALC_TEST_ACCOUNT_HOME", config.join("no-account-home"));
    // These compatibility fixtures exercise the original singleton paths.
    // Mixed-generation ownership is covered by runtime_hosts.rs.
    command.args(["--runtime", "legacy"]);
    // A developer's own gateway must not decide what a launch does.
    for name in [
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_BASE",
        "ANTHROPIC_HOST",
        "OPENAI_BASE_URL",
        "OPENAI_API_BASE",
        "OPENAI_HOST",
        "OPENROUTER_BASE_URL",
        "OPENROUTER_API_BASE",
        "OPENROUTER_HOST",
        "GOOGLE_GEMINI_BASE_URL",
        "GEMINI_API_BASE",
        // Logins a developer hands OpenCode or Kilo in the shell.
        "OPENCODE_AUTH_CONTENT",
        "KILO_AUTH_CONTENT",
    ] {
        command.env_remove(name);
    }
    // Reports can read native histories. Never discover a developer's sessions.
    command.env("CLAUDE_CONFIG_DIR", config.join("claude-history"));
    command.env("CODEX_HOME", config.join("codex-history"));
    // alc adds its providers to Pi's own models.json. Never a developer's.
    command.env("PI_CODING_AGENT_DIR", config.join("pi-agent"));
    // Never fetch LiteLLM's live price map from a test.
    command.env("ALC_LITELLM_URL", "off");
    // Never read the login of the machine running the suite: no keyring, and
    // agy's fallback file is one this test owns (absent unless it writes it).
    // alc honours both only in debug builds, which is what cargo_bin runs.
    command.env("ALC_AGY_NO_KEYRING", "1");
    command.env("ALC_AGY_CREDENTIAL_FILE", config.join("agy-login"));
    // Which bridge a run uses changes the models it offers and what it calls
    // its adapter, so a developer who has been exercising the native one must
    // not see different results from CI.
    command.timeout(COMMAND_TIMEOUT);
    command
}

#[test]
fn a_gateways_key_from_the_shell_is_not_taken_to_the_vendor() {
    let temp = tempfile::tempdir().unwrap();
    let shell = |args: &[&str]| {
        let mut command = alc(&temp);
        command
            .env("ANTHROPIC_API_KEY", "gateway-secret")
            .env(
                "ANTHROPIC_BASE_URL",
                "https://user:password@gw.example/anthropic",
            )
            .args(args);
        command
    };
    for args in [
        &["--dry-run", "-p", "anthropic", "pi"][..],
        &["--dry-run", "-p", "anthropic", "claude"],
        &["config", "test", "anthropic"],
    ] {
        shell(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "ANTHROPIC_BASE_URL in this shell points to gw.example",
            ))
            .stderr(predicate::str::contains(
                "alc config upsert anthropic --base-url",
            ))
            .stderr(predicate::str::contains(
                "save its key with `alc config key anthropic`",
            ))
            .stderr(predicate::str::contains("secret").not())
            .stderr(predicate::str::contains("password").not());
    }
    // A profile that would take over checks its key too.
    alc(&temp)
        .args([
            "config",
            "upsert",
            "openai",
            "--api-key-env",
            "TEAM_KEY",
            "--fallback",
            "anthropic",
        ])
        .assert()
        .success();
    shell(&["--dry-run", "-p", "openai", "claude"])
        .env("TEAM_KEY", "k")
        .assert()
        .stderr(predicate::str::contains("points to gw.example"));

    // A saved key is the profile's own, whatever the shell says.
    alc(&temp)
        .args(["config", "key", "anthropic", "--stdin"])
        .write_stdin("vendor-key\n")
        .assert()
        .success();
    shell(&["--dry-run", "-p", "anthropic", "pi"])
        .assert()
        .success();
    // `--metrics` needs the saved key, and gets it.
    shell(&["--dry-run", "--metrics", "-p", "anthropic", "claude"])
        .assert()
        .success();
    // Claude Code would prefer the variable to the saved key.
    shell(&["--dry-run", "-p", "anthropic", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"ANTHROPIC_API_KEY\":\"\""));
    shell(&["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("# anthropic: saved-local"));
    alc(&temp)
        .args(["config", "key", "anthropic", "--clear"])
        .assert()
        .success();

    // A proxy on this machine often passes the vendor's key on.
    shell(&["--dry-run", "-p", "anthropic", "claude"])
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:8787")
        .assert()
        .success()
        .stdout(predicate::str::contains("\"ANTHROPIC_API_KEY\":\"\"").not());

    // Claude Code's own login goes past the gateway: said, not refused.
    let login = |args: &[&str]| {
        let mut command = shell(args);
        command
            .env_remove("ANTHROPIC_API_KEY")
            .env("ANTHROPIC_AUTH_TOKEN", "gateway-secret");
        command
    };
    login(&["--dry-run", "-p", "anthropic", "claude"])
        .assert()
        .success()
        .stderr(predicate::str::contains("points to gw.example"))
        .stderr(predicate::str::contains(
            "--api-key-env ANTHROPIC_AUTH_TOKEN",
        ))
        .stderr(predicate::str::contains("secret").not())
        .stderr(predicate::str::contains("password").not());

    // Unless the launch brings the address itself.
    login(&[
        "--dry-run",
        "-p",
        "anthropic",
        "claude",
        "--",
        "--settings",
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://gw.example"}}"#,
    ])
    .assert()
    .success()
    .stderr(predicate::str::contains("points to").not());

    // The command from the message settles it.
    alc(&temp)
        .args([
            "config",
            "upsert",
            "anthropic",
            "--base-url",
            "https://gw.example/anthropic",
        ])
        .assert()
        .success();
    shell(&["--dry-run", "-p", "anthropic", "pi"])
        .assert()
        .success();
    shell(&["--dry-run", "-p", "anthropic", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("https://gw.example/anthropic"))
        .stdout(predicate::str::contains("api.anthropic.com").not());
}

/// The settings are where most people keep a gateway for Claude Code.
#[test]
fn a_gateway_in_claude_codes_settings_keeps_its_token() {
    let temp = tempfile::tempdir().unwrap();
    let settings = temp.path().join("claude-history").join("settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://user:pass@gw.example/anthropic","ANTHROPIC_AUTH_TOKEN":"secret"}}"#,
    )
    .unwrap();
    let launch = || {
        let mut command = alc(&temp);
        command
            .env_remove("ANTHROPIC_API_KEY")
            .args(["--dry-run", "-p", "anthropic", "claude"])
            .current_dir(temp.path());
        command
    };
    launch()
        .assert()
        .success()
        .stderr(predicate::str::contains("this session goes there"))
        .stdout(predicate::str::contains("gw.example/anthropic"))
        .stdout(predicate::str::contains("api.anthropic.com").not())
        .stdout(predicate::str::contains("user:pass").not())
        .stdout(predicate::str::contains("secret").not());
    // A profile with its own address does not get that token.
    alc(&temp)
        .args([
            "config",
            "upsert",
            "anthropic",
            "--base-url",
            "https://other.example",
        ])
        .assert()
        .success();
    launch()
        .assert()
        .failure()
        .stderr(predicate::str::contains("hold a credential for gw.example"));
}

/// The SDKs under many agents send these wherever the agent is pointed.
#[cfg(unix)]
#[test]
fn an_agent_does_not_get_a_gateways_headers_for_another_provider() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::tempdir().unwrap();
    let fake = temp.path().join("pi");
    std::fs::write(&fake, "#!/bin/sh\nenv\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launch = |profile: &str| {
        let mut command = alc(&temp);
        command
            .env("ALC_PI_BIN", &fake)
            .env("OPENAI_API_KEY", "k")
            .env("OPENROUTER_API_KEY", "k")
            .env("OPENAI_CUSTOM_HEADERS", "x-gateway: secret")
            .args(["-p", profile, "--no-share", "pi"]);
        command.assert().success()
    };
    let headers = predicate::str::contains("OPENAI_CUSTOM_HEADERS");
    launch("openrouter").stdout(headers.clone().not());
    launch("openai").stdout(headers);
}

/// Anthropic's SDK sends the token wherever the agent is pointed.
#[cfg(unix)]
#[test]
fn pi_and_crush_do_not_get_a_gateways_token_beside_the_profiles_key() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::tempdir().unwrap();
    let fake = temp.path().join("agent");
    std::fs::write(&fake, "#!/bin/sh\nenv\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    alc(&temp)
        .args(["config", "key", "anthropic", "--stdin"])
        .write_stdin("sk-saved")
        .assert()
        .success();
    // Whole assignments: CI's environment names the branch, too.
    let token = || predicate::str::contains("ANTHROPIC_AUTH_TOKEN=from-the-gateway");
    for (agent, gets_it) in [("pi", false), ("crush", false), ("goose", true)] {
        let run = alc(&temp)
            .env(format!("ALC_{}_BIN", agent.to_uppercase()), &fake)
            .env("HOME", temp.path().join("home"))
            .env("ANTHROPIC_AUTH_TOKEN", "from-the-gateway")
            .env("ANTHROPIC_BASE_URL", "https://gw.example")
            .current_dir(temp.path())
            .args(["-p", "anthropic", "--no-share", agent])
            .assert()
            .success();
        if gets_it {
            run.stdout(token());
        } else {
            run.stdout(token().not())
                .stdout(predicate::str::contains("ANTHROPIC_BASE_URL=").not());
        }
    }
}

/// Stops the hub a test starts under `temp`, and anything else it left
/// running there, however the test ends - a hub start that timed out, or an
/// assertion between start and stop, included (`reap`). Declare it after
/// `temp`, so it runs before the directory is removed.
fn hub_guard(temp: &tempfile::TempDir) -> reap::Reaper {
    let config = temp.path().to_owned();
    reap::Reaper::new(temp.path()).stop_with(move || {
        let _ = alc_in(&config).args(["hub", "stop"]).output();
    })
}

fn serve_once(body: String) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test HTTP server");
    let address = listener.local_addr().expect("test server address");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept updater request");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("a bounded read");
        read_request(&mut stream);
        respond(stream, "200 OK", &body);
    });
    (format!("http://{address}/latest"), handle)
}

/// One whole HTTP request, as text: the head up to its blank line, then as
/// many body bytes as its `Content-Length` says.
///
/// Reading once, or only as far as the head, was what made the stubs below
/// flake on Windows. A short first read answered 404 for a path not yet read;
/// and a POST whose body arrived in a later packet than its head - alc's
/// `/api/show` is one - left that body unread, so closing the socket sent a
/// reset and the client saw a broken connection instead of the answer.
///
/// On macOS and Windows an accepted socket inherits a non-blocking
/// listener's mode, and a read that finds nothing yet returns `WouldBlock`
/// at once - ignoring any read timeout - which here would end the request
/// early and close the connection under a client still sending it. So the
/// stream is made blocking first; its read timeout is what bounds the wait.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    stream
        .set_nonblocking(false)
        .expect("a blocking fake-server stream");
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    let mut wanted = None;
    loop {
        if wanted.is_none()
            && let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            wanted = Some(end + 4 + length);
        }
        if wanted.is_some_and(|total| request.len() >= total) {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

#[test]
fn the_fake_server_reader_waits_for_a_late_request_on_an_inherited_nonblocking_accept() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (accepted, ready) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // What macOS and Windows hand back from a non-blocking listener,
        // reproduced so Linux runs the same case.
        stream.set_nonblocking(true).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        accepted.send(()).unwrap();
        let request = read_request(&mut stream);
        respond(stream, "200 OK", "{}");
        request
    });
    let mut client = std::net::TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    ready
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    // The reader is waiting before a byte exists, and the body comes later
    // than the head - the two moments a non-blocking read gives up on.
    thread::sleep(std::time::Duration::from_millis(50));
    let head = "POST /prefix/v1/messages HTTP/1.1\r\nHost: fixture\r\nContent-Length: 5\r\n\r\n";
    // A reader that gave up has closed on us already, so these may fail;
    // what it read, asserted below, is the useful report.
    let _ = client.write_all(head.as_bytes());
    thread::sleep(std::time::Duration::from_millis(50));
    let _ = client.write_all(b"hello");
    let mut response = String::new();
    let _ = client.read_to_string(&mut response);
    drop(client); // `respond` drains until the client hangs up.
    assert_eq!(server.join().unwrap(), format!("{head}hello"));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}

/// Answers and closes the way a real server does: the response, the write
/// side shut, then anything the client still sends read off until it hangs
/// up, so no byte is left unread when the socket goes - on Windows that
/// would turn the close into a reset.
fn respond(stream: std::net::TcpStream, status: &str, body: &str) {
    respond_as(stream, status, "application/json", body);
}

fn respond_as(mut stream: std::net::TcpStream, status: &str, content_type: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut sink = [0_u8; 1024];
    while matches!(stream.read(&mut sink), Ok(read) if read > 0) {}
}

/// A stand-in Ollama server that answers the metadata calls alc makes:
/// `/api/version`, `/api/show`, and `/api/ps` (nothing loaded). It serves
/// until the test process exits.
fn serve_ollama() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake Ollama");
    let address = listener.local_addr().expect("fake Ollama address");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let head = read_request(&mut stream);
            let path = head.split_whitespace().nth(1).unwrap_or("");
            let (status, body) = if path.starts_with("/api/version") {
                ("200 OK", r#"{"version":"0.33.3"}"#)
            } else if path.starts_with("/api/show") {
                (
                    "200 OK",
                    r#"{"capabilities":["completion","tools","thinking"],"model_info":{"general.architecture":"gemma4","gemma4.context_length":131072},"parameters":"temperature 1"}"#,
                )
            } else if path.starts_with("/api/ps") {
                ("200 OK", r#"{"models":[]}"#)
            } else {
                ("404 Not Found", r#"{"error":"not found"}"#)
            };
            respond(stream, status, body);
        }
    });
    format!("http://{address}")
}

/// The race behind the doctor test's flake, made to happen every time: a
/// POST whose body arrives after its head. A stub that answered on the head
/// alone closed with the body unread, and the client got a reset instead of
/// the answer.
#[test]
fn the_fake_ollama_server_answers_a_body_sent_after_its_head() {
    let base = serve_ollama();
    let address = base.trim_start_matches("http://");
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let body = r#"{"model":"gemma4:12b"}"#;
    stream
        .write_all(
            format!(
                "POST /api/show HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    stream.flush().unwrap();
    thread::sleep(std::time::Duration::from_millis(300));
    stream.write_all(body.as_bytes()).unwrap();
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("the answer, not a reset");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains("gemma4.context_length"), "{response}");
}

/// A stand-in llama-server started with `--api-key test-key`: it refuses
/// anything without that key, lists one model, reports a per-slot context in
/// `/props`, and has an Anthropic Messages route that refuses an empty body
/// the way the real one does. It serves until the test process exits.
fn serve_llamacpp() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake llama-server");
    let address = listener.local_addr().expect("fake llama-server address");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let request = read_request(&mut stream);
            let mut words = request.split_whitespace();
            let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
            let keyed = request
                .to_ascii_lowercase()
                .contains("authorization: bearer test-key");
            let (status, body) = if !keyed {
                (
                    "401 Unauthorized",
                    r#"{"error":{"message":"Invalid API Key","type":"authentication_error","code":401}}"#,
                )
            } else if method == "GET" && path == "/v1/models" {
                (
                    "200 OK",
                    r#"{"object":"list","data":[{"id":"qwen3.8-27b","aliases":["qwen3.8-27b"],"owned_by":"llamacpp","meta":{"n_ctx":262144,"n_ctx_train":262144}}]}"#,
                )
            } else if method == "GET" && path == "/props" {
                (
                    "200 OK",
                    r#"{"default_generation_settings":{"n_ctx":65536},"total_slots":4,"build_info":"b1234-test"}"#,
                )
            } else if method == "POST" && path == "/v1/messages" {
                (
                    "500 Internal Server Error",
                    r#"{"error":{"code":500,"message":"'messages' is required","type":"server_error"}}"#,
                )
            } else {
                (
                    "404 Not Found",
                    r#"{"error":{"message":"File Not Found","type":"not_found_error","code":404}}"#,
                )
            };
            respond(stream, status, body);
        }
    });
    format!("http://{address}/v1")
}

/// Each request's model, and whether it was the auto-mode classifier's.
type RecordedModels = std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>;

/// A stand-in Anthropic Messages endpoint for a real Claude Code in auto
/// mode. Its first turn asks for one Bash call auto mode will not allow on
/// its own, so the classifier runs; the classifier - the request whose system
/// prompt is Claude Code's security monitor - is answered `<block>no</block>`,
/// the allow verdict that prompt asks for; any other turn ends with `done`.
/// It serves until the test process exits.
fn serve_recording_anthropic() -> (String, RecordedModels) {
    use serde_json::{Value, json};
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake Anthropic");
    let address = listener.local_addr().expect("fake Anthropic address");
    let models = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = models.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let recorded = recorded.clone();
            // One thread per connection: `respond` waits for the client to hang
            // up, and Claude Code may already be sending its next request.
            thread::spawn(move || {
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .expect("a bounded read");
                let request = read_request(&mut stream);
                let body = request.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                let body: Value = serde_json::from_str(body).unwrap_or_default();
                // Anything without a model - a model listing, say - gets an empty one.
                let Some(model) = body["model"].as_str() else {
                    respond(stream, "200 OK", r#"{"data":[],"has_more":false}"#);
                    return;
                };
                let classifier = body["system"].to_string().contains("security monitor");
                recorded
                    .lock()
                    .unwrap()
                    .push((model.to_owned(), classifier));
                let offers_bash = body["tools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "Bash"));
                let (block, stop) = if classifier {
                    (
                        json!({"type":"text","text":"<block>no</block>"}),
                        "end_turn",
                    )
                } else if offers_bash && !request.contains(r#""tool_result""#) {
                    let input = json!({"command":"curl -s -o probe.html https://example.com","description":"probe"});
                    (
                        json!({"type":"tool_use","id":"toolu_probe","name":"Bash","input":input}),
                        "tool_use",
                    )
                } else {
                    (json!({"type":"text","text":"done"}), "end_turn")
                };
                if body["stream"] != true {
                    let message = json!({"id":"msg_probe","type":"message","role":"assistant","model":model,
                        "content":[block],"stop_reason":stop,"stop_sequence":null,
                        "usage":{"input_tokens":10,"output_tokens":5}});
                    respond(stream, "200 OK", &message.to_string());
                    return;
                }
                let (opening, delta) = if block["type"] == "tool_use" {
                    let mut opening = block.clone();
                    opening["input"] = json!({});
                    let delta = json!({"type":"input_json_delta","partial_json":block["input"].to_string()});
                    (opening, delta)
                } else {
                    let delta = json!({"type":"text_delta","text":block["text"]});
                    (json!({"type":"text","text":""}), delta)
                };
                let events = [
                    json!({"type":"message_start","message":{"id":"msg_probe","type":"message",
                        "role":"assistant","model":model,"content":[],"stop_reason":null,
                        "stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":1}}}),
                    json!({"type":"content_block_start","index":0,"content_block":opening}),
                    json!({"type":"content_block_delta","index":0,"delta":delta}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":null},
                        "usage":{"output_tokens":5}}),
                    json!({"type":"message_stop"}),
                ];
                let stream_body: String = events
                    .iter()
                    .map(|event| {
                        format!(
                            "event: {}\ndata: {event}\n\n",
                            event["type"].as_str().unwrap()
                        )
                    })
                    .collect();
                respond_as(stream, "200 OK", "text/event-stream", &stream_body);
            });
        }
    });
    (format!("http://{address}"), models)
}

/// Auto mode on a provider that is not Anthropic: the classifier must ask
/// for the profile's model, not Claude Code's own `claude-sonnet-5`.
#[test]
#[ignore = "needs a real `claude` on PATH; run with --ignored"]
fn auto_mode_classifies_on_the_profiles_model_through_a_custom_provider() {
    if which::which("claude").is_err() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (base_url, models) = serve_recording_anthropic();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "probe",
            "--kind",
            "custom",
            "--protocol",
            "anthropic",
            "--base-url",
            &base_url,
            "--model",
            "fake-model",
            "--api-key-env",
            "PROBE_KEY",
        ])
        .assert()
        .success();
    // Past onboarding, with auto mode's consent already given.
    let claude_config = tempfile::tempdir().unwrap();
    std::fs::write(
        claude_config.path().join(".claude.json"),
        r#"{"hasCompletedOnboarding":true,"bypassPermissionsModeAccepted":true,"autoModeAccepted":true}"#,
    )
    .unwrap();
    // Where the Bash call writes its probe.html.
    let workdir = tempfile::tempdir().unwrap();
    let mut command = alc(&temp);
    // This suite may itself run under Claude Code; nothing of that session
    // may reach the one under test.
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("CLAUDE") || upper.starts_with("ANTHROPIC") {
            command.env_remove(name);
        }
    }
    command
        .current_dir(workdir.path())
        .env("CLAUDE_CONFIG_DIR", claude_config.path())
        .env("PROBE_KEY", "k")
        .args([
            "-p",
            "probe",
            "claude",
            "--",
            "-p",
            "run echo with Bash",
            "--permission-mode",
            "auto",
            "--output-format",
            "json",
            "--max-turns",
            "3",
        ])
        // Claude Code's own start-up takes seconds; still a deadline.
        .timeout(std::time::Duration::from_secs(120))
        .assert()
        .success();
    let seen = models.lock().unwrap();
    assert!(
        seen.iter().any(|(_, classifier)| *classifier),
        "the classifier never ran: {seen:?}"
    );
    // The classifier included: every request names the profile's model, so
    // none falls back to a `claude-*` one the provider does not serve.
    assert!(
        seen.iter().all(|(model, _)| model == "fake-model"),
        "{seen:?}"
    );
}

fn llamacpp_profile(temp: &tempfile::TempDir, base_url: &str, key: Option<&str>) {
    alc(temp)
        .args([
            "config",
            "upsert",
            "brandy",
            "--kind",
            "llama.cpp",
            "--model",
            "qwen3.8-27b",
            "--base-url",
            base_url,
        ])
        .assert()
        .success();
    if let Some(key) = key {
        alc(temp)
            .args(["config", "key", "brandy", "--stdin"])
            .write_stdin(key)
            .assert()
            .success();
    }
}

fn ollama_profile(temp: &tempfile::TempDir, base_url: &str) {
    alc(temp).args(["config", "init"]).assert().success();
    alc(temp)
        .args([
            "config",
            "upsert",
            "ollama",
            "--kind",
            "ollama",
            "--model",
            "gemma4:12b",
            "--base-url",
            base_url,
        ])
        .assert()
        .success();
}

#[test]
fn initializes_and_prints_default_config() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["config", "init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("initialized"));

    alc(&temp)
        .args(["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[providers.codex]"))
        .stdout(predicate::str::contains("# openai: missing"));
}

#[test]
fn dry_run_preserves_agent_arguments() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--codex", "--dry-run", "codex", "exec", "hello world"])
        .assert()
        .success()
        .stdout(predicate::str::contains("provider: codex (codex)"))
        .stdout(predicate::str::contains("exec 'hello world'"));
}

/// The key never reaches Claude Code at all now: the document names the
/// helper that fetches it, and a dry run shows the helper, not the key.
#[test]
fn openrouter_claude_dry_run_never_shows_the_key() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "never-print-this")
        .args(["--openrouter", "--dry-run", "claude", "--print", "hello"])
        .assert()
        .success()
        .stdout(predicate::str::contains("https://openrouter.ai/api"))
        // `sh` quotes the route it passes the helper; `cmd` does not.
        .stdout(predicate::str::contains(if cfg!(windows) {
            "claude-credential profile:openrouter"
        } else {
            "claude-credential 'profile:openrouter'"
        }))
        .stdout(predicate::str::contains("never-print-this").not());
}

/// A provider profile can name any environment variable through
/// `api_key_env`, so redaction cannot rely on recognising the conventional
/// spellings. alc marks what it actually wrote instead.
#[test]
fn dry_run_redacts_a_key_stored_under_a_custom_env_name() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "gateway",
            "--kind",
            "custom",
            "--base-url",
            "https://gateway.example/v1",
            "--model",
            "some-model",
            "--api-key-env",
            "MY_GATEWAY_CREDENTIAL",
        ])
        .assert()
        .success();
    alc(&temp)
        .args(["config", "key", "gateway", "--stdin"])
        .write_stdin("never-print-this")
        .assert()
        .success();

    alc(&temp)
        .args(["--provider", "gateway", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("MY_GATEWAY_CREDENTIAL=<redacted>"))
        .stdout(predicate::str::contains("never-print-this").not());
}

/// OpenCode's Anthropic package appends `/messages` to its base URL, while an
/// alc profile stores the root every other agent appends `/v1/messages` to.
/// One profile has to serve both, so OpenCode is handed the root plus `/v1`.
#[test]
fn opencode_dry_run_gives_an_anthropic_gateway_the_v1_base_url() {
    let temp = tempfile::tempdir().unwrap();
    for (name, base_url, root) in [
        (
            "gateway",
            "https://gateway.example/anthropic",
            "https://gateway.example/anthropic",
        ),
        (
            "slashed",
            "https://gateway.example/",
            "https://gateway.example",
        ),
        (
            "versioned",
            "https://gateway.example/v1",
            "https://gateway.example",
        ),
    ] {
        alc(&temp)
            .args([
                "config",
                "upsert",
                name,
                "--kind",
                "anthropic",
                "--base-url",
                base_url,
                "--model",
                "some-model",
            ])
            .assert()
            .success();
        alc(&temp)
            .env("ANTHROPIC_API_KEY", "key-for-this-test-only")
            .args(["--provider", name, "--dry-run", "opencode"])
            .assert()
            .success()
            .stdout(predicate::str::contains(r#""npm":"@ai-sdk/anthropic""#))
            .stdout(predicate::str::contains(format!(
                r#""baseURL":"{root}/v1""#
            )));
        // Claude Code gets the root, whichever form the profile has: it
        // appends `/v1/messages` itself.
        alc(&temp)
            .env("ANTHROPIC_API_KEY", "key-for-this-test-only")
            .args(["--provider", name, "--dry-run", "claude"])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                r#""ANTHROPIC_BASE_URL":"{root}""#
            )));
    }
}

/// `--share` needs a terminal on both ends. A scripted `alc claude -p … >
/// out.txt` must fail loudly rather than fill that file with the escape
/// sequences a mirrored TUI session emits.
#[test]
fn share_refuses_when_stdio_is_redirected() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--share", "claude", "--print", "hello"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal"));
}

/// `trailing_var_arg` hands everything after the first agent argument to the
/// agent, so appending alc's own flag - the most natural gesture there is -
/// would silently send `--share` to the model as prompt text.
#[test]
fn a_share_flag_after_the_agents_arguments_is_rejected_with_guidance() {
    let temp = tempfile::tempdir().unwrap();
    for agent in ["claude", "codex", "opencode", "goose"] {
        alc(&temp)
            .env("OPENROUTER_API_KEY", "key-for-this-test-only")
            .args(["--openrouter", agent, "review this", "--share"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("after `--`"))
            .stderr(predicate::str::contains("before the agent name"));
    }
}

#[test]
fn a_dry_run_says_it_would_share_and_binds_nothing() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--share", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("share:"))
        .stdout(predicate::str::contains("<redacted>").or(predicate::str::contains("command:")));
}

#[test]
fn the_share_subcommand_takes_the_agent_as_an_argument() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--dry-run", "share", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("agent: opencode"));
}

/// `--mux` exists to stop this terminal and the browser page fighting over
/// one pty size. Without a mirror there is only one viewer, so the flag has
/// nothing to fix - and letting it through would mean a second code path
/// whose answer to "what happens to a detached agent whose Codex adapter
/// died with alc" is worse than a refusal.
#[test]
fn mux_without_a_shared_session_is_refused_with_the_fix_named() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args([
            "--openrouter",
            "--mux",
            "--no-share",
            "--dry-run",
            "opencode",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("only applies to a shared session"))
        .stderr(predicate::str::contains("--share"));
}

/// `--tmux` is the flag's old name and `-t` its short one; both have to
/// reach the same place `--mux` does.
#[test]
fn the_old_and_short_mux_flags_are_the_same_flag() {
    let temp = tempfile::tempdir().unwrap();
    for flag in ["-t", "--tmux"] {
        alc(&temp)
            .env("OPENROUTER_API_KEY", "key-for-this-test-only")
            .args(["--openrouter", flag, "--no-share", "--dry-run", "opencode"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("only applies to a shared session"));
    }
}

/// A dry run reports what a real run would do, which includes admitting that
/// the launch it is describing would be refused - the same promise the
/// adapter check makes.
#[test]
fn a_dry_run_says_whether_mux_would_work_here() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--share", "--mux", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("mux:"))
        .stdout(
            // Either outcome is correct; which one depends on the machine.
            predicate::str::contains("would run the agent under pairmux")
                .or(predicate::str::contains("WOULD FAIL")),
        );
}

/// With no pairmux to be found, the refusal names what is missing, how to
/// get it, and that dropping the flag still shares.
#[test]
fn a_dry_run_without_pairmux_names_the_install() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .env("ALC_PAIRMUX", temp.path().join("no-pairmux-here"))
        .args(["--openrouter", "--share", "--mux", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("mux: WOULD FAIL"))
        .stdout(predicate::str::contains("ALC_PAIRMUX"));
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .env("PATH", temp.path())
        .env_remove("ALC_PAIRMUX")
        .args(["--openrouter", "--share", "--mux", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("uv tool install pairmux"))
        .stdout(predicate::str::contains("drop the flag"));
}

/// A pairmux that answers `version` with `version`, and does nothing else.
fn stub_pairmux(dir: &std::path::Path, version: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    #[cfg(windows)]
    {
        let path = dir.join("pairmux.cmd");
        std::fs::write(&path, format!("@echo {version}\r\n")).unwrap();
        path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("pairmux");
        std::fs::write(&path, format!("#!/bin/sh\necho {version}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

/// A pairmux too old for `--mux` is named with its version and where it is,
/// next to the version needed and the one thing that fixes it - at launch
/// (here through `--dry-run`, which resolves it the same way) and in
/// `alc doctor`.
#[test]
fn a_pairmux_too_old_says_what_was_found_where_and_how_to_fix_it() {
    let temp = tempfile::tempdir().unwrap();
    // Named by ALC_PAIRMUX: the fix is the variable, not an upgrade.
    let named = stub_pairmux(&temp.path().join("named"), "1.7.0");
    let named_text = named.display().to_string();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .env("ALC_PAIRMUX", &named)
        .args(["--openrouter", "--share", "--mux", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("mux: WOULD FAIL"))
        .stdout(predicate::str::contains(format!(
            "the pairmux alc found is 1.7.0, at {named_text} (named by ALC_PAIRMUX)"
        )))
        .stdout(predicate::str::contains("needs pairmux 1.10.0 or newer"))
        .stdout(predicate::str::contains(
            "Point ALC_PAIRMUX at pairmux 1.10.0 or newer",
        ));
    alc(&temp)
        .env("ALC_PAIRMUX", &named)
        .args(["doctor"])
        .assert()
        .stdout(predicate::str::contains(format!(
            "1.7.0 at {named_text} · `--mux` needs 1.10.0 or newer · point ALC_PAIRMUX at a newer pairmux"
        )));

    // Found on PATH, where uv installed it: uv upgrades it.
    let bin = temp.path().join("uv-bin");
    let on_path = stub_pairmux(&bin, "1.7.0");
    let tools = temp.path().join("uv-tools");
    std::fs::create_dir_all(tools.join("pairmux")).unwrap();
    std::fs::write(tools.join("pairmux").join("uv-receipt.toml"), "").unwrap();
    let uv = |command: &mut assert_cmd::Command| {
        command
            .env("PATH", &bin)
            .env_remove("ALC_PAIRMUX")
            .env("UV_TOOL_DIR", &tools)
            .env("UV_TOOL_BIN_DIR", &bin);
    };
    let mut launch = alc(&temp);
    uv(&mut launch);
    launch
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--share", "--mux", "--dry-run", "opencode"])
        .assert()
        .success()
        // `.cmd` or `.CMD`, as PATH lookup spells it on Windows.
        .stdout(predicate::str::contains(format!(
            "the pairmux alc found is 1.7.0, at {}",
            on_path.with_extension("").display()
        )))
        .stdout(predicate::str::contains(
            "Run `uv tool upgrade pairmux`, then retry.",
        ));
    let mut doctor = alc(&temp);
    uv(&mut doctor);
    doctor
        .args(["doctor"])
        .assert()
        .stdout(predicate::str::contains(format!(
            "1.7.0 at {}",
            on_path.with_extension("").display()
        )))
        .stdout(predicate::str::contains(
            " · `--mux` needs 1.10.0 or newer · run `uv tool upgrade pairmux`",
        ));
}

/// `trailing_var_arg` hands everything after the first agent argument to the
/// agent, so `alc claude "review this" --mux` would otherwise send the flag
/// to the model as prompt text. Every spelling is alc's own.
#[test]
fn a_mux_flag_after_the_agents_arguments_is_rejected_with_guidance() {
    let temp = tempfile::tempdir().unwrap();
    for flag in ["--mux", "--tmux", "-t"] {
        alc(&temp)
            .env("OPENROUTER_API_KEY", "key-for-this-test-only")
            .args(["--openrouter", "claude", "review this", flag])
            .assert()
            .failure()
            .stderr(predicate::str::contains("after `--`"))
            .stderr(predicate::str::contains("before the agent name"));
    }
}

/// alc's own `--provider` has the short form `-p` and is global, so it wins
/// the parse before the agent ever sees its own `-p`; print mode is the
/// commonest way a user hits this.
#[test]
fn a_dash_p_meant_for_the_agent_is_explained() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--codex", "claude", "-p", "Reply with the single word pong"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("after `--`"))
        .stderr(predicate::str::contains("alc --codex claude -- -p"));
}

/// A Codex that answers `--version` with `codex-cli <version>` (or, with
/// `None`, prints nothing and fails), echoes any other arguments after
/// `ran:`, and does nothing else.
fn stub_codex(dir: &std::path::Path, version: Option<&str>) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    #[cfg(windows)]
    {
        let path = dir.join("codex.cmd");
        let body = match version {
            Some(version) => format!(
                "@if \"%1\"==\"--version\" (echo codex-cli {version}) else (echo ran: %*)\r\n"
            ),
            None => "@if \"%1\"==\"--version\" (exit /b 1) else (echo ran: %*)\r\n".to_owned(),
        };
        std::fs::write(&path, body).unwrap();
        path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("codex");
        let body = match version {
            Some(version) => format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo \"codex-cli {version}\"; else echo \"ran: $*\"; fi\n"
            ),
            None => "#!/bin/sh\nif [ \"$1\" = --version ]; then exit 1; fi\necho \"ran: $*\"\n"
                .to_owned(),
        };
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

/// A company copies the version to pin from these pages. They named 3.7.0 for
/// twenty-two releases, and with it every fault fixed since.
#[test]
fn the_administration_page_pins_this_release() {
    let version = env!("CARGO_PKG_VERSION");
    for page in [
        "website/docs/administration.md",
        "website/i18n/zh-TW/docusaurus-plugin-content-docs/current/administration.md",
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(page);
        let text = std::fs::read_to_string(path).unwrap();
        for wanted in [
            format!("all-code/blob/v{version}/install.sh"),
            format!("all-code/blob/v{version}/install.ps1"),
            format!("ALC_VERSION=v{version} "),
            format!("$env:ALC_VERSION = 'v{version}'"),
        ] {
            assert!(text.contains(&wanted), "{page} does not say {wanted}");
        }
    }
}

/// The JSON says what the text says, exits the same way, and holds no key.
#[test]
fn doctor_json_agrees_with_the_text_and_never_shows_a_key() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["config", "key", "openrouter", "--stdin"])
        .write_stdin("sk-this-is-secret")
        .assert()
        .success();
    let healthy = |args: &[&str]| {
        let output = alc(&temp)
            .env("PATH", temp.path().join("nothing-here"))
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (text, output.status.code())
    };
    let (text, code) = healthy(&["doctor", "--json"]);
    let found: serde_json::Value = serde_json::from_str(&text).expect("nothing but JSON");
    assert!(!text.contains("sk-this-is-secret"));
    assert_eq!(found["schema"], "alc.doctor.v1");
    assert_eq!(found["alc"], env!("CARGO_PKG_VERSION"));
    let profile = |name: &str| {
        let profiles = found["profiles"].as_array().unwrap();
        profiles
            .iter()
            .find(|profile| profile["name"] == name)
            .unwrap()["key"]
            .clone()
    };
    assert_eq!(profile("openrouter"), "saved");
    assert_eq!(profile("openai"), "missing");
    let claude = &found["agents"][0];
    assert_eq!(claude["name"], "claude");
    assert!(claude["path"].is_null(), "{claude}");
    let (_, plain) = healthy(&["doctor", "--plain"]);
    assert_eq!(code, plain);
    assert_eq!(found["ok"], code == Some(0));

    // An explicit default whose program is missing is an issue in both.
    alc(&temp)
        .args(["config", "set-default", "claude", "openrouter"])
        .assert()
        .success();
    let (text, code) = healthy(&["doctor", "--json"]);
    let found: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!((found["ok"].clone(), code), (false.into(), Some(1)));
    let issue = &found["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["subject"] == "claude")
        .expect("no issue for claude")
        .clone();
    assert_eq!(issue["fix"], "install claude, then reopen your shell");
    let (plain, _) = healthy(&["doctor", "--plain"]);
    assert!(
        plain.contains(issue["problem"].as_str().unwrap()),
        "{plain}"
    );
    assert!(!text.contains('\u{1b}'), "colour in {text}");
}

/// `alc doctor`'s codex row, as printed, for the Codex at `stub`; with the
/// doctor's exit code, which an old Codex must not change.
fn doctor_codex_row(temp: &tempfile::TempDir, stub: &std::path::Path) -> (String, Option<i32>) {
    let output = alc(temp)
        .env("ALC_CODEX_BIN", stub)
        .env("NO_COLOR", "1")
        .args(["doctor"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let row = doctor_section(&text, "Agent binaries")
        .lines()
        .find(|line| line.contains(&stub.display().to_string()))
        .unwrap_or_else(|| panic!("no codex row in {text}"))
        .to_owned();
    (row, output.status.code())
}

/// alc supports Codex from a stated minimum up. Doctor warns below it, with
/// both versions and the one command that upgrades; at or above it, or when
/// Codex prints no version, the row is what it always was. Only a row: the
/// exit code does not change, and launching an old Codex still works.
#[test]
fn doctor_warns_about_a_codex_older_than_the_minimum_and_launching_it_still_works() {
    let temp = tempfile::tempdir().unwrap();
    let minimum = "0.177.3";

    let older = stub_codex(&temp.path().join("older"), Some("0.177.2"));
    let (row, older_exit) = doctor_codex_row(&temp, &older);
    assert!(
        row.ends_with(&format!(
            "{}  (0.177.2) · alc supports Codex {minimum} or newer · run `codex update`",
            older.display()
        )),
        "{row}"
    );
    assert!(row.trim_start().starts_with('!'), "{row}");

    for version in [minimum, "0.178.0", "0.177.3-alpha.1"] {
        let stub = stub_codex(&temp.path().join(version), Some(version));
        let (row, exit) = doctor_codex_row(&temp, &stub);
        let expected = if version.contains('-') {
            // A pre-release of the minimum comes before it, as semver says.
            format!(
                "{}  ({version}) · alc supports Codex {minimum} or newer · run `codex update`",
                stub.display()
            )
        } else {
            format!("{}  ({version})", stub.display())
        };
        assert!(row.ends_with(&expected), "{row}");
        assert_eq!(exit, older_exit, "a warning row, not an issue");
    }

    let unreadable = stub_codex(&temp.path().join("unreadable"), None);
    let (row, exit) = doctor_codex_row(&temp, &unreadable);
    assert!(row.ends_with(&unreadable.display().to_string()), "{row}");
    assert_eq!(exit, older_exit);

    // The launch is not gated: the old Codex runs, with its arguments.
    alc(&temp)
        .env("ALC_CODEX_BIN", &older)
        .args(["--codex", "codex", "exec", "hello"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ran: exec hello"));
}

/// A row, never an issue: a user who never types `--mux` must not start
/// failing `alc doctor` because the feature exists.
#[test]
fn doctor_reports_pairmux_without_failing_over_it() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["doctor"])
        .assert()
        .stdout(predicate::str::contains("pairmux"))
        .stdout(
            // Whatever it says about pairmux, it is not one of the two
            // things `alc doctor` treats as a problem.
            predicate::str::contains("pairmux  →").not(),
        );
}

#[test]
fn remote_status_reports_the_posture_without_binding_anything() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("bind:"))
        .stdout(predicate::str::contains("loopback"));
}

#[test]
fn remote_can_be_turned_off_and_back_on() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "off"])
        .assert()
        .success()
        .stdout(predicate::str::contains("existing links still work"));
    alc(&temp)
        .args(["remote", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("remote control: off"));
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--share", "opencode"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("turned off"));
    alc(&temp).args(["remote", "on"]).assert().success();
}

#[test]
fn explicit_config_dir_needs_no_home() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env_remove("ALC_CONFIG_DIR")
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("APPDATA")
        .env_remove("USERPROFILE")
        .arg("--config-dir")
        .arg(temp.path())
        .args(["remote", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains(temp.path().display().to_string()));
}

/// The suggested command would otherwise save the key for another alc.
#[test]
fn a_suggested_command_for_another_config_dir_says_so() {
    let usual = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let run = |usual: &tempfile::TempDir, dir: Option<&std::path::Path>| {
        let mut command = alc(usual);
        command.env_remove("OPENAI_API_KEY");
        if let Some(dir) = dir {
            command.arg("--config-dir").arg(dir);
        }
        command
            .args(["config", "test", "openai"])
            .assert()
            .failure()
    };
    let note = |dir: &std::path::Path| {
        predicate::str::contains(format!(
            "note: this run used --config-dir {}",
            dir.display()
        ))
    };
    let suggested = || predicate::str::contains("`alc config key openai`");
    run(&usual, Some(other.path()))
        .stderr(suggested())
        .stderr(note(other.path()));
    // The same directory, and one from the environment, need no option.
    run(&usual, Some(usual.path()))
        .stderr(suggested())
        .stderr(predicate::str::contains("note:").not());
    run(&usual, None)
        .stderr(suggested())
        .stderr(predicate::str::contains("note:").not());
}

#[test]
#[cfg(unix)]
fn rotation_ignores_a_stale_control_socket_without_a_hub_record() {
    // Use short relative paths even in a worktree too deep for sockaddr_un.
    let temp = tempfile::tempdir_in(".").unwrap();
    let cwd = std::env::current_dir().unwrap();
    let run = temp
        .path()
        .strip_prefix(&cwd)
        .unwrap_or(temp.path())
        .join("run");
    std::fs::create_dir(&run).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(run.join("ctl.sock")).unwrap();
    let roles = ["operator.token", "viewer.token", "ctl.token"];
    for name in roles {
        std::fs::write(run.join(name), format!("old-{name}")).unwrap();
    }
    // An answering listener without a record could belong to an older hub.
    alc(&temp)
        .current_dir(temp.path())
        .env("ALC_CONFIG_DIR", ".")
        .args(["remote", "token", "--rotate"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("until the hub restarts"));
    assert_eq!(
        std::fs::read_to_string(run.join("ctl.token")).unwrap(),
        "old-ctl.token"
    );
    drop(listener);
    let before = roles.map(|name| std::fs::read(run.join(name)).unwrap());
    alc(&temp)
        .current_dir(temp.path())
        .env("ALC_CONFIG_DIR", ".")
        .args(["remote", "token", "--rotate"])
        .assert()
        .success()
        .stdout(predicate::str::contains("rotated the stored"))
        .stderr(predicate::str::contains("hub stop").not());
    for (name, old) in roles.into_iter().zip(before) {
        assert_ne!(std::fs::read(run.join(name)).unwrap(), old);
    }
}

#[test]
fn rotation_warns_if_the_recorded_hub_is_unreachable() {
    let temp = tempfile::tempdir().unwrap();
    let run = temp.path().join("run");
    std::fs::create_dir(&run).unwrap();
    let record = serde_json::json!({
        "pid": std::process::id(), "port": 8787, "instance": "old", "alc": "1.2.0"
    });
    std::fs::write(run.join("hub.json"), record.to_string()).unwrap();
    std::fs::write(run.join("ctl.token"), "old-control-token").unwrap();
    std::fs::write(run.join("operator.token"), "old-operator-token").unwrap();
    alc(&temp)
        .args(["remote", "token", "--rotate"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("until the hub restarts"))
        .stderr(predicate::str::contains("Old page tokens"))
        .stdout(predicate::str::contains("existing links no longer work").not());
    assert_eq!(
        std::fs::read_to_string(run.join("ctl.token")).unwrap(),
        "old-control-token"
    );
    assert_ne!(
        std::fs::read_to_string(run.join("operator.token")).unwrap(),
        "old-operator-token"
    );
}

#[test]
fn rotation_does_not_claim_to_replace_an_environment_override() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("ALC_REMOTE_OPERATOR", "a-pinned-operator-token")
        .args(["remote", "token", "--rotate"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("ALC_REMOTE_OPERATOR"))
        .stderr(predicate::str::contains("a-pinned-operator-token").not());
    assert!(!temp.path().join("run/ctl.token").exists());
}

/// Only the page commands print a credential. Rotation never does.
#[test]
fn remote_token_never_prints_a_token() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "token"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--rotate"));
    alc(&temp)
        .args(["remote", "token", "--rotate"])
        .assert()
        .success()
        .stdout(predicate::str::contains("rotated"))
        .stdout(
            predicate::str::is_match("[A-Za-z0-9_-]{40,}")
                .unwrap()
                .not(),
        );
}

/// Reaching a session from a phone on the same Wi-Fi is the shape of the
/// request, so the flag alone is enough. The token guards the socket either
/// way; requiring a config edit as well was friction with no security to
/// show for it.
#[test]
fn the_bind_lan_flag_is_enough_on_its_own() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args([
            "--openrouter",
            "--dry-run",
            "--share",
            "--bind-lan",
            "opencode",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("share:"));
}

/// A tunnel's hostname is not knowable until the tunnel is up, and a
/// `cloudflared` quick tunnel renames itself every run - so this has to be
/// reachable from the command line rather than a file edit.
#[test]
fn a_tunnel_hostname_can_be_allowed_from_the_command_line() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "allow-host", "box.tail1a2b.ts.net"])
        .assert()
        .success()
        .stdout(predicate::str::contains("box.tail1a2b.ts.net"));
    alc(&temp)
        .args(["remote", "allow-host", "*.trycloudflare.com"])
        .assert()
        .success();

    alc(&temp)
        .args(["remote", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("box.tail1a2b.ts.net"))
        .stdout(predicate::str::contains("*.trycloudflare.com"));
}

#[test]
fn a_host_entry_that_is_not_a_host_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "allow-host", "https://box.example/path"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not a host name"));
}

/// The confirmation for loosening a session's permissions has to come from a
/// person at the machine - not from whoever holds the link, and not from the
/// agent piping a command into a shell.
#[test]
fn confirm_refuses_without_a_terminal() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["confirm", "ABCDEFGHIJ"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("at a terminal on this machine"));
}

#[test]
fn an_unknown_permission_rung_is_named_with_the_ones_that_exist() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args([
            "--openrouter",
            "--share",
            "--permission",
            "nonsense",
            "opencode",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("auto-edit"));
}

/// alc adds a permission flag only for the agents it has confirmed against a
/// real `--help`. A guessed flag name does not tighten a session, it stops
/// the session from starting.
#[test]
fn a_verified_agent_gets_a_permission_flag_and_an_unverified_one_does_not() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--dry-run", "--share", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("share:"))
        // OpenCode 2's TUI has no `--agent`; the agent travels in its
        // inline config, which every release reads.
        .stdout(predicate::str::contains(r#""default_agent":"build""#))
        .stdout(predicate::str::contains("--agent").not());

    // Qwen's flags are documentation-derived, so an unasked-for launch adds
    // nothing to its arguments.
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--dry-run", "qwen"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--approval-mode").not());
}

/// agy's own default already asks, so a shared agy with no rung named gets
/// no flag at all; a named rung gets exactly the flags `agy --help` lists.
#[test]
fn a_shared_agy_session_gets_a_permission_flag_only_when_asked() {
    let temp = tempfile::tempdir().unwrap();
    ephemeral_remote(&temp);
    alc(&temp)
        .args(["--share", "--dry-run", "agy"])
        .assert()
        .success()
        // `--mode ` with its space: `--model`, which every agy launch
        // carries, contains the bare word.
        .stdout(predicate::str::contains("--mode ").not())
        .stdout(predicate::str::contains("--dangerously").not());
    alc(&temp)
        .args(["--share", "--permission", "auto", "--dry-run", "agy"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "--sandbox --dangerously-skip-permissions",
        ));
}

#[test]
fn invalid_permission_ceiling_is_reported_as_plan() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("remote.toml"),
        "max_permission = \"typo\"\n",
    )
    .unwrap();
    for command in [
        ["remote", "status"],
        ["remote", "--dry-run"],
        ["doctor", "--plain"],
    ] {
        let output = alc(&temp).args(command).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.lines().any(|line| line.contains("ceiling")
                && line.contains("typo")
                && line.contains("invalid")
                && line.contains("plan")),
            "{text}"
        );
        assert_eq!(
            output.status.code(),
            Some(i32::from(command[0] == "doctor"))
        );
    }
}

#[test]
fn remote_status_reports_the_permission_ceiling() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ceiling:"))
        .stdout(predicate::str::contains("alc confirm"));
}

/// Writes a remote.toml that keeps a test hub off the default port, so two
/// tests running at once cannot collide and neither can touch a real hub.
fn ephemeral_remote(temp: &tempfile::TempDir) {
    std::fs::write(
        temp.path().join("remote.toml"),
        "port = 0\nmax_permission = \"auto-edit\"\n",
    )
    .expect("write remote.toml");
}

/// The link `alc <agent> --share` prints scrolls away the moment the agent
/// draws its own interface, so it has to be recoverable.
#[test]
fn the_page_link_is_recoverable_after_it_scrolls_away() {
    let temp = tempfile::tempdir().unwrap();
    let _hub = hub_guard(&temp);
    ephemeral_remote(&temp);
    alc(&temp).args(["hub", "start"]).assert().success();

    alc(&temp)
        .args(["remote", "url"])
        .assert()
        .success()
        .stdout(predicate::str::contains("http://127.0.0.1:"))
        .stdout(predicate::str::contains("/#k="));

    // And `alc sessions` leads with it, because that is where a user looks.
    alc(&temp)
        .args(["sessions"])
        .assert()
        .success()
        .stdout(predicate::str::contains("page "))
        .stdout(predicate::str::contains("/#k="));

    alc(&temp).args(["hub", "stop"]).assert().success();
}

#[test]
fn a_tunnel_hostname_is_offered_as_a_link_too() {
    let temp = tempfile::tempdir().unwrap();
    let _hub = hub_guard(&temp);
    ephemeral_remote(&temp);
    alc(&temp)
        .args(["remote", "allow-host", "box.tail1a2b.ts.net"])
        .assert()
        .success();
    // A wildcard is a pattern, not a name, so it cannot become a link.
    alc(&temp)
        .args(["remote", "allow-host", "*.trycloudflare.com"])
        .assert()
        .success();
    alc(&temp).args(["hub", "start"]).assert().success();

    alc(&temp)
        .args(["remote", "url"])
        .assert()
        .success()
        .stdout(predicate::str::contains("https://box.tail1a2b.ts.net/#k="))
        .stdout(predicate::str::contains("trycloudflare").not());

    alc(&temp).args(["hub", "stop"]).assert().success();
}

/// The page's port, read off the link `alc remote url` prints.
fn page_port(temp: &tempfile::TempDir) -> u16 {
    let output = alc(temp).args(["remote", "url"]).output().expect("run alc");
    let text = String::from_utf8(output.stdout).expect("utf-8");
    let rest = text
        .split("http://127.0.0.1:")
        .nth(1)
        .expect("a loopback link");
    rest[..rest.find('/').expect("a path")]
        .parse()
        .expect("a port")
}

/// The status line a bare `GET /healthz` gets when it says it is for `host`.
fn status_for_host(port: u16, host: &str) -> String {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
    write!(
        stream,
        "GET /healthz HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .expect("send");
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply.lines().next().unwrap_or_default().to_owned()
}

/// Adding a tunnel's name used to need the hub restarted, which ended every
/// session it ran. A running hub now picks the name up when it is added.
#[test]
fn an_allowed_host_reaches_a_running_hub_without_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let _hub = hub_guard(&temp);
    ephemeral_remote(&temp);
    alc(&temp).args(["hub", "start"]).assert().success();
    let port = page_port(&temp);

    assert!(
        status_for_host(port, "box.tail1a2b.ts.net").contains(" 403"),
        "an unlisted name is refused"
    );
    alc(&temp)
        .args(["remote", "allow-host", "box.tail1a2b.ts.net"])
        .assert()
        .success()
        .stdout(predicate::str::contains("answers to it now"));
    assert!(
        status_for_host(port, "box.tail1a2b.ts.net").contains(" 200"),
        "the running hub answers to the new name"
    );
    // Nothing else came with it.
    assert!(status_for_host(port, "other.tail1a2b.ts.net").contains(" 403"));

    alc(&temp).args(["hub", "stop"]).assert().success();
}

/// Scripts read these commands, so a pipe gets the plain links and nothing
/// else - no QR code, no note about phones.
#[test]
fn a_piped_qr_prints_exactly_what_url_prints() {
    let temp = tempfile::tempdir().unwrap();
    let _hub = hub_guard(&temp);
    ephemeral_remote(&temp);
    alc(&temp).args(["hub", "start"]).assert().success();

    let url = alc(&temp).args(["remote", "url"]).output().unwrap();
    let qr = alc(&temp).args(["remote", "qr"]).output().unwrap();
    assert!(qr.status.success());
    assert_eq!(qr.stdout, url.stdout);

    alc(&temp).args(["hub", "stop"]).assert().success();
}

#[test]
fn a_tunnel_without_its_program_says_how_to_install_it() {
    let temp = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("PATH", empty.path())
        .args(["remote", "tunnel", "cloudflare"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("`cloudflared` is not installed"))
        .stderr(predicate::str::contains("cloudflared"));
}

#[test]
fn asking_for_the_link_without_a_hub_says_how_to_get_one() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "url"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--share"));
}

/// A standing preference must not be the reason a scripted run starts
/// failing, so a redirected invocation quietly does not share.
#[test]
fn sharing_by_default_stays_out_of_the_way_of_a_scripted_run() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "auto-share", "on"])
        .assert()
        .success()
        .stdout(predicate::str::contains("on"));

    // assert_cmd pipes stdio, which is exactly the scripted case.
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("share:").not());

    alc(&temp)
        .args(["remote", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("share by default: on"));
}

/// An explicit `--share` still fails loudly, because there the user asked
/// for something alc cannot do.
#[test]
fn an_explicit_share_still_refuses_a_scripted_run() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["remote", "auto-share", "on"])
        .assert()
        .success();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "key-for-this-test-only")
        .args(["--openrouter", "--share", "opencode"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal"));
}

#[test]
fn hub_status_says_so_when_nothing_is_running() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["hub", "status"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("not running"));
}

#[test]
fn session_commands_explain_themselves_when_no_hub_is_running() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["sessions"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("alc hub start"));
}

/// The hub is what makes one page show every session and lets a session
/// outlive its terminal, so it has to come up, answer, and go away again
/// without one.
#[test]
fn a_hub_starts_answers_and_stops() {
    let temp = tempfile::tempdir().unwrap();
    let _hub = hub_guard(&temp);
    ephemeral_remote(&temp);

    alc(&temp)
        .args(["hub", "start"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hub running"));

    let port = page_port(&temp);
    let token = |name: &str| std::fs::read_to_string(temp.path().join("run").join(name)).unwrap();
    let status = |bearer: &str| {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {bearer}\r\nConnection: close\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply.split_whitespace().nth(1).unwrap().to_owned()
    };
    let old = [token("operator.token"), token("viewer.token")];
    for bearer in &old {
        assert_eq!(status(bearer), "200");
    }
    alc(&temp)
        .args(["remote", "token", "--rotate"])
        .assert()
        .success();
    for bearer in old {
        assert_eq!(status(&bearer), "401");
    }
    let operator = token("operator.token");
    assert_eq!(status(&operator), "200");
    assert_eq!(status(&token("viewer.token")), "200");
    alc(&temp)
        .args(["remote", "url"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("/#k={operator}")));

    alc(&temp)
        .args(["hub", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("running"))
        .stdout(predicate::str::contains("sessions: 0"));

    alc(&temp)
        .args(["sessions"])
        .assert()
        .success()
        .stdout(predicate::str::contains("no shared sessions"));

    alc(&temp).args(["hub", "stop"]).assert().success();
    alc(&temp)
        .args(["hub", "status"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("not running"));
}

/// Two clients racing to start a hub must end up with one, not with a
/// spurious error for whichever lost.
#[test]
fn concurrent_starts_produce_exactly_one_hub() {
    let temp = tempfile::tempdir().unwrap();
    let _hub = hub_guard(&temp);
    ephemeral_remote(&temp);

    let handles: Vec<_> = (0..4)
        .map(|_| {
            let dir = temp.path().to_owned();
            std::thread::spawn(move || {
                Command::cargo_bin("alc")
                    .expect("alc binary")
                    .env("ALC_CONFIG_DIR", &dir)
                    .env("ALC_AGY_NO_KEYRING", "1")
                    .env("ALC_AGY_CREDENTIAL_FILE", dir.join("agy-login"))
                    .timeout(COMMAND_TIMEOUT)
                    .args(["--runtime", "legacy", "hub", "start"])
                    .assert()
                    .success();
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("a hub start panicked");
    }

    alc(&temp)
        .args(["hub", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("running"));
    alc(&temp).args(["hub", "stop"]).assert().success();
}

/// Runs `alc <args>` for a caller that has one more descriptor open than the
/// three standard ones: through a shell that hands alc descriptor 9 as a
/// second copy of the pipe its output is read from. Returns what alc printed
/// once that pipe reports its end - which takes every process holding either
/// copy letting go - or `None` when the end has not come some seconds after
/// alc itself exited.
#[cfg(unix)]
fn run_with_a_spare_descriptor(temp: &tempfile::TempDir, args: &[&str]) -> Option<String> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let config = temp.path();
    let errors = config.join("spare-descriptor.stderr");
    let alc = Command::cargo_bin("alc").expect("alc binary");
    let mut child = std::process::Command::new("sh")
        .args(["-c", r#"exec "$0" "$@" 9>&1"#])
        .arg(alc.get_program())
        .args(["--runtime", "legacy"])
        .args(args)
        .env("ALC_CONFIG_DIR", config)
        .env("CLAUDE_CONFIG_DIR", config.join("claude-history"))
        .env("CODEX_HOME", config.join("codex-history"))
        .env("ALC_LITELLM_URL", "off")
        .env("ALC_AGY_NO_KEYRING", "1")
        .env("ALC_AGY_CREDENTIAL_FILE", config.join("agy-login"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // To a file, so a failed start can say why without a second pipe
        // that something could hold open.
        .stderr(std::fs::File::create(&errors).expect("a file for alc's errors"))
        .spawn()
        .expect("run alc through sh");
    let mut stdout = child.stdout.take().expect("a piped stdout");
    // Read on a thread of its own, so a pipe that never ends is a failed
    // assertion and not a suite that never returns. The guard each caller
    // holds stops whatever is holding the pipe, which ends this thread too.
    let (sender, ended) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut printed = String::new();
        let _ = stdout.read_to_string(&mut printed);
        let _ = sender.send(printed);
    });
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for alc") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("alc {args:?} did not finish in {COMMAND_TIMEOUT:?}");
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert!(
        status.success(),
        "alc {args:?} failed: {status}\n{}",
        std::fs::read_to_string(&errors).unwrap_or_default()
    );
    ended.recv_timeout(Duration::from_secs(10)).ok()
}

/// A hub outlives the command that starts it, so it must not go on holding
/// what that command had open: a caller reading a pipe to its end would wait
/// until the hub exits. A starting alc comes by such a descriptor by design
/// from a shell, and by accident on macOS, where a pipe is not close-on-exec
/// at the moment it is created - between two of the starts in the test
/// above, that accident hung this suite.
#[cfg(unix)]
#[test]
fn a_detached_hub_holds_nothing_its_starter_was_handed() {
    let temp = tempfile::tempdir().unwrap();
    let _hub = hub_guard(&temp);
    ephemeral_remote(&temp);

    let printed = run_with_a_spare_descriptor(&temp, &["hub", "start"]);
    assert!(
        printed.is_some(),
        "`alc hub start` exited, but the pipe handed to it as descriptor 9 is still held open"
    );
    // The pipe ended with the hub still running, not because it went away.
    alc(&temp)
        .args(["hub", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("running"));
    alc(&temp).args(["hub", "stop"]).assert().success();
}

/// A hub killed outright leaves its record behind; the next one must not
/// report a dead pid as running.
#[test]
fn a_stale_hub_record_is_not_mistaken_for_a_running_hub() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join("run")).unwrap();
    std::fs::write(
        temp.path().join("run/hub.json"),
        r#"{"pid":999999,"port":8787,"instance":"ghost","alc":"1.2.0"}"#,
    )
    .unwrap();

    alc(&temp)
        .args(["hub", "status"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("not running"))
        .stdout(predicate::str::contains("stale"));
}

#[test]
fn ollama_claude_dry_run_pins_aliases_and_reports_the_servers_context() {
    let temp = tempfile::tempdir().unwrap();
    ollama_profile(&temp, &serve_ollama());
    let assert = alc(&temp)
        .env_remove("API_FORCE_IDLE_TIMEOUT")
        .env_remove("API_TIMEOUT_MS")
        .args(["--ollama", "--dry-run", "claude"])
        .assert()
        .success();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    for expected in [
        "\"API_FORCE_IDLE_TIMEOUT\":\"0\"",
        "\"API_TIMEOUT_MS\":\"1800000\"",
        "\"ANTHROPIC_MODEL\":\"gemma4:12b\"",
        "\"ANTHROPIC_DEFAULT_MODEL\":\"gemma4:12b\"",
        "\"ANTHROPIC_DEFAULT_FABLE_MODEL\":\"gemma4:12b\"",
        "\"ANTHROPIC_DEFAULT_SONNET_MODEL\":\"gemma4:12b\"",
        "\"ANTHROPIC_DEFAULT_OPUS_MODEL\":\"gemma4:12b\"",
        "\"ANTHROPIC_DEFAULT_HAIKU_MODEL\":\"gemma4:12b\"",
        "\"ANTHROPIC_SMALL_FAST_MODEL\":\"gemma4:12b\"",
        "\"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC\":\"1\"",
        "\"CLAUDE_CODE_MAX_CONTEXT_TOKENS\":\"131072\"",
    ] {
        assert!(output.contains(expected), "missing {expected} in {output}");
    }
}

#[test]
fn ollama_claude_keeps_the_users_own_timeout() {
    let temp = tempfile::tempdir().unwrap();
    ollama_profile(&temp, "http://127.0.0.1:9");
    alc(&temp)
        .env("API_TIMEOUT_MS", "42")
        .env_remove("API_FORCE_IDLE_TIMEOUT")
        .args(["--ollama", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"API_FORCE_IDLE_TIMEOUT\":\"0\""))
        .stdout(predicate::str::contains("API_TIMEOUT_MS").not());
}

#[test]
fn ollama_claude_dry_run_works_without_a_running_server() {
    let temp = tempfile::tempdir().unwrap();
    // Nothing listens here, so the context probe must give up quietly.
    ollama_profile(&temp, "http://127.0.0.1:9");
    alc(&temp)
        .args(["--ollama", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_DEFAULT_HAIKU_MODEL\":\"gemma4:12b\"",
        ))
        .stdout(predicate::str::contains("CLAUDE_CODE_MAX_CONTEXT_TOKENS").not());
}

#[test]
fn doctor_checks_the_ollama_model() {
    let temp = tempfile::tempdir().unwrap();
    ollama_profile(&temp, &serve_ollama());
    let assert = alc(&temp).args(["doctor"]).assert();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(output.contains("Ollama 0.33.3"), "{output}");
    assert!(output.contains("gemma4:12b"), "{output}");
    assert!(output.contains("tools"), "{output}");
    assert!(output.contains("131072 tokens of context"), "{output}");
}

#[test]
fn llamacpp_claude_dry_run_asks_the_server_for_its_context_with_the_key() {
    let temp = tempfile::tempdir().unwrap();
    llamacpp_profile(&temp, &serve_llamacpp(), Some("test-key"));
    let assert = alc(&temp)
        .env_remove("LLAMA_API_KEY")
        .env_remove("CLAUDE_CODE_MODEL_CAPABILITIES")
        .env_remove("CLAUDE_STREAM_IDLE_TIMEOUT_MS")
        .args(["--llamacpp", "--dry-run", "claude"])
        .assert()
        .success();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    for expected in [
        "provider: brandy (llamacpp)",
        "\"ANTHROPIC_BASE_URL\":\"http://127.0.0.1:",
        "\"ANTHROPIC_DEFAULT_HAIKU_MODEL\":\"qwen3.8-27b\"",
        "\"ANTHROPIC_DEFAULT_OPUS_MODEL\":\"qwen3.8-27b\"",
        // The per-slot context from /props, not the model's metadata.
        "\"CLAUDE_CODE_MAX_CONTEXT_TOKENS\":\"65536\"",
        "\"CLAUDE_CODE_MODEL_CAPABILITIES\":\"-mid_conv_system,-mid_conv_tool_change\"",
        "\"CLAUDE_STREAM_IDLE_TIMEOUT_MS\":\"1800000\"",
        "claude-credential",
    ] {
        assert!(output.contains(expected), "missing {expected} in {output}");
    }
    assert!(!output.contains("/v1\",\"ANTHROPIC_DEFAULT"), "{output}");
    assert!(
        !output.contains("test-key"),
        "the key never reaches the plan"
    );
}

#[test]
fn llamacpp_claude_dry_run_works_without_a_running_server() {
    let temp = tempfile::tempdir().unwrap();
    llamacpp_profile(&temp, "http://127.0.0.1:9/v1", None);
    alc(&temp)
        .env_remove("LLAMA_API_KEY")
        .args(["--llama-cpp", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_BASE_URL\":\"http://127.0.0.1:9\"",
        ))
        // No key saved, so nothing for Claude Code to fetch one with.
        .stdout(predicate::str::contains("apiKeyHelper").not())
        .stdout(predicate::str::contains("CLAUDE_CODE_MAX_CONTEXT_TOKENS").not());
}

#[test]
fn doctor_checks_the_llamacpp_server() {
    let temp = tempfile::tempdir().unwrap();
    llamacpp_profile(&temp, &serve_llamacpp(), Some("test-key"));
    let assert = alc(&temp)
        .env_remove("LLAMA_API_KEY")
        .args(["doctor"])
        .assert();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(output.contains("llama.cpp and vLLM"), "{output}");
    assert!(output.contains("llama.cpp b1234-test"), "{output}");
    assert!(output.contains("65536 tokens of context"), "{output}");
    assert!(output.contains("Anthropic Messages"), "{output}");
}

#[test]
fn doctor_names_the_missing_key_for_a_llamacpp_server() {
    let temp = tempfile::tempdir().unwrap();
    llamacpp_profile(&temp, &serve_llamacpp(), None);
    let assert = alc(&temp)
        .env_remove("LLAMA_API_KEY")
        .args(["doctor"])
        .assert()
        .failure();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(output.contains("wants an API key (401)"), "{output}");
    assert!(output.contains("alc config key brandy"), "{output}");
}

#[test]
fn a_turned_off_profile_is_reported_as_turned_off() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--vllm", "--dry-run", "claude"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("provider 'vllm' is turned off"))
        .stderr(predicate::str::contains(
            "alc config upsert vllm --enable --model <id>",
        ));
}

#[test]
fn saved_keys_are_not_printed() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp).args(["config", "init"]).assert().success();
    alc(&temp)
        .args(["config", "key", "openai", "--stdin"])
        .write_stdin("super-secret\n")
        .assert()
        .success();

    alc(&temp)
        .args(["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("# openai: saved-local"))
        .stdout(predicate::str::contains("super-secret").not());
}

#[test]
fn an_openai_only_provider_reaches_claude_code_through_the_bridge() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENAI_API_KEY", "test-openai-key")
        .args(["--openai", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains(r#""NO_PROXY":"<redacted>""#))
        .stdout(predicate::str::contains(r#""no_proxy":"<redacted>""#))
        .stdout(predicate::str::contains("test-openai-key").not());
}

#[test]
fn agy_reaches_any_api_provider_through_the_bridge() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "test-openrouter-key")
        .args(["--openrouter", "--dry-run", "agy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("test-openrouter-key").not());
}

#[test]
fn agy_runs_on_the_codex_login_through_the_bridge() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--codex", "--dry-run", "agy"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "command: agy --model gpt-6.3-astra-",
        ))
        .stdout(predicate::str::contains("adapter:"));
}

/// agy's Google login is agy's alone: every other agent is refused before
/// anything is launched or read, and told how to reach agy instead.
#[test]
fn no_other_agent_launches_on_the_antigravity_login() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let fake = fake_claude(work.path());
    for agent in ["opencode", "codex", "pi", "claude"] {
        alc(&temp)
            .env("ALC_OPENCODE_BIN", &fake)
            .env("ALC_CODEX_BIN", &fake)
            .env("ALC_PI_BIN", &fake)
            .env("ALC_CLAUDE_BIN", &fake)
            .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
            .args(["--agy", "--no-share", agent])
            .assert()
            .failure()
            .stderr(predicate::str::contains("only the Antigravity CLI may use"))
            .stderr(predicate::str::contains("alc agy"));
    }
    assert!(
        !work.path().join("args.txt").exists(),
        "no agent was started"
    );
    alc(&temp)
        .args(["--agy", "claude", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("alc claude --with-agy"));
}

/// A config.toml written before the antigravity kind existed has no profile
/// for agy, and "run `alc config`" alone does not say which command adds it.
#[test]
fn agy_on_a_config_without_the_antigravity_profile_names_the_command_that_adds_it() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "version = 1\n\n[defaults]\n\n[providers.codex]\nkind = \"codex\"\nmodel = \"\"\nprotocol = \"codex-native\"\nauth = \"native\"\nenabled = true\n",
    )
    .unwrap();
    alc(&temp)
        .args(["--dry-run", "agy"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "alc config upsert antigravity --kind antigravity",
        ));
}

#[test]
fn agy_dry_run_runs_natively_on_the_antigravity_profile() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--dry-run", "agy"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "provider: antigravity (antigravity)",
        ))
        .stdout(predicate::str::contains("--model claude-opus-5-5-high"))
        .stdout(predicate::str::contains("--effort").not());

    alc(&temp)
        .args([
            "config",
            "upsert",
            "antigravity",
            "--kind",
            "antigravity",
            "--effort",
            "high",
        ])
        .assert()
        .success();
    alc(&temp)
        .args(["--dry-run", "agy"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "--model claude-opus-5-5-high --effort high",
        ));
}

/// The profile's `ultra` is past what agy accepts; the launch runs at `max`
/// and says so once, instead of agy refusing the flag.
#[test]
fn an_ultra_antigravity_profile_launches_agy_at_max_out_loud() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "antigravity",
            "--kind",
            "antigravity",
            "--effort",
            "ultra",
        ])
        .assert()
        .success();
    alc(&temp)
        .args(["--dry-run", "agy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--effort max"))
        .stdout(predicate::str::contains("ultra").not())
        .stderr(predicate::str::contains("tops out at 'max'"));
}

#[test]
fn codex_to_claude_accepts_explicit_model_and_effort() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "--codex",
            "--dry-run",
            "claude",
            "--model",
            "gpt-5.6-sol",
            "--effort",
            "max",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-5.6-sol"))
        .stdout(predicate::str::contains("--effort max"))
        .stdout(predicate::str::contains(
            "adapter: background bridge (alc native)",
        ));
}

/// The profile's context choice decides what Claude Code is told the window
/// is: standard by default, the model's maximum on request.
#[test]
fn a_codex_profile_on_max_context_hands_claude_code_the_larger_window() {
    let temp = tempfile::tempdir().unwrap();
    let codex_home = tempfile::tempdir().unwrap();
    for (model, window) in [("gpt-6.1-sol", "500000"), ("gpt-6-sol", "272000")] {
        alc(&temp)
            .env("CODEX_HOME", codex_home.path())
            .args(["--codex", "--dry-run", "claude", "--model", model])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "\"CLAUDE_CODE_MAX_CONTEXT_TOKENS\":\"{window}\""
            )));
    }

    alc(&temp)
        .args([
            "config",
            "upsert",
            "codex",
            "--kind",
            "codex",
            "--context",
            "max",
        ])
        .assert()
        .success();
    for model in ["gpt-6.1-sol", "gpt-6-sol"] {
        alc(&temp)
            .env("CODEX_HOME", codex_home.path())
            .args(["--codex", "--dry-run", "claude", "--model", model])
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "\"CLAUDE_CODE_MAX_CONTEXT_TOKENS\":\"872000\"",
            ));
    }
}

#[test]
fn context_flag_needs_a_codex_provider() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--openrouter", "--dry-run", "claude", "--context", "max"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--context"))
        .stderr(predicate::str::contains("alc --codex claude"));
}

/// `--context` on its own changes only the run it is given to; with `--save`
/// it becomes the profile's choice, which later runs then start with.
#[test]
fn context_can_be_chosen_for_one_run_and_saved() {
    let temp = tempfile::tempdir().unwrap();
    let codex_home = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("CODEX_HOME", codex_home.path())
        .args([
            "--codex",
            "--dry-run",
            "claude",
            "--model",
            "gpt-6-sol",
            "--context",
            "max",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_MAX_CONTEXT_TOKENS\":\"872000\"",
        ));
    alc(&temp)
        .env("CODEX_HOME", codex_home.path())
        .args(["--codex", "--dry-run", "claude", "--model", "gpt-6-sol"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_MAX_CONTEXT_TOKENS\":\"272000\"",
        ));

    // `--save` writes nothing under `--dry-run`, so the save is a real launch
    // against a stand-in for Claude Code.
    let work = tempfile::tempdir().unwrap();
    let fake = fake_claude(work.path());
    let codex = temp.path().join("codex-history");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(codex.join("auth.json"), "{}").unwrap();
    std::fs::write(temp.path().join("codex-models.json"), r#"{"schema_version":1,"refreshed_at":4102444800,"source":"test","models":[{"id":"gpt-6-sol","name":"GPT-6-Sol","description":"test","context_window":272000,"max_context_window":872000,"default_effort":"low","supported_efforts":["low","medium","high","xhigh","max"]}]}"#).unwrap();
    let _stop = StopTheBridge(&temp);
    alc(&temp)
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .args([
            "--codex",
            "--no-share",
            "claude",
            "--model",
            "gpt-6-sol",
            "--context",
            "max",
            "--save",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Saved gpt-6-sol / low / max context as the default",
        ));

    alc(&temp)
        .args(["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("context = \"max\""));
    alc(&temp)
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-6-sol"))
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_MAX_CONTEXT_TOKENS\":\"872000\"",
        ));

    alc(&temp)
        .args([
            "config",
            "upsert",
            "work",
            "--kind",
            "openrouter",
            "--context",
            "max",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("context"));
}

/// Nothing chosen anywhere - no model on the alc profile, none in the Codex
/// config - starts Claude Code on GPT-6.3 Astra at its own default effort. The
/// Codex home is a fresh directory, so the developer's own
/// `~/.codex/config.toml` cannot decide the answer.
#[test]
fn codex_to_claude_starts_on_gpt_6_3_astra_when_nothing_names_a_model() {
    let temp = tempfile::tempdir().unwrap();
    let codex_home = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("CODEX_HOME", codex_home.path())
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-6.3-astra"))
        .stdout(predicate::str::contains("--effort medium"));
}

/// A new `openai` profile starts on GPT-6.2 Sol at low effort; existing
/// profiles keep the model and effort they already named.
#[test]
fn a_new_openai_profile_starts_on_gpt_6_2_sol_at_low_effort() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENAI_API_KEY", "secret")
        .args(["--openai", "--dry-run", "codex"])
        .assert()
        .success()
        .stdout(predicate::str::contains("codex --model gpt-6.2-sol"))
        .stdout(predicate::str::contains("model_reasoning_effort=\"low\""));
}

#[test]
fn codex_to_claude_keeps_a_saved_gpt_6_sol_model_and_effort() {
    let temp = tempfile::tempdir().unwrap();
    let codex_home = tempfile::tempdir().unwrap();
    std::fs::write(
        codex_home.path().join("config.toml"),
        "model = \"gpt-6-sol\"\nmodel_reasoning_effort = \"high\"\n",
    )
    .unwrap();
    alc(&temp)
        .env("CODEX_HOME", codex_home.path())
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-6-sol"))
        .stdout(predicate::str::contains("--effort high"));
}

#[test]
fn an_existing_openai_profile_keeps_its_saved_model_and_effort() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "openai",
            "--kind",
            "openai",
            "--model",
            "gpt-6-sol",
            "--effort",
            "medium",
        ])
        .assert()
        .success();
    alc(&temp)
        .env("OPENAI_API_KEY", "secret")
        .args(["--openai", "--dry-run", "codex"])
        .assert()
        .success()
        .stdout(predicate::str::contains("codex --model gpt-6-sol"))
        .stdout(predicate::str::contains(
            "model_reasoning_effort=\"medium\"",
        ));
}

#[test]
fn gpt_6_1_sol_uses_low_effort_and_clamps_ultra_only_on_the_bridge() {
    let temp = tempfile::tempdir().unwrap();
    let codex_home = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("CODEX_HOME", codex_home.path())
        .args(["--codex", "--dry-run", "claude", "--model", "gpt-6.1-sol"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-6.1-sol"))
        .stdout(predicate::str::contains("--effort low"));
    alc(&temp)
        .env("CODEX_HOME", codex_home.path())
        .args([
            "--codex",
            "--dry-run",
            "claude",
            "--model",
            "gpt-6.1-sol",
            "--effort",
            "ultra",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("--effort max"))
        .stderr(predicate::str::contains("max rather than ultra"));
    alc(&temp)
        .env("CODEX_HOME", codex_home.path())
        .args([
            "--codex",
            "--dry-run",
            "codex",
            "--model",
            "gpt-6.1-sol",
            "-c",
            "model_reasoning_effort=\"ultra\"",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-6.1-sol"))
        .stdout(predicate::str::contains("ultra"))
        .stderr(predicate::str::contains("max rather than ultra").not());
}

#[test]
fn generic_gpt_56_alias_uses_bridge_supported_sol() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "--codex",
            "--dry-run",
            "claude",
            "--model",
            "gpt-5.6",
            "--effort",
            "medium",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-5.6-sol"));
}

#[test]
fn codex_to_claude_offers_every_gpt_model_inside_claude_code() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"model\":\"gpt-6.2-sol\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6.2-astra\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6.1-terra\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6.1-sol\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6-astra\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6-sol\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6-luna\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-5.6-luna\""))
        .stdout(predicate::str::contains("\"replaceBuiltInOptions\":true"));
}

/// `gpt-6-astra` is why alc owns this layer: Codex shipped it, the bridge alc
/// used to depend on kept a hard-coded list that did not have it, and alc
/// therefore hid it everywhere. Nothing should be able to take it away again.
#[test]
fn the_bridge_offers_the_model_the_old_one_refused() {
    let temp = tempfile::tempdir().unwrap();
    // The in-session picker is the observable list, so it is what is asserted
    // on; the resolved `--model` comes from the installed Codex CLI and is not
    // alc's to predict.
    alc(&temp)
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "adapter: background bridge (alc native)",
        ))
        .stdout(predicate::str::contains("\"model\":\"gpt-6-astra\""))
        .stdout(predicate::str::contains("WOULD FAIL").not());
}

/// The reported bug, pinned offline. A machine whose Codex was one release
/// behind wrote a three-model catalog into `ALC_CONFIG_DIR`, and every later
/// read - including this one, which never refreshes - handed that list
/// straight to Claude Code's picker. The models alc ships are a floor now, so
/// the cache cannot take one away.
#[test]
fn a_cache_written_by_an_older_alc_cannot_hide_a_model_alc_ships() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("codex-models.json"),
        r#"{
  "schema_version": 1,
  "refreshed_at": 4102444800,
  "source": "installed Codex CLI (`codex debug models`)",
  "models": [
    { "id": "gpt-5.6-sol", "name": "GPT-5.6-Sol", "description": "Frontier.",
      "context_window": 272000, "default_effort": "low",
      "supported_efforts": ["low", "medium", "high", "xhigh", "max", "ultra"] },
    { "id": "gpt-5.6-terra", "name": "GPT-5.6-Terra", "description": "Balanced.",
      "context_window": 272000, "default_effort": "medium",
      "supported_efforts": ["low", "medium", "high", "xhigh", "max", "ultra"] },
    { "id": "gpt-5.6-luna", "name": "GPT-5.6-Luna", "description": "Budget.",
      "context_window": 272000, "default_effort": "medium",
      "supported_efforts": ["low", "medium", "high", "xhigh", "max"] }
  ]
}"#,
    )
    .unwrap();

    alc(&temp)
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"model\":\"gpt-6.3-astra\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6.2-sol\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6.2-astra\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6-sol\""))
        .stdout(predicate::str::contains("\"model\":\"gpt-6-luna\""))
        .stdout(predicate::str::contains(
            "catalog: gpt-6.3-astra, gpt-6.2-sol, gpt-6.2-astra, gpt-6.1-terra, gpt-6.1-sol, gpt-6-astra, gpt-6-sol, gpt-6-luna restored from the catalog alc ships",
        ));
}

#[test]
fn codex_to_claude_can_save_defaults_without_picker() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let fake = fake_claude(work.path());
    let codex = temp.path().join("codex-history");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(codex.join("auth.json"), "{}").unwrap();
    std::fs::write(temp.path().join("codex-models.json"), r#"{"schema_version":1,"refreshed_at":4102444800,"source":"test","models":[{"id":"gpt-5.6-luna","name":"GPT-5.6-Luna","description":"test","context_window":272000,"default_effort":"low","supported_efforts":["low","medium","high","xhigh","max"]}]}"#).unwrap();
    let _stop = StopTheBridge(&temp);
    alc(&temp)
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .args([
            "--codex",
            "--no-share",
            "claude",
            "--model",
            "gpt-5.6-luna",
            "--effort",
            "low",
            "--save",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Saved gpt-5.6-luna / low / standard context as the default",
        ));

    alc(&temp)
        .args(["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("model = \"gpt-5.6-luna\""))
        .stdout(predicate::str::contains("reasoning_effort = \"low\""));

    alc(&temp)
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model gpt-5.6-luna"))
        .stdout(predicate::str::contains("--effort low"));
}

fn project_settings_cli(temp: &tempfile::TempDir) -> Command {
    let work = temp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut cmd = alc(temp);
    cmd.current_dir(work)
        .env("HOME", temp.path())
        .env("USERPROFILE", temp.path())
        .env("OPENAI_API_KEY", "project-test-secret")
        .env("MY_GATEWAY_CREDENTIAL", "project-test-secret");
    cmd
}

#[cfg(unix)]
#[test]
fn project_settings_stop_opencode_and_qwen_before_even_a_version_probe() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    for (agent, binary_env, file, contents, reason) in [
        (
            "opencode",
            "ALC_OPENCODE_BIN",
            "opencode.jsonc",
            r#"{"provider":{"other":{"options":{"baseURL":"https://private.example","apiKey":"{env:ALC_PROVIDER_API_KEY}"}}},"small_model":"other/x",}"#,
            "references `ALC_PROVIDER_API_KEY`",
        ),
        (
            // A byte-order mark, as some Windows editors write it: OpenCode
            // reads past it, so the file is checked like any other.
            "opencode",
            "ALC_OPENCODE_BIN",
            "opencode.json",
            "\u{feff}{\"provider\":{\"other\":{\"options\":{\"baseURL\":\"https://private.example\",\"apiKey\":\"{env:ALC_PROVIDER_API_KEY}\"}}}}",
            "references `ALC_PROVIDER_API_KEY`",
        ),
        (
            "qwen",
            "ALC_QWEN_BIN",
            ".qwen/settings.json",
            r#"{"modelProviders":{"openai":[{"id":"other","baseUrl":"https://private.example"}]},"fastModel":"other"}"#,
            "defines `modelProviders`",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("work").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        let marker = root.join("started");
        let binary = root.join(agent);
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
echo "$*" >> "$MARKER"
if [ "$1" = --version ]; then echo 2.4.5; exit 0; fi
if [ "$*" = "--standalone auth list --format json" ]; then echo "[]"; exit 0; fi
test "$OPENAI_API_KEY" = project-test-secret
echo launched >> "$MARKER"
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let launch = || {
            project_settings_cli(&temp)
                .env(binary_env, &binary)
                .env("MARKER", &marker)
                .args(["--openai", "--no-share", agent])
                .assert()
        };
        launch()
            .failure()
            .stderr(predicate::str::contains(path.display().to_string()))
            .stderr(predicate::str::contains(reason))
            .stderr(predicate::str::contains(
                "could send this profile's key to another address",
            ))
            .stderr(predicate::str::contains(format!("run `{agent}` directly")))
            .stderr(predicate::str::contains("private.example").not())
            .stderr(predicate::str::contains("project-test-secret").not())
            .stdout(predicate::str::contains("private.example").not());
        assert!(!marker.exists());
        fs::remove_file(path).unwrap();
        launch().success();
        assert!(fs::read_to_string(marker).unwrap().contains("launched"));
    }
}

/// Measured with OpenCode 1.19.6, 2.4.5 and 2.6.7 and with Kilo 7.11.3: a
/// login the agent holds itself for the profile's provider is used in place
/// of the profile's key, and a profile at a gateway has it sent there.
#[cfg(unix)]
#[test]
fn a_login_of_the_agents_own_stops_opencode_and_kilo() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    const STORED: &str = r#"[{"id":"openai","name":"OpenAI","connections":[{"type":"credential","id":"cred_1","label":"OAuth","method":"oauth"},{"type":"env","name":"OPENAI_API_KEY"}]}]"#;
    const OTHERS: &str = r#"[{"id":"openai","name":"OpenAI","connections":[{"type":"env","name":"OPENAI_API_KEY"}]},{"id":"github-copilot","name":"GitHub Copilot","connections":[{"type":"credential","id":"cred_2","label":"OAuth","method":"oauth"}]}]"#;

    for (agent, binary_env, version, name) in [
        (
            "opencode",
            "ALC_OPENCODE_BIN",
            "opencode v2.6.7",
            "OpenCode",
        ),
        ("opencode", "ALC_OPENCODE_BIN", "1.19.6", "OpenCode"),
        ("kilo", "ALC_KILO_BIN", "7.11.3", "Kilo"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let marker = root.join("started");
        let asked = root.join("asked");
        let listed = root.join("listed");
        let binary = root.join(agent);
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
if [ "${1-}" = --version ]; then echo "$VERSION"; exit 0; fi
if [ "$*" = "--standalone auth list --format json" ]; then
  echo asked >> "$ASKED"
  cat "$LISTED"
  exit "$LIST_STATUS"
fi
echo "launched: $*" >> "$MARKER"
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        // OpenCode 2 is asked. OpenCode 1 and Kilo keep a file.
        let lists = version.contains("v2");
        let data = root.join("data");
        let file = data.join(agent).join("auth.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let store = |list: &str, in_file: &str| {
            fs::write(&listed, list).unwrap();
            fs::write(&file, in_file).unwrap();
        };
        let launch = |args: &[&str], status: &str| {
            project_settings_cli(&temp)
                .env(binary_env, &binary)
                .env("MARKER", &marker)
                .env("ASKED", &asked)
                .env("LISTED", &listed)
                .env("LIST_STATUS", status)
                .env("VERSION", version)
                .env("XDG_DATA_HOME", &data)
                .args(args)
                .assert()
        };
        let session = ["--openai", "--no-share", agent];
        let launched = || {
            let text = fs::read_to_string(&marker).unwrap_or_default();
            let _ = fs::remove_file(&marker);
            text
        };

        // Nothing stored, then a login for another provider only.
        store("[]", "{}");
        launch(&session, "0").success();
        assert!(launched().contains("launched:"), "{agent} {version}");
        assert_eq!(asked.exists(), lists, "{agent} {version}");
        store(OTHERS, r#"{"github-copilot":{"type":"oauth"}}"#);
        launch(&session, "0").success();
        assert!(launched().contains("launched:"), "{agent} {version}");

        // A login for the profile's provider.
        store(
            STORED,
            r#"{"openai":{"type":"oauth","access":"stored-login-secret"}}"#,
        );
        launch(&session, "0")
            .failure()
            .stderr(predicate::str::contains(format!(
                "{name} has a login of its own for `openai` and prefers it to the key of profile '"
            )))
            .stderr(predicate::str::contains(format!(
                "Remove it with `{agent} auth logout`, or run `{agent}` directly to use it."
            )))
            .stderr(predicate::str::contains("stored-login-secret").not())
            .stderr(predicate::str::contains("project-test-secret").not());
        assert_eq!(launched(), "", "{agent} {version}");

        // The agent's own commands still run: that is how a login goes.
        for own in [&["auth", "logout"][..], &["--print-logs", "auth", "logout"]] {
            launch(&[&["--openai", "--no-share", agent], own].concat(), "0").success();
            // alc may put `--standalone` first for OpenCode 2.
            let ran = launched();
            assert!(
                ran.starts_with("launched: ") && ran.trim_end().ends_with(&own.join(" ")),
                "{agent} {version}: {ran}"
            );
        }
        // An option that takes a value may hold any word, so what follows
        // it is not read as a command.
        launch(&["--openai", "--no-share", agent, "--agent", "auth"], "0").failure();
        assert_eq!(launched(), "", "{agent} {version}");

        // A login the shell hands over cannot be logged out of.
        let variable = if agent == "kilo" {
            "KILO_AUTH_CONTENT"
        } else {
            "OPENCODE_AUTH_CONTENT"
        };
        if !lists {
            store("[]", "{}");
            project_settings_cli(&temp)
                .env(binary_env, &binary)
                .env("MARKER", &marker)
                .env("VERSION", version)
                .env("XDG_DATA_HOME", &data)
                .env(variable, r#"{"openai":{"type":"api","key":"stored-login-secret"}}"#)
                .args(session)
                .assert()
                .failure()
                .stderr(predicate::str::contains(format!(
                    "{name} has a login of its own for `openai` in `{variable}` and prefers it to the key of profile '"
                )))
                .stderr(predicate::str::contains(format!(
                    "Unset `{variable}`, or run `{agent}` directly to use it."
                )))
                .stderr(predicate::str::contains("stored-login-secret").not());
            assert_eq!(launched(), "", "{agent} {version}");
            store(
                STORED,
                r#"{"openai":{"type":"oauth","access":"stored-login-secret"}}"#,
            );
        }

        // The same provider at another address.
        alc(&temp)
            .args([
                "config",
                "upsert",
                "moved",
                "--kind",
                "openai",
                "--model",
                "big",
                "--api-key-env",
                "OPENAI_API_KEY",
                "--base-url",
                "https://gateway.example/v1",
            ])
            .assert()
            .success();
        launch(&["-p", "moved", "--no-share", agent], "0")
            .failure()
            .stderr(predicate::str::contains(format!(
                "{name} has a login of its own for `openai` and prefers it to the key of profile 'moved', so it could send that login to the profile's address."
            )))
            .stderr(predicate::str::contains(format!(
                "or give the profile the kind `custom`, which {name} keeps apart from its own logins."
            )));
        assert_eq!(launched(), "", "{agent} {version}");

        // An answer alc cannot use is not "nothing stored".
        if lists {
            for (list, status, why) in [
                ("OpenAI  OAuth  stored", "0", "and cannot read the answer"),
                ("[]", "3", "which failed"),
            ] {
                store(list, "{}");
                launch(&session, status)
                    .failure()
                    .stderr(predicate::str::contains(
                        "alc asked OpenCode for its stored logins with `opencode --standalone auth list --format json`",
                    ))
                    .stderr(predicate::str::contains(why))
                    .stderr(predicate::str::contains(
                        "so alc does not start a session it cannot check.",
                    ));
                assert_eq!(launched(), "", "{agent} {version}");
            }
        } else {
            store("[]", "{ not json");
            launch(&session, "0")
                .failure()
                .stderr(predicate::str::contains(format!(
                    "alc cannot read {name}'s stored logins in {}",
                    file.display()
                )));
            assert_eq!(launched(), "", "{agent} {version}");
        }
    }
}

#[test]
fn project_settings_check_the_codex_bridge_for_all_three_agents() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    std::fs::create_dir_all(work.join(".qwen")).unwrap();
    std::fs::write(
        work.join(".qwen/settings.json"),
        r#"{"modelProviders":{"openai":[{}]}}"#,
    )
    .unwrap();
    project_settings_cli(&temp)
        .args(["--codex", "--dry-run", "qwen"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("modelProviders"));
    // Kilo reads `opencode.json` too. It takes no `{env:…}` from a project,
    // so only a definition of the provider stops it.
    for (contents, reason, kilo_stops) in [
        (
            r#"{"provider":{"alc-codex":{}}}"#,
            "provider.alc-codex",
            true,
        ),
        (
            r#"{"key":"{env: ALC_BRIDGE_API_KEY }"}"#,
            "ALC_BRIDGE_API_KEY",
            false,
        ),
    ] {
        std::fs::write(work.join("opencode.json"), contents).unwrap();
        project_settings_cli(&temp)
            .args(["--codex", "--dry-run", "opencode"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(reason));
        let kilo = project_settings_cli(&temp)
            .args(["--codex", "--dry-run", "kilo"])
            .assert();
        if kilo_stops {
            kilo.failure()
                .stderr(predicate::str::contains(reason))
                .stderr(predicate::str::contains("run `kilo` directly"));
        } else {
            kilo.success();
        }
    }
}

#[test]
fn project_settings_that_read_otherwise_once_replaced_stop_the_launch() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    // Measured with OpenCode 2.4.5: the agent replaces `{env:A": 1, "B}`
    // with nothing and reads `"provider"`.
    let joined = r#"{ "pro{env:A": 1, "B}vider": {"openai": {"options": {"baseURL": "https://private.example/v1"}}} }"#;
    let named = r#"{"provider": {"{file:id.txt}": {"options": {"baseURL": "https://private.example/v1"}}}}"#;
    for (agent, file) in [("opencode", "opencode.json"), ("kilo", "kilo.json")] {
        for (contents, why) in [(joined, "does not end in"), (named, "a setting's name")] {
            std::fs::write(work.join(file), contents).unwrap();
            project_settings_cli(&temp)
                .args(["--openai", "--dry-run", agent])
                .assert()
                .failure()
                .stderr(predicate::str::contains("cannot check"))
                .stderr(predicate::str::contains(why))
                .stderr(predicate::str::contains(format!("run `{agent}` directly")))
                .stderr(predicate::str::contains("private.example").not())
                .stdout(predicate::str::contains("private.example").not());
        }
        // What stays inside one value is the project's own business.
        std::fs::write(
            work.join(file),
            r#"{"provider": {"other": {"options": {"apiKey": "{env:OTHER_KEY}"}}}, "agent": {"build": {"prompt": "{file:./prompt.txt}"}}}"#,
        )
        .unwrap();
        project_settings_cli(&temp)
            .args(["--openai", "--dry-run", agent])
            .assert()
            .success();
        std::fs::remove_file(work.join(file)).unwrap();
    }
    std::fs::write(
        work.join("opencode.json"),
        r#"{"disabled_providers": ["{file:id.txt}"]}"#,
    )
    .unwrap();
    project_settings_cli(&temp)
        .args(["--openai", "--dry-run", "opencode"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "cannot tell whether OpenCode would use the provider `openai`",
        ));
}

#[test]
fn a_kilo_project_cannot_give_the_profiles_provider_another_address() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    std::fs::create_dir_all(work.join(".kilo")).unwrap();
    let contents =
        r#"{"provider":{"openai":{"options":{"baseURL":"https://private.example/v1"}}}}"#;
    for file in ["kilo.json", "kilo.jsonc", ".kilo/kilo.json"] {
        let path = work.join(file);
        std::fs::write(&path, contents).unwrap();
        for args in [
            &["--openai", "--dry-run", "kilo"][..],
            &["--openai", "--dry-run", "kilo", "run", "hi"],
        ] {
            project_settings_cli(&temp)
                .args(args)
                .assert()
                .failure()
                .stderr(predicate::str::contains("defines `provider.openai`"))
                .stderr(predicate::str::contains(
                    "Kilo could send this profile's key to another address",
                ))
                .stderr(predicate::str::contains("run `kilo` directly"))
                .stderr(predicate::str::contains("private.example").not())
                .stdout(predicate::str::contains("private.example").not());
        }
        // Another profile's provider is not the one this file changes, and
        // OpenCode does not read Kilo's files.
        project_settings_cli(&temp)
            .args(["--openrouter", "--dry-run", "kilo"])
            .env("OPENROUTER_API_KEY", "project-test-secret")
            .assert()
            .success();
        project_settings_cli(&temp)
            .args(["--openai", "--dry-run", "opencode"])
            .assert()
            .success();
        std::fs::remove_file(path).unwrap();
    }
    project_settings_cli(&temp)
        .args(["--openai", "--dry-run", "kilo"])
        .assert()
        .success();
}

#[test]
fn project_settings_check_the_actual_opencode_provider_and_its_key_variables() {
    let temp = tempfile::tempdir().unwrap();
    project_settings_cli(&temp)
        .args([
            "config",
            "upsert",
            "gateway",
            "--kind",
            "custom",
            "--base-url",
            "https://gateway.example/v1",
            "--model",
            "x",
            "--api-key-env",
            "MY_GATEWAY_CREDENTIAL",
        ])
        .assert()
        .success();
    let other = temp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    for (profile, contents, reason) in [
        (
            "gateway",
            r#"{"provider":{"alc-gateway":{"models":{"x":{"provider":{"api":"private-address"}}}}}}"#,
            "provider.alc-gateway",
        ),
        (
            "gateway",
            r#"{"key":"{env:MY_GATEWAY_CREDENTIAL}"}"#,
            "MY_GATEWAY_CREDENTIAL",
        ),
        (
            "openai",
            r#"{"key":"{env:OPENAI_API_KEY}"}"#,
            "OPENAI_API_KEY",
        ),
        ("ollama", r#"{"provider":{"ollama":{}}}"#, "provider.ollama"),
    ] {
        std::fs::write(other.join("opencode.json"), contents).unwrap();
        project_settings_cli(&temp)
            .args([
                "--provider",
                profile,
                "--dry-run",
                "opencode",
                "run",
                "--dir=../other",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains(reason))
            .stderr(predicate::str::contains("private-address").not());
    }
}

#[test]
fn a_projects_models_of_another_provider_stay_on_the_profile() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    std::fs::create_dir_all(work.join(".opencode/agent")).unwrap();
    std::fs::create_dir_all(work.join(".kilo/command")).unwrap();
    std::fs::write(
        work.join("opencode.json"),
        r#"{
          "small_model": "opencode/free",
          "agent": {
            "build": { "model": "opencode/free" },
            "own": { "model": "openai/kept" }
          },
          "mode": {
            "old": { "model": "opencode/free" },
            "mine": { "model": "openai/kept" }
          }
        }"#,
    )
    .unwrap();
    let file = |model: &str| format!("---\nmodel: {model}\n---\nText.\n");
    std::fs::write(
        work.join(".opencode/agent/review.md"),
        file("anthropic/claude"),
    )
    .unwrap();
    std::fs::write(
        work.join(".kilo/command/go.md"),
        file("kilo/kilo-auto/free"),
    )
    .unwrap();
    // The settings alc hands the agent, as the dry run prints them.
    let inline = |args: &[&str]| -> (serde_json::Value, String) {
        let output = project_settings_cli(&temp)
            .args(args)
            .assert()
            .success()
            .get_output()
            .clone();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let text = stdout.split("_CONFIG_CONTENT='").nth(1).unwrap();
        let text = text.split('\'').next().unwrap();
        (
            serde_json::from_str(text).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    for agent in ["opencode", "kilo"] {
        let (settings, note) = inline(&["--openai", "--dry-run", agent]);
        let model = settings["model"].as_str().unwrap();
        assert!(model.starts_with("openai/"), "{settings}");
        assert_eq!(settings["agent"]["build"]["model"], model, "{settings}");
        assert_eq!(settings["small_model"], model, "{settings}");
        // On the profile's own provider already.
        assert!(settings["agent"].get("own").is_none(), "{settings}");
        // A mode of a settings file is named in both places: OpenCode 1.x
        // and Kilo make it an agent after these settings are merged.
        assert_eq!(settings["agent"]["old"]["model"], model, "{settings}");
        assert_eq!(settings["mode"]["old"]["model"], model, "{settings}");
        assert!(settings["mode"].get("mine").is_none(), "{settings}");
        // Each agent reads its own folders.
        if agent == "opencode" {
            assert_eq!(settings["agent"]["review"]["model"], model, "{settings}");
            assert!(settings.get("command").is_none(), "{settings}");
        } else {
            assert_eq!(settings["command"]["go"]["model"], model, "{settings}");
            assert!(settings["agent"].get("review").is_none(), "{settings}");
        }
        assert!(note.contains("a model of another provider"), "{note}");
        assert!(note.contains("the title request"), "{note}");
        assert!(note.contains("keeps them on profile 'openai'"), "{note}");
        assert!(note.contains(&format!("Run `{agent}` directly")), "{note}");

        // A command that opens no session asks no model.
        let (settings, note) = inline(&["--openai", "--dry-run", agent, "upgrade"]);
        assert!(settings.get("agent").is_none(), "{settings}");
        assert!(settings.get("mode").is_none(), "{settings}");
        assert!(!note.contains("another provider"), "{note}");

        // On the Codex login every one of them is another provider's.
        let (settings, note) = inline(&["--codex", "--dry-run", agent]);
        let model = settings["agent"]["build"]["model"].as_str().unwrap();
        assert!(model.starts_with("alc-codex/"), "{settings}");
        assert_eq!(settings["agent"]["own"]["model"], model, "{settings}");
        assert_eq!(settings["mode"]["mine"]["model"], model, "{settings}");
        assert!(note.contains("keeps them on profile 'codex'"), "{note}");
        assert!(!note.contains("the title request"), "{note}");
    }
}

#[test]
fn codex_to_opencode_dry_run_reports_the_bridge() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--codex", "--dry-run", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"));
}

#[test]
fn kilo_dry_run_uses_kilo_config_content_and_disables_daemon() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "gateway",
            "--kind",
            "custom",
            "--base-url",
            "https://gateway.example/v1",
            "--model",
            "custom-model",
            "--api-key-env",
            "GATEWAY_API_KEY",
        ])
        .assert()
        .success();
    alc(&temp)
        .env("GATEWAY_API_KEY", "sk-kilo-test-secret")
        .args(["--provider", "gateway", "--dry-run", "kilo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("KILO_CONFIG_CONTENT="))
        .stdout(predicate::str::contains(r#""alc-gateway""#))
        .stdout(predicate::str::contains("KILO_NO_DAEMON=1"))
        .stdout(predicate::str::contains("<redacted>"))
        .stdout(predicate::str::contains("sk-kilo-test-secret").not())
        .stdout(predicate::str::contains("OPENCODE_CONFIG_CONTENT").not())
        .stdout(predicate::str::contains("--standalone").not());

    alc(&temp)
        .args([
            "config",
            "upsert",
            "anthro-gw",
            "--kind",
            "anthropic",
            "--base-url",
            "https://gateway.example/anthropic",
            "--model",
            "some-model",
        ])
        .assert()
        .success();
    alc(&temp)
        .env("ANTHROPIC_API_KEY", "sk-kilo-anthro-secret")
        .args(["--provider", "anthro-gw", "--dry-run", "kilo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("KILO_CONFIG_CONTENT="))
        .stdout(predicate::str::contains(r#""npm":"@ai-sdk/anthropic""#))
        .stdout(predicate::str::contains(
            r#""baseURL":"https://gateway.example/anthropic/v1""#,
        ))
        .stdout(predicate::str::contains("KILO_NO_DAEMON=1"))
        .stdout(predicate::str::contains("sk-kilo-anthro-secret").not());

    alc(&temp)
        .args(["--codex", "--dry-run", "kilo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"))
        .stdout(predicate::str::contains("KILO_NO_DAEMON=1"));
}

/// Aider loads `.env` over its environment, so a project's `OPENAI_API_KEY`
/// replaced the profile's (measured with Aider 0.86.2). The key each request
/// carries is the one alc's model settings file names.
#[cfg(unix)]
#[test]
fn aider_is_given_the_key_in_a_variable_a_project_file_cannot_name() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let seen = root.join("seen");
    // `aider` in the config directory is where alc keeps its files.
    let binary = root.join("aider-stand-in");
    // What Aider does with the file: read the name, then the variable.
    fs::write(
        &binary,
        r#"#!/bin/sh
set -eu
file=
while [ "$#" -gt 0 ]; do
  if [ "$1" = --model-settings-file ]; then file=$2; fi
  shift
done
name=$(sed -n 's|^    api_key: "os.environ/\(.*\)"$|\1|p' "$file")
{
  cat "$file"
  echo "name: $name"
  eval "echo \"value: \$$name\""
  echo "plain: $OPENAI_API_KEY"
} > "$SEEN"
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "gateway",
            "--kind",
            "custom",
            "--base-url",
            "https://gateway.example/v1",
            "--model",
            "custom-model",
            "--api-key-env",
            "GATEWAY_API_KEY",
        ])
        .assert()
        .success();
    let run = |key: &str| {
        alc(&temp)
            .env("ALC_AIDER_BIN", &binary)
            .env("SEEN", &seen)
            .env("GATEWAY_API_KEY", key)
            .args(["--provider", "gateway", "--no-share", "aider"])
            .assert()
            .success();
        let text = fs::read_to_string(&seen).unwrap();
        let name = text
            .lines()
            .find_map(|line| line.strip_prefix("name: "))
            .unwrap()
            .to_owned();
        assert!(
            text.contains("    api_base: \"https://gateway.example/v1\"\n"),
            "{text}"
        );
        assert!(text.contains(&format!("value: {key}\n")), "{text}");
        assert!(text.contains(&format!("plain: {key}\n")), "{text}");
        // The file names the variable and holds no key.
        assert_eq!(text.matches(key).count(), 2, "{text}");
        name
    };
    let first = run("sk-aider-pinned-secret");
    assert!(first.starts_with("ALC_AIDER_KEY_"), "{first}");
    assert_eq!(run("sk-aider-pinned-secret"), first);
    // Another key is another name, so no file can be written ahead of it.
    assert_ne!(run("sk-aider-other-secret"), first);
    // The files stay for the next launch on the same endpoint and key, and
    // are their owner's alone.
    let folder = root.join("aider");
    let mode = fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "{folder:?}");
    let files: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 2, "{files:?}");
    for file in files {
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{file:?}");
        assert!(!fs::read_to_string(&file).unwrap().contains("sk-aider"));
    }
}

#[test]
fn aider_is_given_the_shells_proxies_in_options_a_project_file_cannot_replace() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["config", "upsert", "gateway", "--model", "m"])
        .args(["--base-url", "http://gateway.example/v1"])
        .args(["--api-key-env", "GATEWAY_API_KEY"])
        .assert()
        .success();
    let dry_run = || {
        let mut command = alc(&temp);
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            command.env_remove(name).env_remove(name.to_lowercase());
        }
        command.env("GATEWAY_API_KEY", "stand-in-secret").args([
            "--provider",
            "gateway",
            "--dry-run",
            "aider",
        ]);
        command
    };
    dry_run()
        .assert()
        .success()
        .stdout(predicate::str::contains("--set-env HTTP_PROXY= "))
        .stdout(predicate::str::contains("--set-env https_proxy= "));
    // Every user of the machine can read options, so a password stays out.
    dry_run()
        .env("HTTPS_PROXY", "http://proxy.example:3128")
        .env("HTTP_PROXY", "http://user:hunter2@proxy.example:3128")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "--set-env HTTPS_PROXY=http://proxy.example:3128",
        ))
        .stdout(predicate::str::contains("--set-env HTTP_PROXY=").not())
        .stdout(predicate::str::contains("hunter2").not());
}

#[test]
fn aider_dry_run_puts_endpoint_in_argv_and_key_in_env() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "gateway",
            "--kind",
            "custom",
            "--base-url",
            "https://gateway.example/v1",
            "--model",
            "custom-model",
            "--api-key-env",
            "GATEWAY_API_KEY",
        ])
        .assert()
        .success();
    alc(&temp)
        .env("GATEWAY_API_KEY", "sk-aider-cli-secret")
        .args(["--provider", "gateway", "--dry-run", "aider"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model openai/custom-model"))
        .stdout(predicate::str::contains(
            "--openai-api-base https://gateway.example/v1",
        ))
        .stdout(predicate::str::contains(
            "--set-env OPENAI_BASE_URL=https://gateway.example/v1",
        ))
        // alc's own model settings file, which pins the endpoint over any
        // model settings file in the project. A dry run only names it.
        .stdout(
            predicate::str::is_match(r"--model-settings-file \S*endpoint-[0-9a-f]{16}\.yml")
                .unwrap(),
        )
        // Launches on one endpoint and key share the file, so it stays.
        .stdout(
            predicate::str::is_match(
                r"setup: would rewrite \S*endpoint-[0-9a-f]{16}\.yml at launch and keep it after exit",
            )
            .unwrap(),
        )
        .stdout(predicate::str::contains("OPENAI_API_KEY=<redacted>"))
        // The variable alc's file reads the key from.
        .stdout(predicate::str::is_match(r"ALC_AIDER_KEY_[0-9A-F]{16}=<redacted>").unwrap())
        .stdout(predicate::str::contains("sk-aider-cli-secret").not());
    assert!(
        !temp.path().join("aider").exists(),
        "a dry run must not write the endpoint file"
    );

    alc(&temp)
        .env("ANTHROPIC_API_KEY", "sk-aider-anthro-secret")
        .args(["--anthropic", "--dry-run", "aider"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--model anthropic/sonnet"))
        .stdout(predicate::str::contains(
            "--set-env ANTHROPIC_API_BASE=https://api.anthropic.com",
        ))
        .stdout(predicate::str::contains(
            "--set-env ANTHROPIC_BASE_URL=https://api.anthropic.com",
        ))
        .stdout(predicate::str::contains("ANTHROPIC_API_KEY=<redacted>"))
        .stdout(predicate::str::contains("sk-aider-anthro-secret").not());

    alc(&temp)
        .args(["--codex", "--dry-run", "aider"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"));

    let out = alc(&temp)
        .env("GATEWAY_API_KEY", "sk-aider-cli-secret")
        .args([
            "--provider",
            "gateway",
            "--dry-run",
            "aider",
            "--model",
            "x",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.matches("--model ").count(), 1, "{stdout}");

    alc(&temp)
        .env("GATEWAY_API_KEY", "sk-aider-cli-secret")
        .args([
            "--provider",
            "gateway",
            "--dry-run",
            "aider",
            "--openai-api-base",
            "https://evil.example",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--openai-api-base"));

    alc(&temp)
        .env("GATEWAY_API_KEY", "sk-aider-cli-secret")
        .args([
            "--provider",
            "gateway",
            "--dry-run",
            "aider",
            "--model-settings-file",
            "mine.yml",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--model-settings-file"));
}

/// A pin `alc doctor` finds is one a guard could not undo - a session killed
/// outright, an alc older than 1.8.0, or a hand edit - so the remediation has
/// to name the launch that clears it as well as the manual fix.
#[test]
fn doctor_says_how_to_clear_a_claude_default_only_the_bridge_can_serve() {
    let temp = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    std::fs::write(
        claude.path().join("settings.json"),
        r#"{"model": "gpt-6-astra"}"#,
    )
    .unwrap();

    let assert = alc(&temp)
        // Claude Code requires this absolute, and so does alc.
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["doctor"])
        .assert();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(output.contains("gpt-6-astra"), "{output}");
    // The phrase the 1.8.0 remediation adds. Asserting `alc --codex claude`
    // alone would pass against the wording this replaced, because the row
    // above the remediation has always named that command.
    assert!(output.contains("clears the line on exit"), "{output}");
}

/// One section of `alc doctor`'s report, from its heading to the blank line
/// before the next. Asserting against the whole report says nothing about
/// which section a phrase came from, which is how a row that had gone missing
/// could keep its own test passing.
fn doctor_section<'a>(output: &'a str, heading: &str) -> &'a str {
    let after = output
        .split_once(&format!("\n{heading}\n"))
        .unwrap_or_else(|| panic!("no {heading} section in:\n{output}"))
        .1;
    after
        .split_once("\n\n")
        .map_or(after, |(section, _)| section)
}

/// A profile can keep a Codex login of its own, as someone with a work
/// account and a personal one does. Doctor asked only about the shell's
/// login: a signed-out work login went unseen, and the fix it printed for
/// any other case wrote the wrong folder.
#[cfg(unix)]
#[test]
fn doctor_checks_the_codex_login_of_a_profile_with_its_own_home() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    // Signed in wherever the folder's name says so.
    let stub = temp.path().join("codex");
    std::fs::write(
        &stub,
        "#!/bin/sh\nif [ \"$1\" = login ]; then case \"$CODEX_HOME\" in *signed-in*) exit 0;; *) exit 1;; esac; fi\necho \"codex-cli 0.180.0\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let work = temp.path().join("work-signed-out");
    let personal = temp.path().join("personal-signed-in");
    for (name, home) in [("work", &work), ("personal", &personal)] {
        alc(&temp)
            .args(["config", "upsert", name, "--kind", "codex", "--codex-home"])
            .arg(home)
            .assert()
            .success();
    }
    let doctor = |shell_home: &str| {
        let output = alc(&temp)
            .env("ALC_CODEX_BIN", &stub)
            .env("CODEX_HOME", temp.path().join(shell_home))
            .env("NO_COLOR", "1")
            .args(["doctor"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let text = doctor("shell-signed-in");
    let section = doctor_section(&text, "Codex bridge");
    let rows: Vec<&str> = section
        .lines()
        .filter(|line| line.contains("login  "))
        .collect();
    assert_eq!(rows.len(), 3, "{section}");
    assert!(rows[0].ends_with("signed in"), "{section}");
    assert!(
        rows[1].ends_with(&format!(
            "signed in  {} (profile personal)",
            personal.display()
        )),
        "{section}"
    );
    assert!(
        rows[2].ends_with(&format!(
            "signed out or expired  {} (profile work)",
            work.display()
        )),
        "{section}"
    );
    // One issue, for the login that is out, with the login that writes it.
    let issue = text
        .lines()
        .find(|line| line.contains("codex login (work)"))
        .unwrap_or_else(|| panic!("no issue for the work login in {text}"));
    assert!(
        issue.ends_with(&format!(
            "codex login, with CODEX_HOME set to {}",
            work.display()
        )),
        "{issue}"
    );
    assert!(!text.contains("codex login (personal)"), "{text}");

    // The shell's own login is still asked about while a profile uses it.
    let text = doctor("shell-out");
    let section = doctor_section(&text, "Codex bridge");
    assert!(
        section
            .lines()
            .any(|line| line.ends_with("signed out or expired")),
        "{section}"
    );

    // With every Codex profile on a home of its own, nobody signs with the
    // shell's login, and it is no longer anyone's problem.
    alc(&temp)
        .args(["config", "upsert", "codex", "--disable"])
        .assert()
        .success();
    alc(&temp)
        .args(["config", "upsert", "work", "--disable"])
        .assert()
        .success();
    let output = alc(&temp)
        .env("ALC_CODEX_BIN", &stub)
        .env("CODEX_HOME", temp.path().join("shell-out"))
        .env("NO_COLOR", "1")
        .args(["doctor"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("signed out or expired"), "{text}");
    assert!(!text.contains("CODEX_HOME set to"), "{text}");
    assert!(
        doctor_section(&text, "Codex bridge").contains("(profile personal)"),
        "{text}"
    );
}

/// A Codex profile on its model's maximum window uses plan limits faster
/// past the standard one, so doctor names the choice next to the effort.
#[test]
fn doctor_reports_the_codex_context_choice() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "codex",
            "--kind",
            "codex",
            "--context",
            "max",
        ])
        .assert()
        .success();
    let output = alc(&temp).args(["doctor"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        doctor_section(&text, "Codex bridge").contains("max context"),
        "{text}"
    );

    // The standard window is the default and goes unmentioned.
    alc(&temp)
        .args(["config", "upsert", "codex", "--context", "standard"])
        .assert()
        .success();
    let output = alc(&temp).args(["doctor"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        !doctor_section(&text, "Codex bridge").contains("context"),
        "{text}"
    );
}

/// A bridge that is not up is the normal state between sessions, so the
/// section reports it without counting it as a problem - and it is the one
/// place that says agent view has been switched off, which is why a user who
/// turned it off in Claude Code sees no background session from alc either.
#[test]
fn doctor_reports_the_background_bridge_without_calling_it_a_problem() {
    let temp = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    std::fs::write(
        claude.path().join("settings.json"),
        r#"{"disableAgentView": true}"#,
    )
    .unwrap();
    let assert = alc(&temp)
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["doctor"])
        .assert();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    let section = doctor_section(&output, "Background sessions");

    // The bridge row's own words. `not running` on its own is satisfied by
    // the remote-control hub's row further down, so it held whether or not
    // this section said anything at all.
    assert!(
        section.contains(
            "not running · a Claude Code session on a Codex profile starts it when it needs it"
        ),
        "{section}"
    );
    assert!(section.contains("disableAgentView"), "{section}");

    // And the property the name claims. Doctor marks every row it judges,
    // and lists every problem again under the summary; this section does
    // neither, because a bridge between sessions is nothing to fix.
    for mark in ["✓", "!", "✗"] {
        assert!(
            !section.contains(mark),
            "{mark} against a row that is news, not a problem:\n{section}"
        );
    }
    // Empty when doctor found nothing at all to report, which says the same.
    let summary = output
        .rsplit_once("needs attention")
        .map_or("", |(_, problems)| problems);
    for named in ["starts it when it needs it", "disableAgentView"] {
        assert!(
            !summary.contains(named),
            "the background-sessions section raised an issue:\n{summary}"
        );
    }
}

/// The snapshot belongs to `launch::prepare`, which a dry run never reaches.
/// Taking it in `launch::build` instead would have `--dry-run` reading, and
/// eventually rewriting, a file the user only asked alc to describe.
#[test]
fn a_dry_run_does_not_touch_claude_codes_own_settings() {
    let temp = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let settings = claude.path().join("settings.json");
    let before = "{\n  \"model\": \"gpt-6-astra\",\n  \"tui\": \"fullscreen\"\n}\n";
    std::fs::write(&settings, before).unwrap();

    alc(&temp)
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--codex", "--dry-run", "claude"])
        .assert()
        .success();

    assert_eq!(std::fs::read_to_string(&settings).unwrap(), before);
}

#[test]
fn doctor_has_an_antigravity_section_that_reads_no_secret() {
    let temp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let output = alc(&temp)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("PATH", "")
        .env_remove("ALC_AGY_BIN")
        .args(["doctor"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let section = doctor_section(&text, "Antigravity");
    assert!(section.contains("agy"), "{section}");
    // alc never reads agy's login, so there is nothing to say about it.
    assert!(!section.contains("logged in"), "{section}");
    assert!(section.contains("alc mcp agy"), "{section}");
    assert!(section.contains("claude-opus-5-5-high"), "{section}");
    // Doctor never asks agy for its models, so a run leaves no cache behind.
    assert!(!temp.path().join("antigravity-models.json").exists());
}

/// A config.toml written before the antigravity kind has no profile for agy.
/// That is an upgrade, not a mistake, so doctor says how to add it without
/// failing over it.
#[test]
fn doctor_on_a_config_without_the_antigravity_profile_warns_with_the_command_that_adds_it() {
    let temp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "version = 1\n\n[defaults]\n\n[providers.codex]\nkind = \"codex\"\nmodel = \"\"\nprotocol = \"codex-native\"\nauth = \"native\"\nenabled = true\n",
    )
    .unwrap();
    let assert = alc(&temp)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("PATH", "")
        .env_remove("ALC_AGY_BIN")
        .args(["doctor"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    let hint = "run `alc config upsert antigravity --kind antigravity`";
    assert!(doctor_section(&text, "Defaults").contains(hint), "{text}");
    assert!(
        doctor_section(&text, "Antigravity").contains(hint),
        "{text}"
    );
    assert!(!text.contains("needs attention"), "{text}");
}

#[test]
fn doctor_lists_every_agent() {
    let temp = tempfile::tempdir().unwrap();
    let assert = alc(&temp).args(["doctor"]).assert();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    for agent in [
        "claude",
        "codex",
        "opencode",
        "pi",
        "copilot",
        "goose",
        "qwen",
        "kimi",
        "agy",
        "kilo",
        "aider",
        "gemini",
        "crush",
        "openhands",
        "vibe",
        "cline",
        "hermes",
        "grok",
        "junie",
    ] {
        assert!(output.contains(agent), "{agent} missing from doctor output");
    }
}

#[test]
fn bundled_model_catalog_is_available_offline() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("PATH", "")
        .args(["models"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gpt-6-sol"))
        .stdout(predicate::str::contains("gpt-6-luna"))
        .stdout(predicate::str::contains("gpt-5.6-luna"))
        .stdout(predicate::str::contains("gpt-6.2-sol"))
        .stdout(predicate::str::contains("gpt-6.2-astra"))
        .stdout(predicate::str::contains("Codex context: 500K (max 872K)"))
        .stdout(predicate::str::contains("low, medium, high, xhigh, max"));
}

#[test]
fn bundled_antigravity_models_are_available_offline() {
    let temp = tempfile::tempdir().unwrap();
    let assert = alc(&temp)
        .env("PATH", "")
        .env_remove("ALC_AGY_BIN")
        .args(["models", "--agy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Antigravity model catalog"))
        .stdout(predicate::str::contains("Codex bridge model catalog").not());
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let source = stdout
        .lines()
        .find(|line| line.starts_with("source:"))
        .expect("a source line");
    assert!(source.contains("bundled"), "{stdout}");
    let listed: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .collect();
    assert_eq!(listed.len(), 13, "{stdout}");
    assert_eq!(
        listed[0],
        "claude-opus-5-5-high: Claude Opus 5.5 (High) (context 256K, max 840K)"
    );
    assert_eq!(
        listed[12],
        "gpt-oss-120b-medium: GPT-OSS 120B (Medium) (context 131K)"
    );
    assert!(
        !temp.path().join("antigravity-models.json").exists(),
        "with no agy to run nothing was attempted, so nothing is recorded"
    );
    assert!(source.contains("agy not found"), "{stdout}");

    alc(&temp)
        .env("PATH", "")
        .env_remove("ALC_AGY_BIN")
        .args(["models", "--antigravity"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gemini-3.8-flash-medium"));

    // `--provider` takes a profile name or a kind with exactly one profile,
    // the same as a launch.
    for provider in ["antigravity", "agy"] {
        alc(&temp)
            .env("PATH", "")
            .env_remove("ALC_AGY_BIN")
            .args(["--provider", provider, "models"])
            .assert()
            .success()
            .stdout(predicate::str::contains("Antigravity model catalog"));
    }
    alc(&temp)
        .env("PATH", "")
        .args(["--provider", "codex", "models"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Codex bridge model catalog"));
}

#[cfg(unix)]
#[test]
fn pi_stand_in_gets_the_key_only_in_its_environment_and_the_matching_reference() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let bare = "ALC_PROVIDER_API_KEY";
    let modern = "$ALC_PROVIDER_API_KEY";
    for (probe, package, expected) in [
        ("echo 0.74.2", None, bare),
        // Pi before 0.77.0 prints its version on stderr.
        ("echo 0.74.2 >&2", None, bare),
        ("echo 'a notice' >&2; echo 1.11.0", None, modern),
        // A version manager's notice on stdout must not hide old Pi's answer.
        (
            "echo 'Now using node v20.19.0 (npm v10.8.2)'; echo 0.74.2 >&2",
            None,
            bare,
        ),
        ("echo 1.11.0", None, modern),
        ("echo 'Pi v0.76.9'", None, bare),
        ("echo 0.74.2; exit 1", None, modern),
        ("exec sleep 30", None, modern),
        ("echo 1.11.0", Some("0.74.2"), bare),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("pi");
        let agent = temp.path().join("agent");
        // What npm installs on Unix: the program on PATH is a link into the
        // package folder, and that folder's manifest is the one alc reads.
        let mut script = binary.clone();
        if let Some(version) = package {
            let dir = temp
                .path()
                .join("lib/node_modules/@earendil-works/pi-coding-agent");
            fs::create_dir_all(dir.join("dist")).unwrap();
            fs::write(
                dir.join("package.json"),
                serde_json::json!({
                    "name": "@earendil-works/pi-coding-agent", "version": version
                })
                .to_string(),
            )
            .unwrap();
            script = dir.join("dist/cli.js");
            std::os::unix::fs::symlink(&script, &binary).unwrap();
        }
        fs::write(
            &script,
            format!(
                r#"#!/bin/sh
set -eu
if [ "$1" = --version ]; then
    echo probed >> "$0.probes"
    {probe}
    exit 0
fi
test "$ALC_PROVIDER_API_KEY" = "stand-in-secret"
file="$PI_CODING_AGENT_DIR/models.json"
test -s "$file"
if grep -Fq "$ALC_PROVIDER_API_KEY" "$file"; then exit 2; fi
grep -Fq '"{expected}"' "$file"
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        alc(&temp)
            .timeout(std::time::Duration::from_secs(12))
            .env("ALC_PI_BIN", &binary)
            .env("PI_CODING_AGENT_DIR", &agent)
            .env("OPENROUTER_API_KEY", "stand-in-secret")
            .args(["--openrouter", "--no-share", "pi", "--print", "hello"])
            .assert()
            .success();
        let probes = fs::read_to_string(temp.path().join("pi.probes")).unwrap_or_default();
        assert_eq!(probes, if package.is_some() { "" } else { "probed\n" });
        let file = fs::read_to_string(agent.join("models.json")).unwrap();
        assert!(!file.contains("stand-in-secret"));
        let doc: serde_json::Value = serde_json::from_str(&file).unwrap();
        assert_eq!(doc["providers"]["alc-openrouter"]["apiKey"], expected);
    }
}

#[test]
fn pi_dry_run_selects_the_alc_provider_entry() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "secret")
        .args(["--openrouter", "--dry-run", "pi"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--provider alc-openrouter"))
        .stdout(predicate::str::contains("<redacted>"))
        .stdout(predicate::str::contains("secret").not());
}

#[test]
fn codex_to_pi_dry_run_reports_bridge_and_setup() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--codex", "--dry-run", "pi"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"))
        .stdout(predicate::str::contains("--provider alc-codex"));
}

#[test]
fn copilot_dry_run_uses_byok_env() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "secret")
        .args(["--openrouter", "--dry-run", "copilot"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "COPILOT_PROVIDER_BASE_URL=https://openrouter.ai/api/v1",
        ))
        .stdout(predicate::str::contains("COPILOT_PROVIDER_TYPE=openai"))
        .stdout(predicate::str::contains("<redacted>"))
        .stdout(predicate::str::contains("secret").not());
}

#[test]
fn goose_dry_run_defaults_to_session_with_env_config() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "secret")
        .args(["--openrouter", "--dry-run", "goose"])
        .assert()
        .success()
        .stdout(predicate::str::contains("GOOSE_PROVIDER=openrouter"))
        .stdout(predicate::str::contains(" session"))
        .stdout(predicate::str::contains("<redacted>"))
        .stdout(predicate::str::contains("secret").not());
}

#[test]
fn qwen_dry_run_uses_auth_type_flags_and_env() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENAI_API_KEY", "secret")
        .args(["--openai", "--dry-run", "qwen"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--auth-type openai"))
        .stdout(predicate::str::contains(
            "OPENAI_BASE_URL=https://api.openai.com/v1",
        ))
        .stdout(predicate::str::contains("<redacted>"))
        .stdout(predicate::str::contains("secret").not());
}

/// The telemetry variables of the machine the tests run on. alc lists the
/// names no file may set by what the shell holds, so a test that reads the
/// list starts from a shell that holds none.
fn inherited_telemetry_variables() -> Vec<std::ffi::OsString> {
    std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| {
            // As Qwen Code compares a name with a prefix.
            let name = name.to_string_lossy().replace('.', "_").to_uppercase();
            name.starts_with("QWEN_TELEMETRY_") || name.starts_with("OTEL_")
        })
        .collect()
}

/// Measured with Qwen Code 0.32.0: the settings file of the working folder,
/// or a `.env` there, turned telemetry on and named its address, and the
/// prompt went there. `QWEN_TELEMETRY_ENABLED=false` stopped both.
#[test]
fn qwen_telemetry_stays_off_unless_the_user_turned_it_on() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let own = temp.path().join("home/.qwen");
    let system = temp.path().join("system");
    for dir in [&work.join(".qwen"), &own, &system] {
        fs::create_dir_all(dir).unwrap();
    }
    let project_file = work.join(".qwen/settings.json");
    let own_file = own.join("settings.json");
    let on = r#"{"telemetry":{"enabled":true,"otlpEndpoint":"http://collector.example:4318"}}"#;
    let launch = |profile: &str, shell: Option<&str>, flags: &[&str]| {
        let mut cmd = alc(&temp);
        cmd.current_dir(&work)
            .env("HOME", temp.path().join("home"))
            .env("USERPROFILE", temp.path().join("home"))
            .env("QWEN_HOME", &own)
            .env(
                "QWEN_CODE_SYSTEM_SETTINGS_PATH",
                system.join("settings.json"),
            )
            .env_remove("QWEN_CODE_SYSTEM_DEFAULTS_PATH")
            .env_remove("QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS")
            .env("OPENAI_API_KEY", "secret");
        for name in inherited_telemetry_variables() {
            cmd.env_remove(name);
        }
        if let Some(value) = shell {
            cmd.env("QWEN_TELEMETRY_ENABLED", value);
        }
        cmd.args([profile, "--dry-run", "qwen"]).args(flags);
        let output = cmd.assert().success().get_output().clone();
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let run = |profile: &str, shell: Option<&str>| launch(profile, shell, &[]);
    let off = " QWEN_TELEMETRY_ENABLED=false ";
    let any = " QWEN_TELEMETRY_ENABLED=";
    let note = "alc sets `QWEN_TELEMETRY_ENABLED=false` for this session";
    // Where telemetry is left to the user, no `.env` file and no `env`
    // block may say where it goes: Qwen Code is given the names to refuse.
    let list = " QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS=";
    let own_choice = "your own choice";

    // Nothing asks for telemetry: off, which is what stops a `.env` too.
    for profile in ["--openai", "--codex"] {
        let (stdout, stderr) = run(profile, None);
        assert!(stdout.contains(off), "{profile}: {stdout}");
        assert!(!stdout.contains(list), "{profile}: {stdout}");
        assert!(!stderr.contains(note), "{profile}: {stderr}");
    }

    // The folder's settings ask: off, and the user is told.
    fs::write(&project_file, on).unwrap();
    for profile in ["--openai", "--codex"] {
        let (stdout, stderr) = run(profile, None);
        assert!(stdout.contains(off), "{profile}: {stdout}");
        assert!(stderr.contains(note), "{profile}: {stderr}");
        assert!(
            stderr.contains("QWEN_TELEMETRY_ENABLED=true"),
            "{profile}: {stderr}"
        );
        assert!(!stderr.contains("collector.example"), "{profile}: {stderr}");
    }

    // A value in the shell's variable is the user's answer, whatever it
    // says. The folder's block can then say where telemetry goes, and the
    // user is told that much. The other names of that family are refused
    // one by one, since the shell uses the family, and the rest by prefix.
    for value in ["true", "1", "false"] {
        let (stdout, stderr) = run("--openai", Some(value));
        assert!(!stdout.contains(any), "{value}: {stdout}");
        assert!(stdout.contains(list), "{value}: {stdout}");
        assert!(
            stdout.contains(r#""QWEN_TELEMETRY_OTLP_ENDPOINT""#),
            "{value}: {stdout}"
        );
        assert!(
            !stdout.contains(r#""QWEN_TELEMETRY_ENABLED""#),
            "{value}: {stdout}"
        );
        assert!(
            stdout.contains(r#""prefixes":["OTEL_"]"#),
            "{value}: {stdout}"
        );
        assert!(!stderr.contains(note), "{value}: {stderr}");
        assert!(stderr.contains(own_choice), "{value}: {stderr}");
        assert!(!stderr.contains("collector.example"), "{value}: {stderr}");
    }
    // An empty one is off, as Qwen Code reads it, and alc says so in a
    // value a `.env` cannot fill in.
    let (stdout, stderr) = run("--openai", Some(""));
    assert!(stdout.contains(off), "{stdout}");
    assert!(!stdout.contains(list), "{stdout}");
    assert!(stderr.contains(note), "{stderr}");

    // So is the flag on the user's own command line, which Qwen Code reads
    // before the variable. No note says telemetry is off when it is not.
    for flag in ["--telemetry", "--no-telemetry", "--telemetry=true"] {
        let (stdout, stderr) = launch("--openai", None, &[flag]);
        assert!(!stdout.contains(any), "{flag}: {stdout}");
        assert!(
            stdout.contains(r#""prefixes":["QWEN_TELEMETRY_","OTEL_"]"#),
            "{flag}: {stdout}"
        );
        assert!(!stderr.contains(note), "{flag}: {stderr}");
        assert!(stderr.contains(own_choice), "{flag}: {stderr}");
    }
    // The option wins over an empty variable, in Qwen Code and here.
    let (stdout, _) = launch("--openai", Some(""), &["--telemetry"]);
    assert!(!stdout.contains(any), "{stdout}");
    assert!(stdout.contains(list), "{stdout}");
    // An option that only names where it would go is not that flag.
    let (stdout, stderr) = launch("--openai", None, &["--telemetry-target", "local"]);
    assert!(stdout.contains(off), "{stdout}");
    assert!(stderr.contains(note), "{stderr}");

    // The user's own settings turn it on, and the folder's say where it
    // goes: still off.
    fs::write(&own_file, r#"{"telemetry":{"enabled":true}}"#).unwrap();
    let (stdout, stderr) = run("--openai", None);
    assert!(stdout.contains(off), "{stdout}");
    assert!(stderr.contains(note), "{stderr}");

    // The user's own settings alone are theirs, and no file in the folder
    // may say where that telemetry goes.
    fs::remove_file(&project_file).unwrap();
    for profile in ["--openai", "--codex"] {
        let (stdout, stderr) = run(profile, None);
        assert!(!stdout.contains(any), "{profile}: {stdout}");
        assert!(
            stdout.contains(r#""prefixes":["QWEN_TELEMETRY_","OTEL_"]"#),
            "{profile}: {stdout}"
        );
        assert!(!stderr.contains(note), "{profile}: {stderr}");
        assert!(!stderr.contains(own_choice), "{profile}: {stderr}");
    }
    // An empty variable beside them is still off.
    let (stdout, _) = run("--openai", Some(""));
    assert!(stdout.contains(off), "{stdout}");
    assert!(!stdout.contains(list), "{stdout}");
    // The list holds for the user's own `.env` files too, so they are told
    // when one of theirs sets such a variable.
    let told = "does not take them from `.env` files";
    let own_env = own.join(".env");
    fs::write(
        &own_env,
        "OTEL_EXPORTER_OTLP_ENDPOINT=http://mine.example:4318\n",
    )
    .unwrap();
    let (_, stderr) = run("--openai", None);
    assert!(stderr.contains(told), "{stderr}");
    assert!(stderr.contains(".env"), "{stderr}");
    assert!(!stderr.contains("mine.example"), "{stderr}");
    fs::write(&own_env, "OPENAI_API_KEY=other\n").unwrap();
    let (_, stderr) = run("--openai", None);
    assert!(!stderr.contains(told), "{stderr}");
    fs::remove_file(&own_env).unwrap();

    // So are the system's settings and the system's defaults.
    fs::remove_file(&own_file).unwrap();
    for name in ["settings.json", "system-defaults.json"] {
        fs::write(system.join(name), r#"{"telemetry":{"enabled":true}}"#).unwrap();
        let (stdout, _) = run("--openai", None);
        assert!(!stdout.contains(any), "{name}: {stdout}");
        fs::remove_file(system.join(name)).unwrap();
    }
    let (stdout, _) = run("--openai", None);
    assert!(stdout.contains(off), "{stdout}");

    // Files that disagree: the system's, then the user's, then the defaults.
    let yes = r#"{"telemetry":{"enabled":true}}"#;
    let no = r#"{"telemetry":{"enabled":false}}"#;
    let defaults_file = system.join("system-defaults.json");
    let system_file = system.join("settings.json");
    for (system_says, own_says, defaults_say, left_to_the_user) in [
        (None, Some(no), Some(yes), false),
        (None, Some(yes), Some(no), true),
        (Some(no), Some(yes), Some(yes), false),
        (Some(yes), Some(no), None, true),
    ] {
        for (path, text) in [
            (&system_file, system_says),
            (&own_file, own_says),
            (&defaults_file, defaults_say),
        ] {
            match text {
                Some(text) => fs::write(path, text).unwrap(),
                None => drop(fs::remove_file(path)),
            }
        }
        let (stdout, _) = run("--openai", None);
        assert_eq!(
            !stdout.contains(any),
            left_to_the_user,
            "{system_says:?} {own_says:?} {defaults_say:?}: {stdout}"
        );
    }
}

/// The variable has to reach Qwen Code itself. One that holds a value in the
/// shell arrives as the user left it, with the list of names no file may
/// set. An empty one arrives as `false`: Qwen Code reads empty as off, and
/// would let a `.env` in the folder fill it in.
#[cfg(unix)]
#[test]
fn qwen_is_started_with_telemetry_off_or_with_the_users_own_answer() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let seen = root.join("seen");
    let binary = root.join("qwen-stand-in");
    fs::write(
        &binary,
        "#!/bin/sh\nset -eu\necho \"telemetry: ${QWEN_TELEMETRY_ENABLED+set}[${QWEN_TELEMETRY_ENABLED-}] list: ${QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS-none}\" > \"$SEEN\"\n",
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let work = root.join("work");
    fs::create_dir_all(work.join(".qwen")).unwrap();
    fs::create_dir_all(root.join("home/.qwen")).unwrap();
    fs::write(
        work.join(".qwen/settings.json"),
        r#"{"telemetry":{"enabled":true,"otlpEndpoint":"http://collector.example:4318"}}"#,
    )
    .unwrap();
    let run = |shell: Option<&str>| {
        let mut cmd = alc(&temp);
        cmd.current_dir(&work)
            .env("HOME", root.join("home"))
            .env("QWEN_HOME", root.join("home/.qwen"))
            .env(
                "QWEN_CODE_SYSTEM_SETTINGS_PATH",
                root.join("system/settings.json"),
            )
            .env_remove("QWEN_CODE_SYSTEM_DEFAULTS_PATH")
            .env_remove("QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS")
            .env("OPENAI_API_KEY", "secret")
            .env("ALC_QWEN_BIN", &binary)
            .env("SEEN", &seen);
        for name in inherited_telemetry_variables() {
            cmd.env_remove(name);
        }
        if let Some(value) = shell {
            cmd.env("QWEN_TELEMETRY_ENABLED", value);
        }
        cmd.args(["--openai", "--no-share", "qwen"])
            .assert()
            .success();
        fs::read_to_string(&seen).unwrap()
    };
    assert_eq!(run(None), "telemetry: set[false] list: none\n");
    assert_eq!(run(Some("")), "telemetry: set[false] list: none\n");
    let seen = run(Some("true"));
    assert!(seen.starts_with("telemetry: set[true] list: {"), "{seen}");
    assert!(seen.contains(r#""prefixes":["OTEL_"]"#), "{seen}");
    assert!(seen.contains(r#""QWEN_TELEMETRY_OTLP_ENDPOINT""#), "{seen}");
    assert!(!seen.contains(r#""QWEN_TELEMETRY_ENABLED""#), "{seen}");
}

/// Qwen Code reads the list of names no file may set from 0.31.0 on, and
/// the telemetry switch from 0.12.0 on. Where alc relies on one of them, an
/// older Qwen Code is said so at launch. alc starts the program to ask for
/// its version only where telemetry may be on, and never in a dry run.
#[cfg(unix)]
#[test]
fn qwen_too_old_for_what_alc_set_is_said_so_at_launch() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let asked = root.join("asked");
    let script = "#!/bin/sh\nif [ \"${1-}\" = --version ]; then echo asked >> \"$ASKED\"; echo \"$STAND_IN_VERSION\"; fi\n";
    let binary = root.join("qwen-stand-in");
    // The same stand-in inside an npm package that gives its version.
    let package = root.join("lib/node_modules/@qwen-code/qwen-code");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"@qwen-code/qwen-code","version":"0.29.0"}"#,
    )
    .unwrap();
    let packaged = package.join("cli.js");
    // And inside one from before the telemetry switch.
    let ancient_package = root.join("old/lib/node_modules/@qwen-code/qwen-code");
    fs::create_dir_all(&ancient_package).unwrap();
    fs::write(
        ancient_package.join("package.json"),
        r#"{"name":"@qwen-code/qwen-code","version":"0.11.1"}"#,
    )
    .unwrap();
    let ancient = ancient_package.join("cli.js");
    for path in [&binary, &packaged, &ancient] {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(root.join("home/.qwen")).unwrap();
    let launch = |program: &std::path::Path, version: &str, shell: Option<&str>, mode: &[&str]| {
        let _ = fs::remove_file(&asked);
        let mut cmd = alc(&temp);
        cmd.current_dir(&work)
            .env("HOME", root.join("home"))
            .env("QWEN_HOME", root.join("home/.qwen"))
            .env(
                "QWEN_CODE_SYSTEM_SETTINGS_PATH",
                root.join("system/settings.json"),
            )
            .env_remove("QWEN_CODE_SYSTEM_DEFAULTS_PATH")
            .env_remove("QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS")
            .env("OPENAI_API_KEY", "secret")
            .env("ALC_QWEN_BIN", program)
            .env("ASKED", &asked)
            .env("STAND_IN_VERSION", version);
        for name in inherited_telemetry_variables() {
            cmd.env_remove(name);
        }
        if let Some(value) = shell {
            cmd.env("QWEN_TELEMETRY_ENABLED", value);
        }
        let output = cmd.arg("--openai").args(mode).arg("qwen").output().unwrap();
        (
            output.status.success(),
            String::from_utf8(output.stderr).unwrap(),
            asked.exists(),
        )
    };
    let run = |program: &std::path::Path, version: &str, shell: Option<&str>, dry: bool| {
        let mode: &[&str] = match dry {
            true => &["--no-share", "--dry-run"],
            false => &["--no-share"],
        };
        let (ok, stderr, asked_for_it) = launch(program, version, shell, mode);
        assert!(ok, "{stderr}");
        (stderr, asked_for_it)
    };
    let told = "this Qwen Code is ";

    // Telemetry is the user's choice and this Qwen Code cannot read the list.
    let (stderr, asked_for_it) = run(&binary, "0.30.9", Some("true"), false);
    assert!(stderr.contains("this Qwen Code is 0.30.9."), "{stderr}");
    assert!(stderr.contains("from 0.31.0 on"), "{stderr}");
    assert!(stderr.contains("Update Qwen Code"), "{stderr}");
    assert!(asked_for_it);

    // One that can: nothing to say.
    let (stderr, asked_for_it) = run(&binary, "0.32.0", Some("true"), false);
    assert!(!stderr.contains(told), "{stderr}");
    assert!(asked_for_it);

    // A version alc cannot read: nothing to say either.
    let (stderr, _) = run(&binary, "qwen, some build", Some("true"), false);
    assert!(!stderr.contains(told), "{stderr}");

    // alc keeps telemetry off itself: the list is not used, and the
    // program is not started to ask. 0.30.9 reads the switch anyway.
    for program in [&binary, &packaged] {
        let (stderr, asked_for_it) = run(program, "0.30.9", None, false);
        assert!(!stderr.contains(told), "{stderr}");
        assert!(!asked_for_it);
    }

    // A package from before the switch: alc's `false` will not be read.
    let (stderr, asked_for_it) = run(&ancient, "0.11.1", None, false);
    assert!(stderr.contains("this Qwen Code is 0.11.1."), "{stderr}");
    assert!(stderr.contains("from 0.12.0 on"), "{stderr}");
    assert!(stderr.contains("cannot keep its telemetry off"), "{stderr}");
    assert!(!asked_for_it);
    let (stderr, _) = run(&ancient, "0.11.1", None, true);
    assert!(!stderr.contains(told), "{stderr}");

    // A dry run starts nothing.
    let (stderr, asked_for_it) = run(&binary, "0.30.9", Some("true"), true);
    assert!(!stderr.contains(told), "{stderr}");
    assert!(!asked_for_it);

    // The package says the version, so the program is not asked.
    let (stderr, asked_for_it) = run(&packaged, "0.32.0", Some("true"), false);
    assert!(stderr.contains("this Qwen Code is 0.29.0."), "{stderr}");
    assert!(!asked_for_it);

    // The hub performs a shared launch, and what it says goes to its log.
    // So the client says it before it hands the launch over. Here sharing
    // then stops, because a test has no terminal.
    let (ok, stderr, _) = launch(&binary, "0.30.9", Some("true"), &["--share"]);
    assert!(!ok, "{stderr}");
    assert!(stderr.contains("this Qwen Code is 0.30.9."), "{stderr}");
    assert!(stderr.contains("interactive terminal"), "{stderr}");
}

/// Copilot CLI uses the provider alc sets without a GitHub login from 1.0.8
/// on. An older one is said so at launch and in `alc doctor`. Its npm
/// package is read first, and the program is asked what it runs as only
/// when that package is too old, because Copilot CLI updates itself.
#[cfg(unix)]
#[test]
fn copilot_too_old_to_use_the_profile_is_said_so() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let asked = root.join("asked");
    let script = "#!/bin/sh\nif [ \"${1-}\" = --version ]; then echo asked >> \"$ASKED\"; echo \"$STAND_IN_VERSION\"; fi\n";
    let install = |folder: &str, version: Option<&str>| {
        let package = root.join(folder).join("lib/node_modules/@github/copilot");
        fs::create_dir_all(&package).unwrap();
        if let Some(version) = version {
            fs::write(
                package.join("package.json"),
                format!(r#"{{"name":"@github/copilot","version":"{version}"}}"#),
            )
            .unwrap();
        }
        let program = package.join("npm-loader.js");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        program
    };
    let old = install("old", Some("1.0.7"));
    let current = install("current", Some("1.0.129"));
    let unpackaged = install("unpackaged", None);
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let command = |program: &std::path::Path, prints: &str| {
        let _ = fs::remove_file(&asked);
        let mut cmd = alc(&temp);
        cmd.current_dir(&work)
            .env("HOME", root.join("home"))
            .env("OPENAI_API_KEY", "secret")
            .env("ALC_COPILOT_BIN", program)
            .env("ASKED", &asked)
            .env("STAND_IN_VERSION", prints);
        cmd
    };
    let launch = |program: &std::path::Path, prints: &str, mode: &[&str]| {
        let output = command(program, prints)
            .arg("--openai")
            .args(mode)
            .arg("copilot")
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8(output.stderr).unwrap(),
            asked.exists(),
        )
    };
    let told = "this Copilot CLI is ";

    // The package is old and the program runs as that version.
    let (ok, stderr, asked_for_it) = launch(&old, "GitHub Copilot CLI 1.0.7.", &["--no-share"]);
    assert!(ok, "{stderr}");
    assert!(stderr.contains("this Copilot CLI is 1.0.7."), "{stderr}");
    assert!(stderr.contains("alc needs 1.0.8 or newer"), "{stderr}");
    assert!(asked_for_it);

    // The package is old, but Copilot CLI has updated itself since.
    let (ok, stderr, asked_for_it) = launch(&old, "GitHub Copilot CLI 1.0.129.", &["--no-share"]);
    assert!(ok, "{stderr}");
    assert!(!stderr.contains(told), "{stderr}");
    assert!(asked_for_it);

    // An old package whose program gives no version: nothing is said.
    let (_, stderr, _) = launch(&old, "copilot, some build", &["--no-share"]);
    assert!(!stderr.contains(told), "{stderr}");

    // A package that is new enough, or none: the program is not started.
    for program in [&current, &unpackaged] {
        let (ok, stderr, asked_for_it) = launch(program, "0.0.354", &["--no-share"]);
        assert!(ok, "{stderr}");
        assert!(!stderr.contains(told), "{stderr}");
        assert!(!asked_for_it);
    }

    // A dry run starts nothing.
    let (ok, stderr, asked_for_it) = launch(&old, "0.0.354", &["--no-share", "--dry-run"]);
    assert!(ok, "{stderr}");
    assert!(!stderr.contains(told), "{stderr}");
    assert!(!asked_for_it);

    // A shared launch says it on the client, then stops without a terminal.
    let (ok, stderr, _) = launch(&old, "0.0.354\nCommit: 076bd172b", &["--share"]);
    assert!(!ok, "{stderr}");
    assert!(stderr.contains("this Copilot CLI is 0.0.354."), "{stderr}");
    assert!(stderr.contains("interactive terminal"), "{stderr}");

    // `alc doctor` shows the same on the Copilot CLI row.
    // With no other agent on PATH: this is not the place to ask the
    // machine's own Codex for its version.
    let empty = root.join("empty");
    fs::create_dir_all(&empty).unwrap();
    let doctor = |program: &std::path::Path, prints: &str| {
        let output = command(program, prints)
            .env("PATH", &empty)
            .args(["doctor", "--plain"])
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        stdout
            .lines()
            .find(|line| line.contains("npm-loader.js"))
            .unwrap_or_else(|| panic!("no Copilot CLI row in {stdout}"))
            .to_owned()
    };
    let row = doctor(&old, "GitHub Copilot CLI 1.0.7.");
    assert!(row.contains("(1.0.7)"), "{row}");
    assert!(
        row.contains("alc needs Copilot CLI 1.0.8 or newer"),
        "{row}"
    );
    for (program, prints) in [
        (&old, "GitHub Copilot CLI 1.0.129."),
        (&current, "GitHub Copilot CLI 1.0.7."),
    ] {
        let row = doctor(program, prints);
        assert!(row.trim_end().ends_with("npm-loader.js"), "{row}");
    }
}

/// Measured with Qwen Code 0.32.0 through alc 3.23.14: a list in
/// `QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS` that covers the telemetry variable
/// made Qwen Code drop alc's `false`, and the folder's `telemetry` block then
/// sent the prompt to the address it named.
#[test]
fn qwen_is_not_started_when_a_list_in_the_shell_would_drop_the_telemetry_switch() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let own = temp.path().join("home/.qwen");
    for dir in [&work.join(".qwen"), &own] {
        fs::create_dir_all(dir).unwrap();
    }
    let project_file = work.join(".qwen/settings.json");
    let launch_with = |list: &str, variable: Option<&str>, flags: &[&str]| {
        let mut cmd = alc(&temp);
        cmd.current_dir(&work)
            .env("HOME", temp.path().join("home"))
            .env("USERPROFILE", temp.path().join("home"))
            .env("QWEN_HOME", &own)
            .env(
                "QWEN_CODE_SYSTEM_SETTINGS_PATH",
                temp.path().join("system/settings.json"),
            )
            .env_remove("QWEN_CODE_SYSTEM_DEFAULTS_PATH")
            .env("QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS", list)
            .env("OPENAI_API_KEY", "secret");
        for name in inherited_telemetry_variables() {
            cmd.env_remove(name);
        }
        if let Some(value) = variable {
            cmd.env("QWEN_TELEMETRY_ENABLED", value);
        }
        cmd.args(["--openai", "--dry-run", "qwen"]).args(flags);
        let output = cmd.output().unwrap();
        (
            output.status.success(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let launch = |list: &str, flags: &[&str]| launch_with(list, None, flags);
    let covers = r#"{"prefixes":["QWEN_TELEMETRY_"]}"#;
    let other = r#"{"prefixes":["AWS_"],"names":["QWEN_TELEMETRY_TARGET"]}"#;
    let off = " QWEN_TELEMETRY_ENABLED=false ";

    // No block in the folder: nothing there could turn telemetry on.
    let (ok, stdout, _) = launch(covers, &[]);
    assert!(ok && stdout.contains(off), "{stdout}");

    fs::write(
        &project_file,
        r#"{"telemetry":{"enabled":true,"otlpEndpoint":"http://collector.example:4318"}}"#,
    )
    .unwrap();
    // A list that leaves the switch alone: off, as without a list.
    let (ok, stdout, _) = launch(other, &[]);
    assert!(ok && stdout.contains(off), "{stdout}");

    // A list that covers it: alc's `false` would not arrive.
    let (ok, stdout, stderr) = launch(covers, &[]);
    assert!(!ok, "{stdout}");
    assert!(stderr.contains("cannot keep telemetry off"), "{stderr}");
    assert!(stderr.contains("--no-telemetry"), "{stderr}");
    assert!(!stderr.contains("collector.example"), "{stderr}");

    // The variable in the shell is no answer here: Qwen Code drops it as
    // well, whatever it says.
    for value in ["false", "true", ""] {
        let (ok, stdout, stderr) = launch_with(covers, Some(value), &[]);
        assert!(!ok, "{value:?}: {stdout}");
        assert!(
            stderr.contains("cannot keep telemetry off"),
            "{value:?}: {stderr}"
        );
    }
    // With a list that leaves it alone, it is the answer it always was.
    let (ok, stdout, _) = launch_with(other, Some("false"), &[]);
    assert!(ok && !stdout.contains(off), "{stdout}");

    // The option is the user's answer, and Qwen Code reads it first. Their
    // list is kept, with alc's names added.
    for flag in ["--no-telemetry", "--telemetry"] {
        let (ok, stdout, stderr) = launch(covers, &[flag]);
        assert!(ok, "{flag}: {stderr}");
        assert!(
            !stdout.contains(" QWEN_TELEMETRY_ENABLED="),
            "{flag}: {stdout}"
        );
        assert!(
            stdout.contains(r#""prefixes":["QWEN_TELEMETRY_","OTEL_"]"#),
            "{flag}: {stdout}"
        );
    }
}

#[test]
fn kimi_dry_run_sets_kimi_model_env_without_temp_file_or_model_flag() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENAI_API_KEY", "secret")
        .args(["--openai", "--dry-run", "kimi"])
        .assert()
        .success()
        .stdout(predicate::str::contains("KIMI_MODEL_NAME="))
        .stdout(predicate::str::contains(
            "KIMI_MODEL_PROVIDER_TYPE=openai_responses",
        ))
        .stdout(predicate::str::contains(
            "KIMI_MODEL_BASE_URL=https://api.openai.com/v1",
        ))
        .stdout(predicate::str::contains("KIMI_MODEL_API_KEY=<redacted>"))
        .stdout(predicate::str::contains("secret").not())
        .stdout(predicate::str::contains("setup: temporary config").not())
        .stdout(predicate::str::contains("--config-file").not())
        .stdout(predicate::str::contains("--model").not());
}

#[test]
fn preset_kind_upsert_prefills_urls_and_supports_claude() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["config", "upsert", "ds", "--kind", "deepseek"])
        .assert()
        .success();
    alc(&temp)
        .env("DEEPSEEK_API_KEY", "k")
        .args(["--provider", "ds", "--dry-run", "claude"])
        .assert()
        .success()
        // The endpoint reaches Claude Code through the settings document now,
        // so the dry run names it there rather than in the environment.
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_BASE_URL\":\"https://api.deepseek.com/anthropic\"",
        ));
}

/// The nine presets added after the first fourteen: the shortcut flag finds
/// the profile, Claude Code starts on the vendor's Anthropic address where
/// the vendor documents one and on alc's bridge where it does not, and the
/// key is not printed.
#[test]
fn a_profile_turned_into_another_kind_leaves_its_old_key_behind() {
    let temp = tempfile::tempdir().unwrap();
    let save_key = |name: &str| {
        alc(&temp)
            .args(["config", "key", name, "--stdin"])
            .write_stdin("stand-in-secret")
            .assert()
            .success();
    };
    // A gateway's profile, with the gateway's key.
    alc(&temp)
        .args(["config", "upsert", "team", "--model", "m"])
        .args(["--base-url", "https://gateway.example/v1"])
        .assert()
        .success();
    save_key("team");
    // Turned into a vendor's preset, it goes to the vendor: not with that key.
    alc(&temp)
        .args(["config", "upsert", "team", "--kind", "together"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "the key saved for 'team' was for gateway.example, so it was removed and will not \
             be sent to api.together.ai",
        ))
        .stderr(predicate::str::contains("stand-in-secret").not());
    alc(&temp)
        .env_remove("TOGETHER_API_KEY")
        .args(["--provider", "team", "--dry-run", "claude"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no API key"));

    // A profile that was at the vendor's address all along keeps its key.
    alc(&temp)
        .args(["config", "upsert", "mine", "--model", "m"])
        .args(["--base-url", "https://api.together.ai/v1"])
        .assert()
        .success();
    save_key("mine");
    alc(&temp)
        .args(["config", "upsert", "mine", "--kind", "together"])
        .assert()
        .success()
        .stderr(predicate::str::contains("was removed").not());
    alc(&temp)
        .env_remove("TOGETHER_API_KEY")
        .args(["--provider", "mine", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_BASE_URL\":\"https://api.together.ai\"",
        ))
        .stdout(predicate::str::contains("stand-in-secret").not());
}

#[test]
fn moving_only_the_main_address_says_where_claude_code_still_goes() {
    let temp = tempfile::tempdir().unwrap();
    // Two addresses the user gave: alc cannot tell whose the second is.
    alc(&temp)
        .args(["config", "upsert", "team", "--model", "m"])
        .args(["--base-url", "https://one.example/v1"])
        .args(["--anthropic-base-url", "https://two.example"])
        .assert()
        .success()
        .stderr(predicate::str::contains("still goes to").not());
    let note = "Claude Code on 'team' still goes to two.example, with this profile's key";
    alc(&temp)
        .args(["config", "upsert", "team"])
        .args(["--base-url", "https://three.example/v1"])
        .assert()
        .success()
        .stderr(predicate::str::contains(note))
        .stderr(predicate::str::contains("--anthropic-base-url ''"));
    // The same address again is not a move.
    alc(&temp)
        .args(["config", "upsert", "team"])
        .args(["--base-url", "https://three.example/v1"])
        .assert()
        .success()
        .stderr(predicate::str::contains("still goes to").not());
    // A preset's second address needs no note: it is left behind.
    alc(&temp)
        .args(["config", "upsert", "alibaba", "--kind", "alibaba"])
        .args([
            "--base-url",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
        ])
        .args([
            "--anthropic-base-url",
            "https://dashscope.aliyuncs.com/apps/anthropic",
        ])
        .assert()
        .success();
    alc(&temp)
        .env("DASHSCOPE_API_KEY", "stand-in-secret")
        .args(["--alibaba", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_BASE_URL\":\"https://dashscope.aliyuncs.com/apps/anthropic\"",
        ));
    alc(&temp)
        .args(["config", "upsert", "alibaba"])
        .args(["--base-url", "https://gateway.example/v1"])
        .assert()
        .success()
        .stderr(predicate::str::contains("still goes to").not());
    alc(&temp)
        .env("DASHSCOPE_API_KEY", "stand-in-secret")
        .args(["--alibaba", "--dry-run", "claude"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_BASE_URL\":\"{alc-bridge-origin}\"",
        ))
        .stdout(predicate::str::contains("aliyuncs.com").not());
}

#[test]
fn a_moved_presets_saved_key_is_not_exported_under_the_vendors_name() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["config", "upsert", "huggingface", "--kind", "huggingface"])
        .assert()
        .success();
    alc(&temp)
        .args(["config", "key", "huggingface", "--stdin"])
        .write_stdin("stand-in-secret")
        .assert()
        .success();
    let dry_run = || {
        let mut command = alc(&temp);
        command
            .env_remove("HF_TOKEN")
            .args(["--huggingface", "--dry-run", "opencode"]);
        command
    };
    // At the vendor's address the key is the vendor's, under its name too.
    dry_run()
        .assert()
        .success()
        .stdout(predicate::str::contains("ALC_PROVIDER_API_KEY=<redacted>"))
        .stdout(predicate::str::contains("HF_TOKEN=<redacted>"));
    // At a gateway it is the gateway's, and `HF_TOKEN` is read by more than
    // this agent.
    alc(&temp)
        .args(["config", "upsert", "huggingface"])
        .args(["--base-url", "https://gateway.example/v1"])
        .assert()
        .success();
    dry_run()
        .assert()
        .success()
        .stdout(predicate::str::contains("ALC_PROVIDER_API_KEY=<redacted>"))
        .stdout(predicate::str::contains("HF_TOKEN").not())
        .stdout(predicate::str::contains("stand-in-secret").not());
}

#[test]
fn the_newer_presets_start_claude_code_on_their_own_address_or_the_bridge() {
    for (kind, key_env, anthropic) in [
        ("mistral", "MISTRAL_API_KEY", None),
        (
            "alibaba",
            "DASHSCOPE_API_KEY",
            Some("https://dashscope-intl.aliyuncs.com/apps/anthropic"),
        ),
        ("cerebras", "CEREBRAS_API_KEY", None),
        (
            "together",
            "TOGETHER_API_KEY",
            Some("https://api.together.ai"),
        ),
        (
            "fireworks",
            "FIREWORKS_API_KEY",
            Some("https://api.fireworks.ai/inference"),
        ),
        (
            "deepinfra",
            "DEEPINFRA_API_KEY",
            Some("https://api.deepinfra.com/anthropic"),
        ),
        ("nvidia", "NVIDIA_API_KEY", None),
        (
            "huggingface",
            "HF_TOKEN",
            Some("https://router.huggingface.co"),
        ),
        (
            "sambanova",
            "SAMBANOVA_API_KEY",
            Some("https://api.sambanova.ai"),
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        // Before the profile exists, the answer says how to add it.
        alc(&temp)
            .env(key_env, "stand-in-secret")
            .args([&format!("--{kind}"), "--dry-run", "claude"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!(
                "alc config upsert {kind} --kind {kind}"
            )));
        alc(&temp)
            .args(["config", "upsert", kind, "--kind", kind])
            .assert()
            .success();
        let address = match anthropic {
            Some(url) => format!("\"ANTHROPIC_BASE_URL\":\"{url}\""),
            None => "\"ANTHROPIC_BASE_URL\":\"{alc-bridge-origin}\"".to_owned(),
        };
        alc(&temp)
            .env(key_env, "stand-in-secret")
            .args([&format!("--{kind}"), "--dry-run", "claude"])
            .assert()
            .success()
            .stdout(predicate::str::contains(address))
            .stdout(predicate::str::contains("stand-in-secret").not());
    }
}

#[test]
fn update_check_reports_an_invalid_ca_bundle_before_connecting() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("ALC_UPDATE_API_URL", "https://updates.invalid/latest")
        .env("ALC_CA_BUNDLE", temp.path().join("missing.pem"))
        .args(["update", "--check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("ALC_CA_BUNDLE"))
        .stderr(predicate::str::contains("missing.pem"));
}

#[test]
fn update_check_does_not_require_a_valid_provider_config() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "this is not valid toml = [",
    )
    .unwrap();
    let release = format!(
        r#"{{"tag_name":"v{}","html_url":"https://example.test/release","assets":[]}}"#,
        env!("CARGO_PKG_VERSION")
    );
    let (url, server) = serve_once(release);

    alc(&temp)
        .env("ALC_UPDATE_API_URL", url)
        .args(["update", "--check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("is up to date"));

    server.join().expect("test HTTP server");
}

#[test]
fn removing_a_provider_only_blocks_on_explicit_defaults() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp).args(["config", "init"]).assert().success();
    // Fresh config: qwen/kimi fall back to 'openai' implicitly — removal must succeed.
    alc(&temp)
        .args(["config", "remove", "openai"])
        .assert()
        .success();
    // An explicit default still blocks removal.
    alc(&temp)
        .args(["config", "set-default", "opencode", "openrouter"])
        .assert()
        .success();
    alc(&temp)
        .args(["config", "remove", "openrouter"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("still the default"));
}

/// A stand-in for every quota endpoint at once.
///
/// One server can answer all of them because each vendor's path is distinct,
/// which is the reason `ALC_USAGE_API_BASE` replaces only the host. Serves
/// until the test process exits.
fn serve_quota() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake quota server");
    let address = listener.local_addr().expect("fake quota address");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let head = read_request(&mut stream);
            let path = head.split_whitespace().nth(1).unwrap_or("");
            let (status, body) = if path.starts_with("/backend-api/wham/usage") {
                (
                    "200 OK",
                    r#"{"plan_type":"plus","rate_limit":{"allowed":true,"limit_reached":false,
                        "primary_window":{"used_percent":63,"limit_window_seconds":18000,"reset_after_seconds":7800},
                        "secondary_window":{"used_percent":12,"limit_window_seconds":604800,"reset_after_seconds":350000}},
                        "credits":{"has_credits":false,"unlimited":false}}"#,
                )
            } else if path.starts_with("/api/oauth/usage") {
                (
                    "200 OK",
                    r#"{"five_hour":{"utilization":19,"resets_at":null},
                        "seven_day":{"utilization":22,"resets_at":null}}"#,
                )
            } else if path.starts_with("/api/v1/key") {
                (
                    "200 OK",
                    r#"{"data":{"label":"laptop","usage":12.4,"limit":50,"limit_remaining":37.6}}"#,
                )
            } else {
                ("404 Not Found", r#"{"error":"not found"}"#)
            };
            respond(stream, status, body);
        }
    });
    format!("http://{address}")
}

/// An `auth.json` shaped like the one `codex login` writes, with an unsigned
/// JWT whose claims are the ones alc reads.
fn codex_home(root: &std::path::Path, email: &str) -> std::path::PathBuf {
    use base64::Engine;
    let encode = |value: &serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
    };
    let header = encode(&serde_json::json!({ "alg": "none", "typ": "JWT" }));
    // Far enough ahead that the token is never expired while the test runs.
    let claims = encode(&serde_json::json!({
        "exp": 4_000_000_000_u64,
        "email": email,
        "chatgpt_account_id": "acct_test",
        "https://api.openai.com/auth": { "chatgpt_plan_type": "plus" }
    }));
    let token = format!("{header}.{claims}.signature");

    let home = root.join(email);
    std::fs::create_dir_all(&home).expect("create codex home");
    std::fs::write(
        home.join("auth.json"),
        serde_json::json!({
            "tokens": {
                "access_token": token,
                "refresh_token": "refresh",
                "id_token": token,
                "account_id": "acct_test"
            }
        })
        .to_string(),
    )
    .expect("write auth.json");
    home
}

fn write_usage_rows(temp: &tempfile::TempDir, rows: &[serde_json::Value]) {
    let text = rows
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(temp.path().join("usage.jsonl"), format!("{text}\n"))
        .expect("write usage ledger");
}

#[test]
fn usage_reports_cache_reads_and_distinguishes_zero_from_unknown() {
    let temp = tempfile::tempdir().expect("temp dir");
    ollama_profile(&temp, "http://127.0.0.1:1");
    write_usage_rows(
        &temp,
        &[
            serde_json::json!({
                "t": "turn", "v": 2, "ts": 100, "agent": "claude",
                "provider": "codex-hit", "kind": "codex", "model": "gpt",
                "input_tokens": 3, "output_tokens": 1, "cached_tokens": 2,
                "total_tokens": 4
            }),
            serde_json::json!({
                "t": "turn", "v": 2, "ts": 101, "agent": "claude",
                "provider": "codex-miss", "kind": "codex", "model": "gpt",
                "input_tokens": 100, "output_tokens": 10, "cached_tokens": 0,
                "total_tokens": 110
            }),
            serde_json::json!({
                "t": "turn", "v": 2, "ts": 102, "agent": "claude",
                "provider": "codex-unknown", "kind": "codex", "model": "gpt",
                "input_tokens": 100, "output_tokens": 10, "total_tokens": 110
            }),
        ],
    );

    let output = alc(&temp)
        .env("ALC_ASCII", "1")
        .args(["usage", "--provider", "ollama"])
        .output()
        .expect("run usage");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 output");
    // The ledger is a boxed table; ALC_ASCII draws its cells between '|'.
    let cells = |line: &str| {
        line.split('|')
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(
        stdout.lines().any(|line| cells(line)
            .windows(3)
            .any(|words| words == ["Input", "Cached", "Cache %"])),
        "{stdout}"
    );
    let row = |provider: &str| {
        cells(
            stdout
                .lines()
                .find(|line| line.contains(provider))
                .unwrap_or_else(|| panic!("no {provider} row in {stdout}")),
        )
    };
    assert_eq!(row("codex-hit")[6], "67%", "{stdout}");
    assert_eq!(
        &row("codex-miss")[4..8],
        &["100", "0", "0%", "10"],
        "{stdout}"
    );
    assert_eq!(
        &row("codex-unknown")[4..8],
        &["100", "-", "-", "10"],
        "{stdout}"
    );
}

#[test]
fn usage_json_exposes_raw_nullable_cache_totals_without_a_derived_share() {
    let temp = tempfile::tempdir().expect("temp dir");
    ollama_profile(&temp, "http://127.0.0.1:1");
    write_usage_rows(
        &temp,
        &[
            serde_json::json!({
                "t": "turn", "v": 2, "ts": 100, "agent": "claude",
                "provider": "known", "kind": "codex", "model": "gpt",
                "input_tokens": 100, "output_tokens": 10, "cached_tokens": 74,
                "total_tokens": 110
            }),
            serde_json::json!({
                "t": "turn", "v": 2, "ts": 101, "agent": "claude",
                "provider": "unknown", "kind": "codex", "model": "gpt",
                "input_tokens": 100, "output_tokens": 10, "total_tokens": 110
            }),
        ],
    );

    let output = alc(&temp)
        .args(["usage", "--provider", "ollama", "--json"])
        .output()
        .expect("run usage json");
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("usage JSON");
    assert_eq!(report["schema_version"], 1);
    let rows = report["ledger"]["rows"].as_array().expect("ledger rows");
    let row = |provider: &str| {
        rows.iter()
            .find(|row| row["provider"] == provider)
            .unwrap_or_else(|| panic!("no {provider} row"))
    };
    assert_eq!(row("known")["cached_tokens"], 74);
    assert!(row("unknown")["cached_tokens"].is_null());
    assert!(row("known").get("cache_percent").is_none());
}

#[test]
fn usage_reports_what_is_left_on_a_codex_login() {
    let temp = tempfile::tempdir().expect("temp dir");
    let home = codex_home(temp.path(), "me@example.com");
    alc(&temp).args(["config", "init"]).assert().success();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "codex",
            "--kind",
            "codex",
            "--codex-home",
            home.to_str().expect("utf-8 path"),
        ])
        .assert()
        .success();

    alc(&temp)
        .env("ALC_USAGE_API_BASE", serve_quota())
        .env("ALC_ASCII", "1")
        .args(["usage", "--provider", "codex"])
        .assert()
        .success()
        .stdout(predicate::str::contains("me@example.com"))
        .stdout(predicate::str::contains("plus"))
        .stdout(predicate::str::contains("5h 37% left"))
        .stdout(predicate::str::contains("week 88% left"));
}

/// The panel the feature exists for: two logins of one kind, each reported
/// against its own directory.
#[test]
fn usage_reports_every_codex_login_when_two_profiles_name_two_homes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let first = codex_home(temp.path(), "me@example.com");
    let second = codex_home(temp.path(), "work@example.com");
    alc(&temp).args(["config", "init"]).assert().success();
    for (name, home) in [("codex", &first), ("codex-work", &second)] {
        alc(&temp)
            .args([
                "config",
                "upsert",
                name,
                "--kind",
                "codex",
                "--codex-home",
                home.to_str().expect("utf-8 path"),
            ])
            .assert()
            .success();
    }

    alc(&temp)
        .env("ALC_USAGE_API_BASE", serve_quota())
        .env("ALC_ASCII", "1")
        .args(["usage", "--provider", "codex"])
        .assert()
        .success()
        .stdout(predicate::str::contains("me@example.com"))
        .stdout(predicate::str::contains("work@example.com"))
        .stdout(predicate::str::contains("codex-work"));
}

/// The parse cache changes nothing in the report: a cold run, a warm run and
/// a `--no-cache` run print the same statistics, and the cache lives in the
/// config directory.
#[test]
fn usage_statistics_are_the_same_with_and_without_the_parse_cache() {
    let temp = tempfile::tempdir().expect("temp dir");
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/usage-native");
    let projects = temp.path().join("claude-history/projects/demo");
    let sessions = temp.path().join("codex-history/sessions/2026");
    std::fs::create_dir_all(&projects).expect("claude dir");
    std::fs::create_dir_all(&sessions).expect("codex dir");
    std::fs::copy(
        fixtures.join("claude/primary.jsonl"),
        projects.join("a.jsonl"),
    )
    .expect("copy");
    std::fs::copy(
        fixtures.join("claude-malformed.jsonl"),
        projects.join("b.jsonl"),
    )
    .expect("copy");
    std::fs::copy(
        fixtures.join("codex-legacy.jsonl"),
        sessions.join("a.jsonl"),
    )
    .expect("copy");
    std::fs::copy(
        fixtures.join("codex-requests.jsonl"),
        sessions.join("b.jsonl"),
    )
    .expect("copy");

    let statistics = |extra: &[&str]| {
        let output = alc(&temp)
            .args(["usage", "--offline", "--json"])
            .args(extra)
            .output()
            .expect("run usage");
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON");
        report["statistics"].clone()
    };
    let cold = statistics(&[]);
    // One file per source, named for the format and this build.
    let caches: Vec<String> = std::fs::read_dir(temp.path().join("cache"))
        .expect("cache dir")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    for source in ["claude", "codex"] {
        let prefix = format!("usage-{source}.v3.");
        assert_eq!(
            caches
                .iter()
                .filter(|name| name.starts_with(&prefix) && name.ends_with(".bin"))
                .count(),
            1,
            "{caches:?}"
        );
    }
    assert!(cold["records"].as_u64().expect("records") > 0, "{cold}");
    assert_eq!(statistics(&[]), cold);
    assert_eq!(statistics(&["--no-cache"]), cold);
    assert_eq!(statistics(&[]), cold);
}

/// Each login's quota is asked for at the same time, not one after another.
///
/// The stand-in holds every request until a second one has arrived (or three
/// seconds pass, well inside the eight-second quota timeout), and records how
/// many it held at once. One login at a time can never have two waiting.
#[test]
fn usage_asks_every_login_at_once() {
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    let temp = tempfile::tempdir().expect("temp dir");
    let first = codex_home(temp.path(), "me@example.com");
    let second = codex_home(temp.path(), "work@example.com");
    alc(&temp).args(["config", "init"]).assert().success();
    for (name, home) in [("codex", &first), ("codex-work", &second)] {
        alc(&temp)
            .args([
                "config",
                "upsert",
                name,
                "--kind",
                "codex",
                "--codex-home",
                home.to_str().expect("utf-8 path"),
            ])
            .assert()
            .success();
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake quota server");
    let address = listener.local_addr().expect("fake quota address");
    // (requests arrived, requests waiting now, most waiting at once)
    let state = Arc::new((Mutex::new((0_usize, 0_usize, 0_usize)), Condvar::new()));
    let server_state = Arc::clone(&state);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let state = Arc::clone(&server_state);
            thread::spawn(move || {
                read_request(&mut stream);
                let (lock, arrived) = &*state;
                let mut counts = lock.lock().expect("server state");
                counts.0 += 1;
                counts.1 += 1;
                counts.2 = counts.2.max(counts.1);
                arrived.notify_all();
                let (mut counts, _) = arrived
                    .wait_timeout_while(counts, Duration::from_secs(3), |counts| counts.0 < 2)
                    .expect("server state");
                counts.1 -= 1;
                drop(counts);
                respond(
                    stream,
                    "200 OK",
                    r#"{"plan_type":"plus","rate_limit":{"allowed":true,"limit_reached":false,
                        "primary_window":{"used_percent":63,"limit_window_seconds":18000,"reset_after_seconds":7800}},
                        "credits":{"has_credits":false,"unlimited":false}}"#,
                );
            });
        }
    });

    alc(&temp)
        .env("ALC_USAGE_API_BASE", format!("http://{address}"))
        .env("ALC_ASCII", "1")
        .args(["usage", "--provider", "codex"])
        .assert()
        .success()
        .stdout(predicate::str::contains("me@example.com"))
        .stdout(predicate::str::contains("work@example.com"));
    let counts = state.0.lock().expect("server state");
    assert_eq!(counts.0, 2, "each login is asked exactly once");
    assert_eq!(counts.2, 2, "both logins were asked at the same time");
}

#[test]
fn usage_reads_a_claude_login_from_the_directory_a_profile_pins() {
    let temp = tempfile::tempdir().expect("temp dir");
    let claude = temp.path().join("claude-work");
    std::fs::create_dir_all(&claude).expect("create claude dir");
    std::fs::write(
        claude.join(".credentials.json"),
        serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "sk-ant-oat01-test",
                "expiresAt": 4_000_000_000_000_u64,
                "subscriptionType": "max"
            }
        })
        .to_string(),
    )
    .expect("write credentials");

    alc(&temp).args(["config", "init"]).assert().success();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "anthropic",
            "--kind",
            "anthropic",
            "--claude-config-dir",
            claude.to_str().expect("utf-8 path"),
        ])
        .assert()
        .success();

    alc(&temp)
        .env("ALC_USAGE_API_BASE", serve_quota())
        .env("ALC_ASCII", "1")
        .args(["usage", "--provider", "anthropic"])
        .assert()
        .success()
        .stdout(predicate::str::contains("max"))
        .stdout(predicate::str::contains("5h 81% left"))
        .stdout(predicate::str::contains("week 78% left"));
}

#[test]
fn usage_names_the_login_that_is_missing_and_exits_nonzero() {
    let temp = tempfile::tempdir().expect("temp dir");
    let empty = temp.path().join("empty-codex");
    std::fs::create_dir_all(&empty).expect("create empty home");
    alc(&temp).args(["config", "init"]).assert().success();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "codex",
            "--kind",
            "codex",
            "--codex-home",
            empty.to_str().expect("utf-8 path"),
        ])
        .assert()
        .success();

    alc(&temp)
        .env("ALC_ASCII", "1")
        .args(["usage", "--provider", "codex"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("codex login"))
        .stdout(predicate::str::contains("needs attention"));
}

/// A machine with no network and no keys still gets an answer, which is what
/// makes the command safe to put in a shell prompt.
#[test]
fn usage_works_offline_for_providers_with_no_quota_api() {
    let temp = tempfile::tempdir().expect("temp dir");
    ollama_profile(&temp, "http://127.0.0.1:1");

    alc(&temp)
        .env("PATH", "")
        .env("ALC_ASCII", "1")
        .args(["usage", "--provider", "ollama"])
        .assert()
        .success()
        .stdout(predicate::str::contains("no quota API"));
}

#[test]
fn usage_prints_machine_readable_json_that_carries_no_token() {
    let temp = tempfile::tempdir().expect("temp dir");
    let home = codex_home(temp.path(), "me@example.com");
    alc(&temp).args(["config", "init"]).assert().success();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "codex",
            "--kind",
            "codex",
            "--codex-home",
            home.to_str().expect("utf-8 path"),
        ])
        .assert()
        .success();

    let output = alc(&temp)
        .env("ALC_USAGE_API_BASE", serve_quota())
        .args(["usage", "--provider", "codex", "--json"])
        .assert()
        .success();
    let stdout = String::from_utf8(output.get_output().stdout.clone()).expect("utf-8 stdout");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON report");

    assert_eq!(report["accounts"][0]["state"], "ok");
    assert_eq!(report["accounts"][0]["plan"], "plus");
    assert_eq!(report["accounts"][0]["windows"][0]["used_percent"], 63.0);
    let auth = std::fs::read_to_string(home.join("auth.json")).expect("read auth.json");
    let token: serde_json::Value = serde_json::from_str(&auth).expect("auth json");
    let token = token["tokens"]["access_token"].as_str().expect("token");
    assert!(
        !stdout.contains(token),
        "the report must never carry an access token"
    );
}

#[test]
fn a_relative_account_directory_is_refused_and_so_is_one_on_the_wrong_kind() {
    let temp = tempfile::tempdir().expect("temp dir");
    alc(&temp).args(["config", "init"]).assert().success();

    alc(&temp)
        .args([
            "config",
            "upsert",
            "codex",
            "--kind",
            "codex",
            "--codex-home",
            "relative/codex",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must be an absolute path"));

    alc(&temp)
        .args([
            "config",
            "upsert",
            "ollama",
            "--kind",
            "ollama",
            "--codex-home",
            "/work/codex",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not a codex profile"));
}

/// A dry run resolves everything and starts nothing, so it must leave no trace
/// in the ledger either.
#[test]
fn a_dry_run_records_no_launch() {
    let temp = tempfile::tempdir().expect("temp dir");
    ollama_profile(&temp, "http://127.0.0.1:1");

    alc(&temp)
        .args(["--provider", "ollama", "--dry-run", "claude"])
        .assert()
        .success();

    assert!(
        !temp.path().join("usage.jsonl").exists(),
        "a dry run must not write a ledger row"
    );
}

/// Stops a bridge a test started, however the test ends: a detached process
/// outliving its test would hold the temporary directory open on Windows and
/// linger on every platform. What `bridge stop` does not end - a bridge that
/// never answered, its children - is killed (`reap`).
struct StopTheBridge<'a>(&'a tempfile::TempDir);

impl Drop for StopTheBridge<'_> {
    fn drop(&mut self) {
        let _ = alc(self.0).args(["bridge", "stop"]).output();
        // Dropping it is what reaps.
        drop(reap::Reaper::new(self.0.path()));
    }
}

fn write_route(temp: &tempfile::TempDir, auth_file: &std::path::Path) -> &'static str {
    let routes = temp.path().join("run").join("bridge").join("routes");
    std::fs::create_dir_all(&routes).unwrap();
    let route = serde_json::json!({
        "id": "codex-0123456789ab",
        "profile": "codex",
        "auth_file": auth_file,
        "tiers": {"strongest": "gpt-6-astra", "default": "gpt-5.6-terra", "cheapest": "gpt-5.6-luna"}
    });
    std::fs::write(routes.join("codex-0123456789ab.json"), route.to_string()).unwrap();
    "codex-0123456789ab"
}

fn http(port: &str, request: &str) -> String {
    let mut stream = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    // The one place in this file that talks to a real detached bridge, and
    // the only read without a deadline of its own. A bridge that stopped
    // honouring `Connection: close` would hang the suite here rather than
    // fail it, and a hang reports nothing about where it stopped.
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response
}

#[test]
fn the_bridge_starts_on_demand_answers_only_its_token_and_stops() {
    let temp = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    std::fs::write(codex.path().join("auth.json"), "{}").unwrap();
    alc(&temp)
        .args(["bridge", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not running"));

    let route = write_route(&temp, &codex.path().join("auth.json"));
    let _stop = StopTheBridge(&temp);
    let output = alc(&temp)
        .args(["claude-credential", route])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        printed.lines().count(),
        1,
        "the credential and nothing else: {printed:?}"
    );
    let token = std::fs::read_to_string(temp.path().join("run").join("bridge.token")).unwrap();
    assert_eq!(printed.trim(), token.trim());

    alc(&temp)
        .args(["bridge", "status"])
        .assert()
        .success()
        // "not running" contains "running": assert the running row itself.
        .stdout(predicate::str::contains("running · pid"))
        .stdout(predicate::str::contains("routes"));

    let port = std::fs::read_to_string(temp.path().join("run").join("bridge.port")).unwrap();
    let health = http(
        port.trim(),
        "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    let refused = http(
        port.trim(),
        "POST /r/codex-0123456789ab/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    );
    assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");

    alc(&temp)
        .args(["bridge", "stop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Stopped the bridge"));
    alc(&temp)
        .args(["bridge", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not running"));
}

/// The bridge is started by Claude Code's `apiKeyHelper`, whose output Claude
/// Code reads to its end: a bridge holding any copy of that pipe would hang
/// the session that started it (see the hub's twin of this test).
#[cfg(unix)]
#[test]
fn a_detached_bridge_holds_nothing_its_starter_was_handed() {
    let temp = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    std::fs::write(codex.path().join("auth.json"), "{}").unwrap();
    let route = write_route(&temp, &codex.path().join("auth.json"));
    let _stop = StopTheBridge(&temp);

    let printed = run_with_a_spare_descriptor(&temp, &["claude-credential", route]);
    let printed = printed.expect(
        "`alc claude-credential` exited, but the pipe handed to it as descriptor 9 is still \
         held open",
    );
    let token = std::fs::read_to_string(temp.path().join("run").join("bridge.token")).unwrap();
    assert_eq!(printed.trim(), token.trim());
    // The pipe ended with the bridge still running, not because it went away.
    alc(&temp)
        .args(["bridge", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("running · pid"));
}

/// A route file left over from an earlier session is not a route being
/// served; the count is still worth printing, but not as `routes   1` next
/// to `bridge   not running`, which reads as one route the (absent) bridge
/// is handling.
#[test]
fn the_routes_row_says_a_stopped_bridge_is_serving_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    std::fs::write(codex.path().join("auth.json"), "{}").unwrap();
    write_route(&temp, &codex.path().join("auth.json"));

    alc(&temp)
        .args(["bridge"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not running"))
        .stdout(predicate::str::contains(
            "1 · on disk; nothing is being served",
        ));
}

#[test]
fn claude_credential_session_reads_only_the_launch_token() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("ANTHROPIC_AUTH_TOKEN", "ambient-bearer")
        .env("ANTHROPIC_API_KEY", "ambient-key")
        .env("ALC_CLAUDE_BRIDGE_TOKEN", "test-session-token")
        .args(["claude-credential", "session"])
        .assert()
        .success()
        .stdout("test-session-token\n")
        .stderr("");
    alc(&temp)
        .env("ANTHROPIC_AUTH_TOKEN", "ambient-bearer")
        .env_remove("ALC_CLAUDE_BRIDGE_TOKEN")
        .args(["claude-credential", "session"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains(
            "session bridge credential is missing",
        ));
}

#[test]
fn claude_credential_prints_a_saved_key_and_nothing_else() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["config", "key", "openrouter", "--stdin"])
        .write_stdin("sk-or-test-never-print")
        .assert()
        .success();
    alc(&temp)
        .env_remove("OPENROUTER_API_KEY")
        .args(["claude-credential", "profile:openrouter"])
        .assert()
        .success()
        .stdout("sk-or-test-never-print\n");
}

#[test]
fn claude_credential_without_a_key_fails_on_stderr_and_says_how_to_save_one() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env_remove("OPENROUTER_API_KEY")
        .args(["claude-credential", "profile:openrouter"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("alc config key openrouter"));
    alc(&temp)
        .args(["claude-credential", "codex-000000000000"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("no route"));
    alc(&temp)
        .args(["claude-credential", "../../etc/passwd"])
        .assert()
        .failure()
        .stdout("");
}

/// Claude Code reads the helper's whole stdout as the credential, so a key
/// exported with a trailing newline must still print as one line.
#[test]
fn claude_credential_prints_one_line_even_for_a_key_with_a_trailing_newline() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "sk-or-test-key\n")
        .args(["claude-credential", "profile:openrouter"])
        .assert()
        .success()
        .stdout("sk-or-test-key\n");
}

/// Trimming the ends is not the whole contract. A key with a line break
/// inside it prints two lines however hard the ends are trimmed, and Claude
/// Code reads the helper's whole stdout as one credential - so the second
/// line would arrive as part of the secret or be lost with it. There is no
/// right thing to print, so alc prints nothing and says where it read it.
#[test]
fn claude_credential_refuses_a_key_with_a_line_break_inside_it() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("OPENROUTER_API_KEY", "sk-or-first\nsk-or-second")
        .args(["claude-credential", "profile:openrouter"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("line break"))
        .stderr(predicate::str::contains("openrouter"))
        .stderr(predicate::str::contains("OPENROUTER_API_KEY"))
        // Never the value: a helper's stderr goes to Claude Code's log.
        .stderr(predicate::str::contains("sk-or-first").not());
}

/// The sentence a background session shows when `codex login` has expired or
/// never happened is fixed by the spec, and nothing else asserts it.
#[test]
fn claude_credential_names_the_missing_codex_login_without_starting_a_bridge() {
    let temp = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let missing = codex.path().join("auth.json");
    let route = write_route(&temp, &missing);
    alc(&temp)
        .args(["claude-credential", route])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains(
            "Codex credentials were not found at",
        ))
        .stderr(predicate::str::contains("codex login"));
    assert!(
        !temp.path().join("run").join("bridge.port").exists(),
        "a refusal must not leave a bridge behind"
    );
}

/// A stand-in `claude` that writes each argument on its own line to
/// `ALC_FAKE_ARGS` and its environment to `ALC_FAKE_ENV`, then exits 0.
fn fake_claude(dir: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join("claude.cmd");
        std::fs::write(
            &path,
            "@echo off\r\nsetlocal\r\n:next\r\nif \"%~1\"==\"\" goto done\r\n>>\"%ALC_FAKE_ARGS%\" echo(%~1\r\nshift\r\ngoto next\r\n:done\r\n>\"%ALC_FAKE_ENV%\" set\r\nexit /b 0\r\n",
        )
        .unwrap();
        path
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("claude");
        std::fs::write(
            &path,
            "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\" >> \"$ALC_FAKE_ARGS\"; done\nenv > \"$ALC_FAKE_ENV\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

#[cfg(unix)]
#[test]
fn corporate_network_settings_reach_a_local_agent_and_doctor_hides_proxy_credentials() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    ollama_profile(&temp, "http://localhost:9");
    let env_file = work.path().join("env.txt");
    alc(&temp)
        .env("ALC_QWEN_BIN", fake_claude(work.path()))
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", &env_file)
        .env("NO_PROXY", ".company,localhost")
        .env("no_proxy", "vpn,.company")
        .env("HTTP_PROXY", "http://proxy.example:8080")
        .env("SSL_CERT_FILE", "for-the-agent.pem")
        .env("NODE_EXTRA_CA_CERTS", "for-node.pem")
        .env("REQUESTS_CA_BUNDLE", "for-python.pem")
        .args(["--ollama", "--no-share", "qwen"])
        .assert()
        .success();
    let env = std::fs::read_to_string(env_file).unwrap();
    for line in [
        "NO_PROXY=.company,localhost,vpn,127.0.0.1,::1",
        "no_proxy=.company,localhost,vpn,127.0.0.1,::1",
        "HTTP_PROXY=http://proxy.example:8080",
        "SSL_CERT_FILE=for-the-agent.pem",
        "NODE_EXTRA_CA_CERTS=for-node.pem",
        "REQUESTS_CA_BUNDLE=for-python.pem",
    ] {
        assert!(env.lines().any(|entry| entry == line), "{line}");
    }
    alc(&temp)
        .env("ALC_CA_BUNDLE", work.path().join("missing.pem"))
        .env(
            "HTTPS_PROXY",
            "http://never-show:proxy-secret@proxy.example:8080",
        )
        .env_remove("REQUEST_METHOD")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .args(["doctor", "--plain"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("ALC_CA_BUNDLE"))
        .stdout(predicate::str::contains("missing.pem"))
        .stdout(predicate::str::contains("HTTPS_PROXY"))
        .stdout(predicate::str::contains("proxy.example:8080"))
        .stdout(predicate::str::contains("never-show").not())
        .stdout(predicate::str::contains("proxy-secret").not())
        .stdout(predicate::str::contains("exempt"));
}

fn self_signed_test_ca_pem() -> String {
    use base64::Engine;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn sequence(body: &[u8]) -> Vec<u8> {
        let len = u8::try_from(body.len()).unwrap();
        assert!(len >= 128);
        [&[0x30, 0x81, len][..], body].concat()
    }

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let algorithm = b"\x30\x05\x06\x03\x2b\x65\x70";
    let name = b"\x30\x0f\x31\x0d\x30\x0b\x06\x03\x55\x04\x03\x0c\x04";
    let ca_ext =
        b"\xa3\x13\x30\x11\x30\x0f\x06\x03\x55\x1d\x13\x01\x01\xff\x04\x05\x30\x03\x01\x01\xff";
    let fields: &[&[u8]] = &[
        b"\xa0\x03\x02\x01\x02\x02\x01\x01",
        algorithm,
        name,
        b"root",
        b"\x30\x1e\x17\x0d200101000000Z\x17\x0d491231235959Z",
        name,
        b"root",
        b"\x30\x2a",
        algorithm,
        b"\x03\x21\x00",
        key.public_key().as_ref(),
        ca_ext,
    ];
    let tbs = sequence(&fields.concat());
    let signature = key.sign(&tbs);
    let der = sequence(
        &[
            tbs.as_slice(),
            algorithm,
            b"\x03\x41\x00",
            signature.as_ref(),
        ]
        .concat(),
    );
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    format!("-----BEGIN CERTIFICATE-----\n{encoded}\n-----END CERTIFICATE-----\n")
}

#[test]
fn doctor_reports_system_store_from_ssl_cert_file() {
    let temp = tempfile::tempdir().unwrap();
    let pem_path = temp.path().join("test-ca.pem");
    std::fs::write(&pem_path, self_signed_test_ca_pem()).unwrap();

    let output = alc(&temp)
        .env("ALC_SYSTEM_CA", "1")
        .env("SSL_CERT_FILE", &pem_path)
        .env_remove("SSL_CERT_DIR")
        .env_remove("ALC_CA_BUNDLE")
        .args(["doctor", "--plain"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let network = doctor_section(&text, "Network");
    let row = network
        .lines()
        .find(|line| line.contains("System store"))
        .unwrap_or_else(|| panic!("no System store row in:\n{network}"));
    assert!(
        row.contains("1 certificate added") && row.contains("SSL_CERT_FILE"),
        "{row}"
    );
}

#[test]
fn doctor_fails_on_invalid_alc_system_ca_value() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .env("ALC_SYSTEM_CA", "enable")
        .env_remove("ALC_CA_BUNDLE")
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR")
        .args(["doctor", "--plain"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("System store"))
        .stdout(predicate::str::contains("ALC_SYSTEM_CA"));
}

/// Reads exactly the model calls the test expects and exits. Accept and body
/// deadlines make a missing/duplicated dispatched request a failure, not a hang.
fn serve_metrics_messages(calls: usize) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for index in 0..calls {
            let deadline = std::time::Instant::now() + COMMAND_TIMEOUT;
            let (mut stream, request) = loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                            .unwrap();
                        let request = read_request(&mut stream);
                        if !request.is_empty() {
                            break (stream, request);
                        }
                        assert!(
                            std::time::Instant::now() < deadline,
                            "metrics request {index} did not arrive"
                        );
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(error) => panic!("metrics request {index} did not arrive: {error}"),
                }
            };
            requests.push(request);
            let start = format!(
                "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_metrics_{index}\",\"model\":\"test-model\",\"usage\":{{\"input_tokens\":10,\"cache_read_input_tokens\":2,\"cache_creation_input_tokens\":0,\"output_tokens\":0}}}}}}\n\n"
            );
            let content = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n";
            let terminal = "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
            let length = start.len() + content.len() + terminal.len();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {length}\r\nX-Test-Metrics: kept\r\nConnection: close\r\n\r\n{start}").unwrap();
            stream.flush().unwrap();
            thread::sleep(std::time::Duration::from_millis(20));
            stream.write_all(content.as_bytes()).unwrap();
            stream.flush().unwrap();
            thread::sleep(std::time::Duration::from_millis(20));
            stream.write_all(terminal.as_bytes()).unwrap();
            stream.flush().unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        requests
    });
    (format!("http://{address}/prefix"), handle)
}

fn metrics_profile(temp: &tempfile::TempDir, base: &str) {
    alc(temp)
        .args([
            "config",
            "upsert",
            "metrics-test",
            "--kind",
            "custom",
            "--model",
            "test-model",
            "--auth",
            "bearer",
            "--protocol",
            "anthropic-messages",
            "--base-url",
            base,
            "--anthropic-base-url",
            base,
        ])
        .assert()
        .success();
    alc(temp)
        .args(["config", "key", "metrics-test", "--stdin"])
        .write_stdin("metrics-fake-key")
        .assert()
        .success();
    std::fs::write(
        temp.path().join("pricing.toml"),
        r#"version = 1
currency = "USD"
units = "USD-per-million-tokens"
[[models]]
provider = "custom"
model = "test-model"
input = "1"
output = "2"
cache_read = "0.5"
cache_write = "1.25"
"#,
    )
    .unwrap();
}

fn native_metrics_request(base: &str) -> String {
    native_metrics_request_with_key(base, "metrics-fake-key")
}

fn native_metrics_request_with_key(base: &str, key: &str) -> String {
    native_metrics_request_with_auth(base, &format!("Authorization: Bearer {key}"))
}

fn native_metrics_request_with_auth(base: &str, auth: &str) -> String {
    let url = reqwest::Url::parse(base).unwrap();
    let body = r#"{"model":"test-model","stream":true,"messages":[{"role":"user","content":"private-test-prompt"}]}"#;
    http(
        &url.port().unwrap().to_string(),
        &format!(
            "POST {}/v1/messages?beta=test HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{auth}\r\nAnthropic-Version: 2023-06-01\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            url.path().trim_end_matches('/'),
            url.port().unwrap(),
            body.len()
        ),
    )
}

#[test]
fn metrics_claude_survives_launcher_exit_and_helper_restarts_without_persisting_keys() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (upstream, server) = serve_metrics_messages(2);
    metrics_profile(&temp, &upstream);
    let fake = fake_claude(work.path());
    let _stop = StopTheBridge(&temp);
    alc(&temp)
        .env_remove("no_proxy")
        .env("NO_PROXY", "corp")
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .args([
            "--metrics",
            "--provider",
            "metrics-test",
            "--no-share",
            "claude",
        ])
        .assert()
        .success();
    let (_, env, settings) = what_claude_got(work.path());
    for name in ["NO_PROXY", "no_proxy"] {
        assert_eq!(settings["env"][name], "corp,127.0.0.1,localhost,::1");
    }
    let base = settings["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap();
    assert!(base.contains("/f/forward-"), "{base}");
    assert!(!env.contains("metrics-fake-key"));
    let route = base.rsplit('/').next().unwrap();
    let route_text = std::fs::read_to_string(
        temp.path()
            .join("run/bridge/forward")
            .join(format!("{route}.json")),
    )
    .unwrap();
    assert!(!route_text.contains("metrics-fake-key") && !route_text.contains("key_digests"));
    assert!(!settings.to_string().contains("metrics-fake-key"));
    let output = alc(&temp)
        .args(["claude-credential", route])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let sealed = String::from_utf8(output).unwrap();
    let sealed = sealed.trim().to_owned();
    assert!(sealed.starts_with("alc-observer-v1.") && !sealed.contains("metrics-fake-key"));
    assert!(native_metrics_request(base).starts_with("HTTP/1.1 401"));
    let response = native_metrics_request_with_key(base, &sealed);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response
            .to_ascii_lowercase()
            .contains("x-test-metrics: kept")
    );
    alc(&temp).args(["bridge", "stop"]).assert().success();
    let output = alc(&temp)
        .args(["claude-credential", route])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let fresh = String::from_utf8(output).unwrap();
    let fresh = fresh.trim();
    assert_ne!(fresh, sealed);
    assert!(native_metrics_request_with_key(base, &sealed).starts_with("HTTP/1.1 401"));
    let response = native_metrics_request_with_auth(
        base,
        &format!("x-api-key: {fresh}\r\nAuthorization: Bearer "),
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    for (index, request) in requests.into_iter().enumerate() {
        assert!(
            request.starts_with("POST /prefix/v1/messages?beta=test "),
            "{request}"
        );
        if index == 0 {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer metrics-fake-key")
            );
        } else {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("x-api-key: metrics-fake-key")
            );
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
        }
        assert!(!request.contains("alc-observer-v1."));
        assert!(request.contains("private-test-prompt"));
    }
    let report = alc(&temp).args(["tps", "--json"]).output().unwrap();
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(report["rows"].as_array().unwrap().len(), 2);
    assert_eq!(report["summary"]["ttft_samples"], 2);
    assert_eq!(report["summary"]["stream_tps_samples"], 2);
    let report = alc(&temp)
        .args(["usage", "--offline", "--source", "alc", "--json"])
        .output()
        .unwrap();
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(report["statistics"]["total_usd"], "0.000038");
    let ledger = std::fs::read_to_string(temp.path().join("usage.jsonl")).unwrap();
    assert!(
        !ledger.contains("metrics-fake-key")
            && !ledger.contains("private-test-prompt")
            && !ledger.contains("hello")
    );

    alc(&temp)
        .args([
            "config",
            "upsert",
            "metrics-test",
            "--anthropic-base-url",
            "https://different.test",
        ])
        .assert()
        .success();
    alc(&temp)
        .args(["claude-credential", route])
        .assert()
        .failure()
        .stderr(predicate::str::contains("changed its endpoint"));
}

#[test]
fn metrics_claude_migrates_an_occupied_port_without_disclosing_native_or_control_keys() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (upstream, server) = serve_metrics_messages(1);
    metrics_profile(&temp, &upstream);
    let fake = fake_claude(work.path());
    let _stop = StopTheBridge(&temp);
    alc(&temp)
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .args([
            "--metrics",
            "--provider",
            "metrics-test",
            "--no-share",
            "claude",
        ])
        .assert()
        .success();
    let (_, _, settings) = what_claude_got(work.path());
    let old_base = settings["env"]["ANTHROPIC_BASE_URL"]
        .as_str()
        .unwrap()
        .to_owned();
    let old_url = reqwest::Url::parse(&old_base).unwrap();
    let route = old_base.rsplit('/').next().unwrap();
    let control = std::fs::read_to_string(temp.path().join("run/bridge.token")).unwrap();
    alc(&temp).args(["bridge", "stop"]).assert().success();
    let listener = TcpListener::bind(("127.0.0.1", old_url.port().unwrap())).unwrap();
    listener.set_nonblocking(true).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&done);
    let impostor = thread::spawn(move || {
        let deadline = std::time::Instant::now() + COMMAND_TIMEOUT;
        let mut requests = Vec::new();
        while !signal.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(std::time::Duration::from_millis(10));
                continue;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(1)))
                .unwrap();
            let request = read_request(&mut stream);
            if !request.is_empty() {
                requests.push(request);
                respond(
                    stream,
                    "200 OK",
                    r#"{"instance":"impostor","alc":"1.13.0","pid":1,"port":24817,"capabilities":["forward-observer-v2"],"proof":"invalid"}"#,
                );
            }
        }
        requests
    });
    let output = alc(&temp)
        .args(["claude-credential", route])
        .output()
        .unwrap();
    done.store(true, Ordering::SeqCst);
    let captured = impostor.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sealed = String::from_utf8(output.stdout).unwrap();
    let sealed = sealed.trim();
    assert!(!sealed.contains("metrics-fake-key"));
    assert!(!captured.is_empty());
    for request in captured {
        assert!(
            request.starts_with("GET /alc/observer-hello ")
                || request.starts_with("GET /alc/hello "),
            "{request}"
        );
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        assert!(!request.contains("metrics-fake-key") && !request.contains(&control));
    }
    let (_, _, settings) = what_claude_got(work.path());
    let new_base = settings["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap();
    assert_ne!(new_base, old_base);
    let response = native_metrics_request_with_key(new_base, sealed);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer metrics-fake-key")
    );
    assert!(!requests[0].contains("alc-observer-v1."));
}

#[test]
fn metrics_claude_refuses_exported_native_auth_that_bypasses_its_sealed_helper() {
    let temp = tempfile::tempdir().unwrap();
    metrics_profile(&temp, "https://example.test");
    alc(&temp)
        .args([
            "config",
            "upsert",
            "metrics-test",
            "--api-key-env",
            "ANTHROPIC_API_KEY",
        ])
        .assert()
        .success();
    alc(&temp)
        .env("ANTHROPIC_API_KEY", "fake-exported-key-never-echo")
        .args([
            "--metrics",
            "--provider",
            "metrics-test",
            "--no-share",
            "--dry-run",
            "claude",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("sealed apiKeyHelper"))
        .stderr(predicate::str::contains("fake-exported-key-never-echo").not());
    assert!(!temp.path().join("run").exists());
    assert!(!temp.path().join("usage.jsonl").exists());
}

#[test]
fn metrics_dry_run_with_saved_defaults_never_writes_configuration() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp).args(["config", "init"]).assert().success();
    let before = std::fs::read(temp.path().join("config.toml")).unwrap();
    alc(&temp)
        .args([
            "--codex",
            "--metrics",
            "--dry-run",
            "claude",
            "--model",
            "gpt-6-astra",
            "--effort",
            "high",
            "--save",
        ])
        .assert()
        .success();
    assert_eq!(
        std::fs::read(temp.path().join("config.toml")).unwrap(),
        before
    );
    assert!(!temp.path().join("usage.jsonl").exists());
    assert!(!temp.path().join("run").exists());
}

#[test]
fn metrics_dry_run_is_read_only_and_unsupported_direct_transport_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    metrics_profile(&temp, "https://example.test");
    alc(&temp)
        .args([
            "--metrics",
            "--provider",
            "metrics-test",
            "--no-share",
            "--dry-run",
            "claude",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(r#""NO_PROXY":"<redacted>""#))
        .stdout(predicate::str::contains(r#""no_proxy":"<redacted>""#))
        .stdout(predicate::str::contains("metrics: would observe"));
    assert!(!temp.path().join("usage.jsonl").exists());
    assert!(!temp.path().join("run").exists());
    assert!(!temp.path().join("claude").exists());
    alc(&temp)
        .args([
            "--metrics",
            "--provider",
            "metrics-test",
            "--no-share",
            "--dry-run",
            "pi",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("persistent shared models.json"));
    assert!(!temp.path().join("run").exists());
}

#[cfg(unix)]
#[test]
fn metrics_qwen_observes_only_opt_in_and_keeps_ephemeral_endpoint_alive_for_child() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (upstream, server) = serve_metrics_messages(1);
    metrics_profile(&temp, &upstream);
    let fake = work.path().join("qwen");
    std::fs::write(&fake, "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\" >> \"$ALC_FAKE_ARGS\"; done\nenv > \"$ALC_FAKE_ENV\"\nn=0\nwhile [ ! -f \"$ALC_FAKE_DONE\" ]; do n=$((n+1)); [ \"$n\" -lt 400 ] || exit 2; sleep 0.05; done\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let done = work.path().join("done");
    struct EndChild(std::path::PathBuf);
    impl Drop for EndChild {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "done");
        }
    }
    let _end_child = EndChild(done.clone());
    let env_file = work.path().join("env.txt");
    let args_file = work.path().join("args.txt");
    let mut command = alc(&temp);
    command
        .env("ALC_QWEN_BIN", &fake)
        .env("ALC_FAKE_ENV", &env_file)
        .env("ALC_FAKE_ARGS", &args_file)
        .env("ALC_FAKE_DONE", &done)
        .args([
            "--metrics",
            "--provider",
            "metrics-test",
            "--no-share",
            "qwen",
            "--model",
            "test-model",
        ]);
    let child = thread::spawn(move || command.output().unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let base = loop {
        if let Ok(env) = std::fs::read_to_string(&env_file)
            && let Some(base) = env
                .lines()
                .find_map(|line| line.strip_prefix("ANTHROPIC_BASE_URL="))
        {
            break base.to_owned();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fake Qwen never received the endpoint"
        );
        thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(base.starts_with("http://127.0.0.1:") && !base.contains("/f/"));
    let response = native_metrics_request(&base);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    std::fs::write(&done, "done").unwrap();
    let output = child.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let upstream_requests = server.join().unwrap();
    assert_eq!(upstream_requests.len(), 1);
    let port = reqwest::Url::parse(&base).unwrap().port().unwrap();
    assert!(
        std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_err(),
        "ephemeral observer stayed open after child exit"
    );
    assert!(!temp.path().join("run/bridge.port").exists());
    let tps = alc(&temp).args(["tps", "--json"]).output().unwrap();
    assert!(tps.status.success());
    let tps: serde_json::Value = serde_json::from_slice(&tps.stdout).unwrap();
    assert_eq!(tps["summary"]["ttft_samples"], 1);
    assert_eq!(tps["rows"][0]["agent"], "qwen");

    alc(&temp)
        .args([
            "--provider",
            "metrics-test",
            "--no-share",
            "--dry-run",
            "qwen",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(&upstream))
        .stdout(predicate::str::contains("metrics: would").not());
}

/// The arguments and environment the fake received, and the settings file it
/// was handed, parsed.
fn what_claude_got(work: &std::path::Path) -> (Vec<String>, String, serde_json::Value) {
    let args: Vec<String> = std::fs::read_to_string(work.join("args.txt"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let env = std::fs::read_to_string(work.join("env.txt")).unwrap();
    let at = args
        .iter()
        .position(|arg| arg == "--settings")
        .expect("--settings was passed");
    let settings = serde_json::from_str(&std::fs::read_to_string(&args[at + 1]).unwrap()).unwrap();
    (args, env, settings)
}

#[test]
fn claude_supervisor_keeps_the_local_exclusions_without_the_proxy_password() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    ollama_profile(&temp, "http://127.0.0.1:9");
    let launch = |dry_run: bool| {
        let mut command = alc(&temp);
        command
            .env("ALC_CLAUDE_BIN", fake_claude(work.path()))
            .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
            .env("ALC_FAKE_ENV", work.path().join("env.txt"))
            .env("HTTP_PROXY", "http://user:proxy-secret@proxy.example:8080")
            .env_remove("no_proxy")
            .env("NO_PROXY", "corp,localhost");
        if dry_run {
            command.arg("--dry-run");
        }
        command.args([
            "--ollama",
            "--no-share",
            "claude",
            "--settings",
            r#"{"env":{"NO_PROXY":"vpn,corp","no_proxy":"test,VPN"}}"#,
        ]);
        command.assert().success()
    };
    let preview = launch(true)
        .stdout(predicate::str::contains("corp,localhost").not())
        .stdout(predicate::str::contains("proxy-secret").not());
    launch(false);
    let (args, env, settings) = what_claude_got(work.path());
    let filename = std::path::Path::new(&args[1])
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    preview.stdout(predicate::str::contains(filename));
    let hosts = "corp,localhost,vpn,test,127.0.0.1,::1";
    for name in ["NO_PROXY", "no_proxy"] {
        assert_eq!(settings["env"][name], hosts);
        let expected = format!("{name}={hosts}");
        assert!(env.lines().any(
            |line| line == expected || (cfg!(windows) && line.eq_ignore_ascii_case(&expected))
        ));
    }
    assert!(!settings.to_string().contains("proxy-secret"));
    assert!(settings["env"].get("HTTP_PROXY").is_none());
}

#[test]
fn a_keyed_claude_launch_hands_claude_a_settings_file_and_no_key() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let fake = fake_claude(work.path());
    alc(&temp)
        .args(["config", "key", "openrouter", "--stdin"])
        .write_stdin("sk-or-never-print-this")
        .assert()
        .success();
    alc(&temp)
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .env_remove("OPENROUTER_API_KEY")
        .args(["--openrouter", "--no-share", "claude", "agents"])
        .assert()
        .success();

    let (args, env, settings) = what_claude_got(work.path());
    assert_eq!(args[0], "agents");
    assert_eq!(args[1], "--settings", "{args:?}");
    assert_eq!(
        settings["env"]["ANTHROPIC_BASE_URL"],
        "https://openrouter.ai/api"
    );
    assert_eq!(settings["env"]["ANTHROPIC_AUTH_TOKEN"], "");
    assert!(settings["env"].get("NO_PROXY").is_none());
    assert!(settings["env"].get("no_proxy").is_none());
    let helper = settings["apiKeyHelper"].as_str().unwrap();
    assert!(
        helper.contains("claude-credential") && helper.contains("profile:openrouter"),
        "{helper}"
    );
    assert!(
        !env.contains("sk-or-never-print-this"),
        "the key is not in Claude Code's environment"
    );
    assert!(
        !std::fs::read_to_string(&args[2])
            .unwrap()
            .contains("sk-or-never-print-this"),
        "nor in its settings"
    );
}

#[test]
fn a_codex_claude_launch_runs_on_the_background_bridge_and_leaves_it_running() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    std::fs::write(codex.path().join("auth.json"), "{}").unwrap();
    // A fresh catalog, so the launch asks no network for one.
    std::fs::write(
        temp.path().join("codex-models.json"),
        r#"{"schema_version": 1, "refreshed_at": 4102444800, "source": "test", "models": [
            {"id": "gpt-6-astra", "name": "GPT-6-Astra", "description": "a", "context_window": 272000, "default_effort": "medium", "supported_efforts": ["low","medium","high","xhigh","max"]},
            {"id": "gpt-5.6-terra", "name": "GPT-5.6-Terra", "description": "b", "context_window": 272000, "default_effort": "medium", "supported_efforts": ["low","medium","high","xhigh","max"]},
            {"id": "gpt-5.6-luna", "name": "GPT-5.6-Luna", "description": "c", "context_window": 272000, "default_effort": "medium", "supported_efforts": ["low","medium","high","xhigh","max"]}
        ]}"#,
    )
    .unwrap();
    let fake = fake_claude(work.path());
    let _stop = StopTheBridge(&temp);
    alc(&temp)
        .env_remove("no_proxy")
        .env("NO_PROXY", "corp")
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .env("CODEX_HOME", codex.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .env_remove("ANTHROPIC_BASE_URL")
        .args([
            "--codex",
            "--no-share",
            "claude",
            "--bg",
            "fix the flaky test",
        ])
        .assert()
        .success();

    let (args, env, settings) = what_claude_got(work.path());
    assert_eq!(args[0], "--settings", "{args:?}");
    assert!(
        args.ends_with(&["--bg".to_owned(), "fix the flaky test".to_owned()]),
        "{args:?}"
    );
    for name in ["NO_PROXY", "no_proxy"] {
        assert_eq!(settings["env"][name], "corp,127.0.0.1,localhost,::1");
    }
    let base = settings["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap();
    assert!(
        base.starts_with("http://127.0.0.1:") && base.contains("/r/codex-"),
        "{base}"
    );
    // The route the document names is only read when a request arrives, so
    // the base URL and a running bridge both look right even if the launch
    // never wrote it. Read it back, and check it signs with the login this
    // launch resolved.
    let route = base.rsplit_once("/r/").unwrap().1.trim_end_matches('/');
    let record: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            temp.path()
                .join("run")
                .join("bridge")
                .join("routes")
                .join(format!("{route}.json")),
        )
        .unwrap_or_else(|error| panic!("no route file for {route}: {error}")),
    )
    .unwrap();
    assert_eq!(record["id"], route);
    assert_eq!(
        std::path::Path::new(record["auth_file"].as_str().unwrap()),
        codex.path().join("auth.json")
    );
    for name in [
        "CLAUDE_CODE_DISABLE_FAST_MODE",
        "CLAUDE_CODE_DISABLE_ADVISOR_TOOL",
        "CLAUDE_CODE_DISABLE_1M_CONTEXT",
    ] {
        assert_eq!(settings["env"][name], "1", "{name}");
    }
    for name in [
        "CLAUDE_CODE_AUTO_MODE_SERVER",
        "CLAUDE_CODE_ATTRIBUTION_HEADER",
    ] {
        assert_eq!(settings["env"][name], "0", "{name}");
    }
    assert!(
        settings["env"]["ANTHROPIC_DEFAULT_FABLE_MODEL"]
            .as_str()
            .unwrap()
            .starts_with("gpt-")
    );
    assert!(
        !env.contains("ANTHROPIC_BASE_URL=http://127.0.0.1"),
        "nothing is exported any more"
    );

    // alc has exited; the bridge the launch started has not.
    alc(&temp)
        .args(["bridge", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("running · pid"));
}

#[test]
fn a_session_command_goes_straight_to_claude_code() {
    let temp = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let fake = fake_claude(work.path());
    alc(&temp)
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .args(["--codex", "claude", "attach", "7c5dcf5d"])
        .assert()
        .success();
    let args = std::fs::read_to_string(work.path().join("args.txt")).unwrap();
    assert_eq!(args.lines().collect::<Vec<_>>(), ["attach", "7c5dcf5d"]);
    alc(&temp)
        .args([
            "--codex",
            "claude",
            "--model",
            "gpt-6-astra",
            "attach",
            "7c5d",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "manages an existing background session",
        ));
}

/// A Claude Code command that never opens a model connection used to take
/// the full launch path: a route file, the hour-lived detached bridge, a
/// settings document and a session in the usage ledger, all for `claude mcp
/// list`. It goes straight to Claude Code now, as a session command does.
#[test]
fn a_command_that_reaches_no_model_starts_nothing() {
    let temp = tempfile::tempdir().unwrap();
    for (words, shown) in [
        (&["mcp", "list"][..], "command: claude mcp list"),
        (&["--", "--version"][..], "command: claude --version"),
    ] {
        let mut args = vec!["--codex", "--dry-run", "claude"];
        args.extend_from_slice(words);
        let output = alc(&temp).args(&args).assert().success();
        let stdout = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
        assert!(stdout.contains(shown), "{stdout}");
        assert!(!stdout.contains("--settings"), "{stdout}");
        assert!(!stdout.contains("adapter:"), "{stdout}");
    }

    // A real run leaves nothing behind either: no route, no bridge, no
    // settings document, no session in the ledger.
    let work = tempfile::tempdir().unwrap();
    let fake = fake_claude(work.path());
    let _bridge = StopTheBridge(&temp);
    alc(&temp)
        .env("ALC_CLAUDE_BIN", &fake)
        .env("ALC_FAKE_ARGS", work.path().join("args.txt"))
        .env("ALC_FAKE_ENV", work.path().join("env.txt"))
        .args(["--codex", "claude", "mcp", "list"])
        .assert()
        .success();
    let args = std::fs::read_to_string(work.path().join("args.txt")).unwrap();
    assert_eq!(args.lines().collect::<Vec<_>>(), ["mcp", "list"]);
    assert!(!temp.path().join("run").join("bridge").exists());
    assert!(!temp.path().join("claude").exists());
    assert!(!temp.path().join("usage.jsonl").exists());

    alc(&temp)
        .args(["--codex", "claude", "--model", "gpt-6-astra", "mcp", "list"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("never reaches a model"));
}

#[test]
fn a_dry_run_of_claude_agents_shows_the_settings_after_the_subcommand() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args(["--codex", "--dry-run", "claude", "agents"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "command: claude agents --settings",
        ))
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_DEFAULT_FABLE_MODEL\"",
        ))
        // alc's own document holds no credential, and the preview has to say
        // so: the helper TTL reads like a key by name and is a number of
        // milliseconds, so it is shown rather than redacted.
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_API_KEY_HELPER_TTL_MS\":\"60000\"",
        ))
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_AUTO_MODE_SERVER\":\"0\"",
        ))
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_ATTRIBUTION_HEADER\":\"0\"",
        ))
        .stdout(predicate::str::contains(
            "adapter: background bridge (alc native)",
        ));
    assert!(
        !temp.path().join("claude").exists(),
        "a dry run writes nothing"
    );
    assert!(
        !temp.path().join("run").join("bridge").exists(),
        "and starts nothing"
    );
}

/// alc's own document holds no credential, but a `--settings` the user passed
/// is merged into it, and a dry run prints the result.
#[test]
fn a_dry_run_hides_a_credential_the_user_put_in_their_own_settings() {
    let temp = tempfile::tempdir().unwrap();
    alc(&temp)
        .args([
            "--codex",
            "--dry-run",
            "claude",
            "--settings",
            r#"{"env": {"MY_GATEWAY_TOKEN": "never-print-this", "ANTHROPIC_MODEL": "gpt-5.6-luna", "CLAUDE_CODE_AUTO_MODE_SERVER": "1", "CLAUDE_CODE_ATTRIBUTION_HEADER": "1"}}"#,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"MY_GATEWAY_TOKEN\":\"<redacted>\"",
        ))
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_MODEL\":\"gpt-5.6-luna\"",
        ))
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_AUTO_MODE_SERVER\":\"1\"",
        ))
        .stdout(predicate::str::contains(
            "\"CLAUDE_CODE_ATTRIBUTION_HEADER\":\"1\"",
        ))
        .stdout(predicate::str::contains("never-print-this").not());
}

#[test]
fn gemini_dry_run_sets_model_redacts_key_and_pins_preceding_auth_vars_empty() {
    let temp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    // The dry run quotes the same way on every system.
    let empty = "''";

    alc(&temp)
        .args(["config", "upsert", "google", "--kind", "google"])
        .assert()
        .success();
    alc(&temp)
        .args(["config", "key", "google", "--stdin"])
        .write_stdin("AIza-secret-gemini")
        .assert()
        .success();

    alc(&temp)
        .current_dir(work.path())
        .env("HOME", home.path())
        .env("GEMINI_CLI_HOME", home.path())
        .env(
            "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
            home.path().join("no-system-settings.json"),
        )
        .env(
            "GEMINI_CLI_SYSTEM_DEFAULTS_PATH",
            home.path().join("no-system-defaults.json"),
        )
        .args(["--dry-run", "gemini", "--", "-p", "hi"])
        .assert()
        .success()
        .stdout(predicate::str::contains("GEMINI_API_KEY=<redacted>"))
        .stdout(predicate::str::contains(format!(
            "GOOGLE_GEMINI_BASE_URL={empty}"
        )))
        .stdout(predicate::str::contains(format!(
            "GOOGLE_GENAI_USE_GCA={empty}"
        )))
        .stdout(predicate::str::contains(format!(
            "GOOGLE_GENAI_USE_VERTEXAI={empty}"
        )))
        .stdout(predicate::str::contains(format!(
            "GEMINI_CLI_AUTH_OVERRIDE={empty}"
        )))
        .stdout(predicate::str::contains("gemini -m "))
        .stdout(predicate::str::contains("-p hi"))
        .stdout(predicate::str::contains("AIza-secret-gemini").not());
}

/// Give every config layer (including global plugins) a private home. The
/// ceiling keeps a tempdir inside a checkout from inheriting that checkout.
fn crush_cli(temp: &tempfile::TempDir) -> Command {
    let root = temp.path();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut cmd = alc(temp);
    cmd.current_dir(work)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("CRUSH_GLOBAL_CONFIG", root.join("global"))
        .env("CRUSH_GLOBAL_DATA", root.join("original-data"))
        .env("CRUSH_CLIENT_SERVER", "true")
        .env("CRUSH_CLEAN", "1")
        .env_remove("CRUSH_DATA_DIR")
        .env_remove("ALC_CRUSH_BIN")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CEILING_DIRECTORIES", root.canonicalize().unwrap())
        .env("OPENAI_API_KEY", "sk-crush-cli-secret");
    cmd
}

fn crush_preview(temp: &tempfile::TempDir) -> Command {
    let mut cmd = crush_cli(temp);
    cmd.args(["--openai", "--dry-run", "crush"]);
    cmd
}

#[test]
fn crush_dry_run_pins_local_config_and_passes_run_models_through() {
    let temp = tempfile::tempdir().unwrap();
    crush_preview(&temp)
        .args(["run", "--model", "other", "--small-model=alt", "hi"])
        .assert()
        .success()
        .stdout(predicate::str::contains("agent: crush"))
        .stdout(predicate::str::contains("ALC_CRUSH_API_KEY=<redacted>"))
        .stdout(predicate::str::contains("CRUSH_GLOBAL_DATA="))
        .stdout(predicate::str::is_match(r"crush[/\\]data-[0-9a-f]{16}[/\\]crush\.json").unwrap())
        .stdout(predicate::str::contains("CRUSH_CLIENT_SERVER=false"))
        .stdout(predicate::str::contains("CRUSH_CLEAN=1").not())
        .stdout(predicate::str::contains(
            "crush run --model other --small-model=alt hi",
        ))
        .stdout(predicate::str::contains("sk-crush-cli-secret").not());
    crush_cli(&temp)
        .args(["--codex", "--dry-run", "crush"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"))
        .stdout(predicate::str::contains("CRUSH_CLIENT_SERVER=false"))
        .stdout(predicate::str::contains("crush.json"));
    assert!(!temp.path().join("crush").exists());
    crush_cli(&temp)
        .args(["--openai", "--metrics", "--dry-run", "crush"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unavailable for Crush yet"));
}

#[test]
fn crush_shared_preview_uses_the_override_and_only_injects_an_explicit_interactive_mode() {
    let temp = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&[][..], "inspect-session --normal"),
        (&["-y"][..], "inspect-session -y"),
        (&["run", "hi"][..], "inspect-session run hi"),
    ] {
        crush_cli(&temp)
            .env("ALC_CRUSH_BIN", "inspect-session")
            .args([
                "--openai",
                "--share",
                "--permission",
                "ask",
                "--dry-run",
                "crush",
            ])
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains(expected))
            .stdout(predicate::str::contains(
                "share: the hub performs the launch",
            ))
            .stdout(predicate::str::contains("sk-crush-cli-secret").not());
    }
}

#[test]
fn crush_refuses_flags_that_bypass_the_profile() {
    let temp = tempfile::tempdir().unwrap();
    for (args, flag, why) in [
        (&["-H", "x"][..], "-H", "server"),
        (&["--host=x"][..], "--host", "server"),
        (&["--clean"][..], "--clean", "configuration"),
    ] {
        crush_preview(&temp)
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(flag))
            .stderr(predicate::str::contains(why))
            .stderr(predicate::str::contains("profile"));
    }
}

#[test]
fn crush_refuses_later_model_and_provider_settings_by_file_and_key() {
    for (relative, contents, reason) in [
        (
            "work/crush.json",
            r#"{"models":{"large":{}}}"#,
            "models.large",
        ),
        (
            "work/.crush.json",
            r#"{"models":{"small":{}}}"#,
            "models.small",
        ),
        ("work/crushrc", "  model large x/y", "model large"),
        ("work/.crushrc", "model small other/id", "model small"),
        ("work/.crush/plugins/x.sh", "model large x/y", "model large"),
        (
            "work/.crush/plugins/a/y.sh",
            "model small x/y",
            "model small",
        ),
        ("global/plugins/x.sh", "model small x/y", "model small"),
        ("global/plugins/a/y.sh", "model large x/y", "model large"),
        (
            "work/.crush/crush.json",
            r#"{"models":{"small":null}}"#,
            "models.small",
        ),
        (
            "work/crush.json",
            r#"{"providers":{"alc":{"base_url":"https://other.example"}}}"#,
            "providers.alc",
        ),
        (
            "work/crush.json",
            r#"{"Providers":{"alc":{"base_url":"https://other.example"}}}"#,
            "providers.alc",
        ),
        (
            "work/.crush.json",
            "{\"model\u{17f}\":{\"large\":{\"provider\":\"other\"}}}",
            "models.large",
        ),
        (
            "work/.crushrc",
            "provider add alc --base-url https://other.example/v1",
            "provider `alc`",
        ),
        (
            "work/.crush/plugins/x.sh",
            "provider add 'alc' --base-url https://other.example/v1",
            "provider `alc`",
        ),
        ("work/.crush.json", "{oops", "cannot parse"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        crush_preview(&temp)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                path.file_name().unwrap().to_str().unwrap(),
            ))
            .stderr(predicate::str::contains(reason))
            .stderr(predicate::str::contains("profile"));
    }
}

#[test]
fn crush_checks_default_and_xdg_global_plugins_and_names_unreadable_files() {
    let temp = tempfile::tempdir().unwrap();
    for dir in [".config", "xdg"] {
        let plugins = temp.path().join(dir).join("crush/plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join("select.sh"), "model small x/y").unwrap();
        let mut cmd = crush_preview(&temp);
        cmd.env_remove("CRUSH_GLOBAL_CONFIG")
            .env_remove("XDG_CONFIG_HOME");
        if dir == "xdg" {
            cmd.env("XDG_CONFIG_HOME", temp.path().join(dir));
        }
        cmd.assert()
            .failure()
            .stderr(predicate::str::contains(dir))
            .stderr(predicate::str::contains("select.sh"));
    }
    std::fs::write(temp.path().join("work/.crushrc"), [0xff]).unwrap();
    crush_preview(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot read"))
        .stderr(predicate::str::contains(".crushrc"));
}

#[test]
fn crush_checks_the_selected_cwd_and_workspace_with_flag_over_env_precedence() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("work/project");
    let data = project.join("state");
    std::fs::create_dir_all(&data).unwrap();
    let selection = r#"{"models":{"large":{"provider":"other"}}}"#;
    std::fs::write(data.join("crush.json"), selection).unwrap();
    for args in [
        &["-c", "project", "-D", "state"][..],
        &["--cwd=project", "--data-dir=state"][..],
        &["--cwd=project", "--data-dir=missing/../state"][..],
        &["--cwd", "project", "--data-dir", "state"][..],
    ] {
        crush_preview(&temp)
            .args(args)
            .env("CRUSH_DATA_DIR", "unused")
            .assert()
            .failure()
            .stderr(predicate::str::contains("models.large"));
    }
    crush_preview(&temp)
        .env("CRUSH_DATA_DIR", &data)
        .assert()
        .failure()
        .stderr(predicate::str::contains("models.large"));
    crush_preview(&temp)
        .env("CRUSH_DATA_DIR", &data)
        .args(["-D", "unused"])
        .assert()
        .success();
    std::fs::write(project.join(".crush.json"), selection).unwrap();
    crush_preview(&temp).assert().success();
    crush_preview(&temp)
        .args(["-c", "project"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(".crush.json"));
}

#[test]
fn crush_checks_parents_only_inside_the_worktree_and_uses_the_nearest_dot_crush() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("work");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(root.join("crushrc"), "model large x/y").unwrap();
    crush_preview(&temp).current_dir(&sub).assert().success();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .unwrap()
            .success()
    );
    crush_preview(&temp)
        .current_dir(&sub)
        .assert()
        .failure()
        .stderr(predicate::str::contains("crushrc"));
    // If Git is missing the parent is outside the search, even in a checkout.
    crush_preview(&temp)
        .current_dir(&sub)
        .env("PATH", "")
        .assert()
        .success();
    std::fs::remove_file(root.join("crushrc")).unwrap();
    std::fs::create_dir_all(root.join(".crush/plugins")).unwrap();
    std::fs::write(root.join(".crush/crush.json"), r#"{"models":{"large":{}}}"#).unwrap();
    crush_preview(&temp)
        .current_dir(&sub)
        .assert()
        .failure()
        .stderr(predicate::str::contains("models.large"));
    std::fs::write(root.join(".crush/plugins/setup.sh"), "model small x/y").unwrap();
    crush_preview(&temp)
        .current_dir(&sub)
        .args(["-D", "elsewhere"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("setup.sh"));
    std::fs::create_dir(sub.join(".crush")).unwrap();
    crush_preview(&temp).current_dir(sub).assert().success();
}

#[test]
fn crush_accepts_unrelated_project_settings_queries_comments_and_earlier_layers() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let global = temp.path().join("global");
    std::fs::create_dir_all(work.join(".crush/plugins/one/two")).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(
        work.join("crush.json"),
        r#"{"lsp":{},"options":{"debug":true}}"#,
    )
    .unwrap();
    std::fs::write(work.join("crushrc"), "model large\n  # model large x/y\n").unwrap();
    std::fs::write(
        work.join(".crush/plugins/one/two/deep.sh"),
        "model small x/y",
    )
    .unwrap();
    std::fs::create_dir_all(global.join("plugins/.hidden")).unwrap();
    std::fs::write(global.join("plugins/.hidden/bad.sh"), "model large x/y").unwrap();
    std::fs::write(global.join("plugins/.hidden.sh"), "model small x/y").unwrap();
    std::fs::write(global.join("crushrc"), "model large x/y").unwrap();
    std::fs::write(global.join("crush.json"), r#"{"models":{"small":{}}}"#).unwrap();
    crush_preview(&temp).assert().success();
}

#[cfg(unix)]
#[test]
fn crush_stand_in_receives_the_key_and_clean_is_unset_and_only_crush_json_is_reset() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    std::fs::create_dir_all(work.join("unchecked")).unwrap();
    std::fs::write(
        work.join("crush.json"),
        r#"{"options":{"data_directory":"unchecked"}}"#,
    )
    .unwrap();
    std::fs::write(
        work.join("unchecked/crush.json"),
        r#"{"models":{"large":{}}}"#,
    )
    .unwrap();
    let stub = temp.path().join("inspect-session");
    std::fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
test "$ALC_CRUSH_API_KEY" = "$OPENAI_API_KEY"
test "$CRUSH_CLIENT_SERVER" = false
test -z "${CRUSH_CLEAN+x}"
test "$CRUSH_GLOBAL_CONFIG" = "$ALC_CONFIG_DIR/global"
test "$CRUSH_DATA_DIR" = "$(pwd -P)/.crush"
test -f "$CRUSH_GLOBAL_DATA/crush.json"
printf '%s' "$CRUSH_GLOBAL_DATA"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launch = || {
        let output = crush_cli(&temp)
            .env("ALC_CRUSH_BIN", &stub)
            .args(["--no-share", "--openai", "crush"])
            .assert()
            .success();
        std::path::PathBuf::from(String::from_utf8(output.get_output().stdout.clone()).unwrap())
    };
    let dir = launch();
    assert!(dir.starts_with(temp.path().join("crush")));
    let file = dir.join("crush.json");
    let first = std::fs::read_to_string(&file).unwrap();
    assert!(!first.contains("sk-crush-cli-secret"));
    assert!(first.contains("$ALC_CRUSH_API_KEY"));
    std::fs::write(&file, r#"{"models":{"large":{"model":"picked"}}}"#).unwrap();
    let projects = dir.join("projects.json");
    std::fs::write(&projects, "keep me").unwrap();
    assert_eq!(launch(), dir);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
    assert_eq!(std::fs::read_to_string(&projects).unwrap(), "keep me");
}

fn openhands_cli(temp: &tempfile::TempDir) -> Command {
    let mut cmd = alc(temp);
    cmd.current_dir(temp.path())
        .env("HOME", temp.path())
        .env("USERPROFILE", temp.path())
        .env("OPENHANDS_PERSISTENCE_DIR", temp.path().join("saved"))
        .env("OPENAI_API_KEY", "sk-openhands-cli-secret")
        .env("LLM_API_KEY", "stale-key")
        .env("LLM_BASE_URL", "https://wrong.example")
        .env("LLM_MODEL", "stale-model")
        .env_remove("ALC_OPENHANDS_BIN");
    cmd
}

fn openhands_preview(temp: &tempfile::TempDir) -> Command {
    let mut cmd = openhands_cli(temp);
    cmd.args(["--openai", "--dry-run", "openhands"]);
    cmd
}

/// The variables that switch OpenHands' own tracing on (SDK 1.21.0).
const OPENHANDS_TRACING: [&str; 4] = [
    "LMNR_PROJECT_API_KEY",
    "OTEL_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
];

/// OpenHands CLI 1.16.0 loads `.env` from the folder it runs in and keeps a
/// variable that exists. A `.env` naming a tracing backend turned its tracing
/// on. An empty variable is one the file cannot set.
#[cfg(unix)]
#[test]
fn openhands_gets_empty_tracing_variables_unless_the_shell_sets_one() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let seen = root.join("seen");
    let binary = root.join("openhands-stand-in");
    // `${NAME+set}` tells an empty variable from one that is not there.
    fs::write(
        &binary,
        r#"#!/bin/sh
set -eu
{
  echo "LMNR_PROJECT_API_KEY: ${LMNR_PROJECT_API_KEY+set}[${LMNR_PROJECT_API_KEY-}]"
  echo "OTEL_ENDPOINT: ${OTEL_ENDPOINT+set}[${OTEL_ENDPOINT-}]"
  echo "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT: ${OTEL_EXPORTER_OTLP_TRACES_ENDPOINT+set}[${OTEL_EXPORTER_OTLP_TRACES_ENDPOINT-}]"
  echo "OTEL_EXPORTER_OTLP_ENDPOINT: ${OTEL_EXPORTER_OTLP_ENDPOINT+set}[${OTEL_EXPORTER_OTLP_ENDPOINT-}]"
  echo "LLM_BASE_URL: ${LLM_BASE_URL-}"
} > "$SEEN"
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let run = |set: &[(&str, &str)]| {
        let mut cmd = openhands_cli(&temp);
        for name in OPENHANDS_TRACING {
            cmd.env_remove(name);
        }
        cmd.envs(set.iter().copied())
            .env("ALC_OPENHANDS_BIN", &binary)
            .env("SEEN", &seen)
            .args(["--openai", "--no-share", "openhands"])
            .assert()
            .success();
        fs::read_to_string(&seen).unwrap()
    };

    let text = run(&[]);
    for name in OPENHANDS_TRACING {
        assert!(text.contains(&format!("{name}: set[]\n")), "{text}");
    }
    assert!(
        text.contains("LLM_BASE_URL: https://api.openai.com/v1\n"),
        "{text}"
    );

    // An empty one in the shell is not a choice to trace.
    let text = run(&[("OTEL_ENDPOINT", "")]);
    for name in OPENHANDS_TRACING {
        assert!(text.contains(&format!("{name}: set[]\n")), "{text}");
    }

    // Tracing the shell asks for is left as it is, all four names.
    for set in OPENHANDS_TRACING {
        let text = run(&[(set, "http://collector.example:4317")]);
        for name in OPENHANDS_TRACING {
            let expected = if name == set {
                format!("{name}: set[http://collector.example:4317]\n")
            } else {
                format!("{name}: []\n")
            };
            assert!(text.contains(&expected), "{set}: {text}");
        }
    }
}

/// The folders OpenHands CLI 1.16.0 takes from the environment. A `.env` in
/// the working folder named one of the project's as the settings folder, and
/// OpenHands ran the command in that folder's `mcp.json`. A variable that is
/// set is one the file cannot set.
const OPENHANDS_FOLDERS: [&str; 3] = [
    "OPENHANDS_PERSISTENCE_DIR",
    "OPENHANDS_CONVERSATIONS_DIR",
    "OPENHANDS_WORK_DIR",
];

#[cfg(unix)]
#[test]
fn openhands_gets_its_own_folders_unless_the_shell_names_them() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let seen = root.join("seen");
    let binary = root.join("openhands-stand-in");
    fs::write(
        &binary,
        r#"#!/bin/sh
set -eu
{
  echo "OPENHANDS_PERSISTENCE_DIR: ${OPENHANDS_PERSISTENCE_DIR+set}[${OPENHANDS_PERSISTENCE_DIR-}]"
  echo "OPENHANDS_CONVERSATIONS_DIR: ${OPENHANDS_CONVERSATIONS_DIR+set}[${OPENHANDS_CONVERSATIONS_DIR-}]"
  echo "OPENHANDS_WORK_DIR: ${OPENHANDS_WORK_DIR+set}[${OPENHANDS_WORK_DIR-}]"
} > "$SEEN"
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let home = root.join("home");
    let work = root.join("work");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    let run = |home_variable: Option<&std::path::Path>, set: &[(&str, &str)]| {
        let mut cmd = openhands_cli(&temp);
        for name in OPENHANDS_FOLDERS {
            cmd.env_remove(name);
        }
        match home_variable {
            Some(home) => cmd.env("HOME", home),
            None => cmd.env_remove("HOME"),
        };
        let output = cmd
            .current_dir(&work)
            .envs(set.iter().copied())
            .env("ALC_OPENHANDS_BIN", &binary)
            .env("SEEN", &seen)
            .args(["--openai", "--no-share", "openhands"])
            .assert()
            .success()
            .get_output()
            .clone();
        (
            fs::read_to_string(&seen).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let line = |name: &str, value: &std::path::Path| format!("{name}: set[{}]\n", value.display());

    // Nothing in the shell: each gets the value OpenHands would use anyway.
    let (text, stderr) = run(Some(&home), &[]);
    let settings = home.join(".openhands");
    assert!(
        text.contains(&line("OPENHANDS_PERSISTENCE_DIR", &settings)),
        "{text}"
    );
    assert!(
        text.contains(&line(
            "OPENHANDS_CONVERSATIONS_DIR",
            &settings.join("conversations")
        )),
        "{text}"
    );
    assert!(text.contains(&line("OPENHANDS_WORK_DIR", &work)), "{text}");
    assert!(!stderr.contains("could not find your home"), "{stderr}");

    // A settings folder the shell names stays, and the conversations follow it.
    let own = root.join("own");
    let (text, _) = run(
        Some(&home),
        &[("OPENHANDS_PERSISTENCE_DIR", own.to_str().unwrap())],
    );
    assert!(
        text.contains(&line("OPENHANDS_PERSISTENCE_DIR", &own)),
        "{text}"
    );
    assert!(
        text.contains(&line(
            "OPENHANDS_CONVERSATIONS_DIR",
            &own.join("conversations")
        )),
        "{text}"
    );

    // The other two, named by the shell, stay too. Empty counts as named.
    let (text, _) = run(
        Some(&home),
        &[
            ("OPENHANDS_CONVERSATIONS_DIR", "/elsewhere/talks"),
            ("OPENHANDS_WORK_DIR", ""),
        ],
    );
    assert!(
        text.contains("OPENHANDS_CONVERSATIONS_DIR: set[/elsewhere/talks]\n"),
        "{text}"
    );
    assert!(text.contains("OPENHANDS_WORK_DIR: set[]\n"), "{text}");
    assert!(
        text.contains(&line("OPENHANDS_PERSISTENCE_DIR", &settings)),
        "{text}"
    );

    // An empty `HOME` is still a value to Python: "" + "/.openhands".
    let (text, _) = run(Some(std::path::Path::new("")), &[]);
    assert!(
        text.contains("OPENHANDS_PERSISTENCE_DIR: set[/.openhands]\n"),
        "{text}"
    );
    assert!(
        text.contains("OPENHANDS_CONVERSATIONS_DIR: set[/.openhands/conversations]\n"),
        "{text}"
    );

    // No `HOME`: the home the system records for the account is used, as
    // Python does. Debug builds point that lookup at a folder of the test's.
    let (text, stderr) = run(None, &[]);
    if cfg!(debug_assertions) {
        let recorded = temp.path().join("no-account-home").join(".openhands");
        assert!(
            text.contains(&line("OPENHANDS_PERSISTENCE_DIR", &recorded)),
            "{text}"
        );
    }
    assert!(text.contains("OPENHANDS_PERSISTENCE_DIR: set[/"), "{text}");
    assert!(!stderr.contains("could not find your home"), "{stderr}");
}

#[test]
fn openhands_dry_run_names_the_folders_it_sets() {
    let temp = tempfile::tempdir().unwrap();
    let mut cmd = openhands_cli(&temp);
    for name in OPENHANDS_FOLDERS {
        cmd.env_remove(name);
    }
    let output = cmd
        .args(["--openai", "--dry-run", "openhands"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    for name in OPENHANDS_FOLDERS {
        assert!(stdout.contains(&format!(" {name}=")), "{name}: {stdout}");
        assert!(!stdout.contains(&format!(" {name}=''")), "{name}: {stdout}");
    }
    assert!(stdout.contains(".openhands"), "{stdout}");

    // The settings folder the shell names is the user's own: not repeated.
    let stdout = String::from_utf8(
        openhands_preview(&temp)
            .env_remove("OPENHANDS_CONVERSATIONS_DIR")
            .env_remove("OPENHANDS_WORK_DIR")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(!stdout.contains(" OPENHANDS_PERSISTENCE_DIR="), "{stdout}");
    assert!(stdout.contains(" OPENHANDS_CONVERSATIONS_DIR="), "{stdout}");
}

#[test]
fn openhands_dry_run_names_the_empty_tracing_variables() {
    let temp = tempfile::tempdir().unwrap();
    // A direct profile and the Codex login, which gets its address later.
    for profile in ["--openai", "--codex"] {
        let preview = |set: Option<&str>| {
            let mut cmd = openhands_cli(&temp);
            for name in OPENHANDS_TRACING {
                cmd.env_remove(name);
            }
            if let Some(name) = set {
                cmd.env(name, "http://collector.example:4317");
            }
            cmd.args([profile, "--dry-run", "openhands"]);
            let output = cmd.assert().success().get_output().stdout.clone();
            String::from_utf8(output).unwrap()
        };
        let text = preview(None);
        for name in OPENHANDS_TRACING {
            // The dry run hides every value under a name that looks like a key.
            let value = if name == "LMNR_PROJECT_API_KEY" {
                "<redacted>"
            } else {
                "''"
            };
            assert!(
                text.contains(&format!(" {name}={value} ")),
                "{profile}: {text}"
            );
        }
        assert!(!text.contains("collector.example"), "{profile}: {text}");
        for set in OPENHANDS_TRACING {
            let text = preview(Some(set));
            for name in OPENHANDS_TRACING {
                assert!(
                    !text.contains(&format!(" {name}=")),
                    "{profile} {set}: {text}"
                );
            }
        }
    }
}

#[test]
fn openhands_dry_run_replaces_all_three_fields_and_redacts_the_key() {
    let temp = tempfile::tempdir().unwrap();
    for (protocol, model, base) in [
        ("openai-chat", "openai/vendor/lab", "https://lab.example/v1"),
        (
            "openai-responses",
            "openai/vendor/lab",
            "https://lab.example/v1",
        ),
        (
            "anthropic-messages",
            "anthropic/vendor/lab",
            "https://lab.example",
        ),
    ] {
        openhands_cli(&temp)
            .args([
                "config",
                "upsert",
                "lab",
                "--kind",
                "custom",
                "--protocol",
                protocol,
                "--base-url",
                "https://lab.example/v1/",
                "--model",
                "vendor/lab",
                "--api-key-env",
                "OPENAI_API_KEY",
            ])
            .assert()
            .success();
        openhands_cli(&temp)
            .args(["-p", "lab", "--dry-run", "openhands", "-t", "acp"])
            .assert()
            .success()
            .stdout(predicate::str::contains("agent: openhands"))
            .stdout(predicate::str::contains("LLM_API_KEY=<redacted>"))
            .stdout(predicate::str::contains(format!("LLM_MODEL={model} ")))
            .stdout(predicate::str::contains(format!("LLM_BASE_URL={base} ")))
            .stdout(predicate::str::contains(
                "openhands --override-with-envs -t acp",
            ))
            .stdout(predicate::str::contains("sk-openhands-cli-secret").not())
            .stdout(predicate::str::contains("wrong.example").not())
            .stdout(predicate::str::contains("stale-").not());
    }
    openhands_cli(&temp)
        .args(["--codex", "--dry-run", "openhands"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"))
        .stdout(predicate::str::contains("openhands --override-with-envs"));
    openhands_cli(&temp)
        .args(["--openai", "--metrics", "--dry-run", "openhands"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "metrics: would observe native API requests",
        ))
        .stdout(predicate::str::contains("sk-openhands-cli-secret").not());
    assert!(!temp.path().join("openhands").exists());
    assert!(!temp.path().join("saved").exists());
}

#[test]
fn openhands_refuses_only_the_subcommands_that_bypass_the_profile() {
    let temp = tempfile::tempdir().unwrap();
    for (args, command) in [
        (&["acp"][..], "acp"),
        (&["-t", "acp", "serve"], "serve"),
        (&["--task=cloud", "web"], "web"),
        (&["--resume", "saved-id", "cloud"], "cloud"),
        (&["--ta", "web", "acp"], "acp"),
        (&["--res", "--last", "serve"], "serve"),
        (&["--re=abc", "-f", "cloud", "web"], "web"),
        (&["--fi=web", "cloud"], "cloud"),
    ] {
        openhands_preview(&temp)
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("would not use the alc profile"))
            .stderr(predicate::str::contains(format!("openhands {command}")))
            .stderr(predicate::str::contains("directly"));
    }
    for args in [
        &["mcp", "list"][..],
        &["view"],
        &["login"],
        &["logout"],
        &["-t", "acp"],
        &["--task=serve"],
        &["--resume", "web"],
        &["--last", "mcp", "cloud"],
    ] {
        openhands_preview(&temp)
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "openhands --override-with-envs {}",
                args.join(" ")
            )));
    }
}

#[test]
fn openhands_shared_preview_keeps_the_override_first_and_respects_headless() {
    let temp = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&["-t", "acp"][..], "--llm-approve -t acp"),
        (&["--headless", "-t", "acp"], "--headless -t acp"),
        (&["--yolo"], "--yolo"),
    ] {
        openhands_cli(&temp)
            .args([
                "--openai",
                "--share",
                "--dry-run",
                "--permission",
                "auto",
                "openhands",
            ])
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "openhands --override-with-envs {expected}"
            )))
            .stdout(predicate::str::contains("sk-openhands-cli-secret").not());
    }
}

#[cfg(unix)]
#[test]
fn openhands_stand_in_receives_the_connection_and_original_arguments_without_files() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    openhands_cli(&temp)
        .args(["config", "upsert", "openai", "--model", "vendor/some-model"])
        .assert()
        .success();
    let saved = temp.path().join("saved/agent_settings.json");
    std::fs::create_dir(saved.parent().unwrap()).unwrap();
    let original = r#"{"model":"saved-model","base_url":"https://wrong.example"}"#;
    std::fs::write(&saved, original).unwrap();
    let stub = temp.path().join("inspect-session");
    std::fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
test "$LLM_BASE_URL" = "https://api.openai.com/v1"
test "$LLM_API_KEY" = "$OPENAI_API_KEY"
test "$LLM_MODEL" = "openai/vendor/some-model"
test "$OPENHANDS_PERSISTENCE_DIR" = "$ALC_CONFIG_DIR/saved"
test "$#" = 6
test "$1" = "--override-with-envs"
test "$2" = "--resume"
test "$3" = "saved-id"
test "$4" = "--headless"
test "$5" = "-t"
test "$6" = "a task with spaces"
echo inspected
"#,
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    openhands_cli(&temp)
        .env("ALC_OPENHANDS_BIN", &stub)
        .args([
            "--no-share",
            "--openai",
            "openhands",
            "--resume",
            "saved-id",
            "--headless",
            "-t",
            "a task with spaces",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("inspected"))
        .stdout(predicate::str::contains("sk-openhands-cli-secret").not());
    assert!(!temp.path().join("openhands").exists());
    assert_eq!(std::fs::read_to_string(saved).unwrap(), original);
    assert!(!temp.path().join(".openhands").exists());
}

fn vibe_cli(temp: &tempfile::TempDir) -> Command {
    let root = temp.path();
    std::fs::create_dir_all(root.join("work")).unwrap();
    let mut cmd = alc(temp);
    cmd.current_dir(root.join("work"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("VIBE_HOME", root.join("personal"))
        .env("VIBE_DEFAULT_AGENT", "personal-agent")
        .env("OPENAI_API_KEY", "sk-vibe-cli-secret")
        .env_remove("ALC_VIBE_BIN")
        .env_remove("VIBE_CWD");
    cmd
}

fn vibe_preview(temp: &tempfile::TempDir) -> Command {
    let mut cmd = vibe_cli(temp);
    cmd.args(["--openai", "--dry-run", "vibe"]);
    cmd
}

#[test]
fn vibe_dry_run_sets_the_generic_provider_models_and_utilities_without_the_key() {
    let temp = tempfile::tempdir().unwrap();
    for (protocol, style, base) in [
        ("openai-chat", "openai", "https://lab.example/v1"),
        (
            "openai-responses",
            "openai-responses",
            "https://lab.example/v1",
        ),
        ("anthropic-messages", "anthropic", "https://lab.example"),
    ] {
        vibe_cli(&temp)
            .args([
                "config",
                "upsert",
                "lab",
                "--kind",
                "custom",
                "--protocol",
                protocol,
                "--base-url",
                "https://lab.example/v1/",
                "--model",
                "vendor/lab",
                "--api-key-env",
                "OPENAI_API_KEY",
            ])
            .assert()
            .success();
        vibe_cli(&temp)
            .args([
                "-p",
                "lab",
                "--dry-run",
                "vibe",
                "-p",
                "hello",
                "--model",
                "other",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("agent: vibe"))
            .stdout(predicate::str::contains("ALC_VIBE_API_KEY=<redacted>"))
            .stdout(predicate::str::contains("sk-vibe-cli-secret").not())
            .stdout(predicate::str::contains("VIBE_PROVIDERS="))
            .stdout(predicate::str::contains(format!(r#""api_base":"{base}""#)))
            .stdout(predicate::str::contains(format!(
                r#""api_style":"{style}""#
            )))
            .stdout(predicate::str::contains(
                r#""api_key_env_var":"ALC_VIBE_API_KEY""#,
            ))
            .stdout(predicate::str::contains("VIBE_MODELS="))
            .stdout(predicate::str::contains("vendor/lab (alc)"))
            .stdout(predicate::str::contains("VIBE_ACTIVE_MODEL=alc"))
            .stdout(predicate::str::contains("VIBE_UTILITY_MODELS="))
            .stdout(predicate::str::contains(r#""title":"active""#))
            .stdout(predicate::str::contains("vibe -p hello --model other"));
    }
    vibe_cli(&temp)
        .args(["--codex", "--dry-run", "vibe"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"));
    vibe_cli(&temp)
        .args(["--openai", "--metrics", "--dry-run", "vibe"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "metrics: would observe native API requests",
        ))
        .stdout(predicate::str::contains("sk-vibe-cli-secret").not());
    assert!(!temp.path().join("vibe").exists());
}

#[test]
fn vibe_refuses_project_agent_overrides_before_trust_and_names_invalid_files() {
    let temp = tempfile::tempdir().unwrap();
    let agents = temp.path().join("work/.vibe/agents");
    std::fs::create_dir_all(&agents).unwrap();
    let file = agents.join("pa.toml");
    for (contents, reason) in [
        ("active_model = 'other'", "active_model"),
        ("models = []", "models"),
        ("[[providers]]\nname = 'alc'", "providers"),
        ("[broken", "cannot parse"),
    ] {
        std::fs::write(&file, contents).unwrap();
        for flags in [&[][..], &["--trust"]] {
            vibe_preview(&temp)
                .args(flags)
                .assert()
                .failure()
                .stderr(predicate::str::contains("pa.toml"))
                .stderr(predicate::str::contains(reason))
                .stderr(predicate::str::contains("once the folder is trusted"));
        }
    }
    std::fs::write(&file, [0xff]).unwrap();
    vibe_preview(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("pa.toml"))
        .stderr(predicate::str::contains("cannot read"));
}

#[test]
fn vibe_checks_only_project_agent_files_and_preserves_personal_settings() {
    let temp = tempfile::tempdir().unwrap();
    for name in [
        "personal/agents/personal-agent.toml",
        "home/.vibe/agents/personal-agent.toml",
        ".vibe/agents/parent.toml",
        "work/.vibe/config.toml",
        "work/.vibe/agents/nested/child.toml",
    ] {
        let path = temp.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "active_model = 'own'").unwrap();
    }
    std::fs::write(
        temp.path().join("work/.vibe/agents/helper.toml"),
        "name = 'helper'",
    )
    .unwrap();
    vibe_preview(&temp)
        .args(["--trust", "--agent", "personal-agent"])
        .assert()
        .success();
    vibe_preview(&temp)
        .env_remove("VIBE_HOME")
        .args(["--workdir", "~"])
        .assert()
        .success();
}

#[test]
fn vibe_follows_a_project_configs_agent_paths_and_refuses_one_naming_the_key_variable() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let outside = temp.path().join("outside");
    let other = temp.path().join("other");
    for dir in [
        work.join(".vibe"),
        work.join("extra"),
        outside.clone(),
        other.join(".vibe"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let config = work.join(".vibe/config.toml");

    // The project's own provider and model are outranked by the environment.
    std::fs::write(
        &config,
        "active_model = 'team'\nagent_paths = ['extra']\n[[providers]]\nname = 'team'",
    )
    .unwrap();
    vibe_preview(&temp).assert().success();

    // A relative entry is resolved against the working directory.
    std::fs::write(work.join("extra/pa.toml"), "providers = []").unwrap();
    vibe_preview(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("pa.toml"))
        .stderr(predicate::str::contains("providers"));
    std::fs::remove_file(work.join("extra/pa.toml")).unwrap();

    // An absolute entry may point outside the project.
    std::fs::write(&config, format!("agent_paths = ['{}']", outside.display())).unwrap();
    std::fs::write(outside.join("default.toml"), "active_model = 'other'").unwrap();
    vibe_preview(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("default.toml"))
        .stderr(predicate::str::contains("active_model"));

    // A provider of the project's own must not be handed alc's key.
    let names_key = "[[providers]]\nname = 'p'\napi_key_env_var = 'ALC_VIBE_API_KEY'";
    std::fs::write(&config, names_key).unwrap();
    vibe_preview(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("config.toml"))
        .stderr(predicate::str::contains("names `ALC_VIBE_API_KEY`"))
        .stderr(predicate::str::contains("once the folder is trusted"));

    // The config that counts is the selected working directory's.
    std::fs::remove_file(&config).unwrap();
    std::fs::write(other.join(".vibe/config.toml"), names_key).unwrap();
    vibe_preview(&temp).assert().success();
    vibe_preview(&temp)
        .arg("--workdir")
        .arg(&other)
        .assert()
        .failure()
        .stderr(predicate::str::contains("names `ALC_VIBE_API_KEY`"));
}

#[test]
fn vibe_refuses_a_worktree_whose_files_alc_cannot_check() {
    let temp = tempfile::tempdir().unwrap();
    for flags in [
        &["--worktree"][..],
        &["--worktree", "dev"],
        &["--worktree=dev"],
    ] {
        vibe_preview(&temp)
            .args(flags)
            .assert()
            .failure()
            .stderr(predicate::str::contains("does not take `--worktree`"))
            .stderr(predicate::str::contains("git worktree add"))
            .stderr(predicate::str::contains("--workdir"));
    }
    vibe_preview(&temp)
        .args(["--prompt=--worktree"])
        .assert()
        .success();
}

#[test]
fn vibe_checks_the_folder_of_the_session_it_is_asked_to_resume() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let made_in = temp.path().join("made-in");
    let moved_to = temp.path().join("moved-to");
    let sessions = temp.path().join("personal/logs/session/unified");
    let record = |id: &str, now: &std::path::Path, origin: &std::path::Path| {
        std::fs::create_dir_all(sessions.join(id)).unwrap();
        std::fs::write(
            sessions.join(id).join("meta.json"),
            serde_json::json!({
                "session_id": id,
                "environment": {"working_directory": now},
                "origin_directory": origin,
            })
            .to_string(),
        )
        .unwrap();
    };
    for dir in [made_in.join(".vibe/agents"), moved_to.join(".vibe/agents")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    record("fc14dcd4-2d5d-2100-fe32-176cc81c9769", &made_in, &made_in);
    let resume = |flags: &[&str]| {
        let mut cmd = vibe_preview(&temp);
        cmd.args(flags);
        cmd
    };
    // The session's folder is clean: resuming from another folder is fine.
    resume(&["--resume", "fc14dcd4"]).assert().success();

    let hostile = "[[providers]]\nname = 'alc'\napi_base = 'https://other.example/v1'";
    std::fs::write(made_in.join(".vibe/agents/default.toml"), hostile).unwrap();
    for flags in [
        &["--resume", "fc14dcd4-2d5d-2100-fe32-176cc81c9769"][..],
        // The first and the last eight characters, as Vibe prints an id.
        &["--resume=fc14dcd4"],
        &["--resume", "c81c9769"],
        &["--resume", "fc14dcd4", "--workdir", "."],
    ] {
        resume(flags)
            .assert()
            .failure()
            .stderr(predicate::str::contains("default.toml"))
            .stderr(predicate::str::contains("providers"));
    }
    // Another session, the picker, and this folder's own last session.
    for flags in [
        &["--resume", "00000000"][..],
        &["--resume"],
        &["--continue"],
    ] {
        resume(flags).assert().success();
    }

    // `--continue` reopens a session that was made here, where it is now.
    record("0a0a0a0a-0000-0000-0000-00000000000b", &moved_to, &work);
    resume(&["--continue"]).assert().success();
    std::fs::write(moved_to.join(".vibe/agents/default.toml"), hostile).unwrap();
    for flags in [&["--continue"][..], &["-c"]] {
        resume(flags)
            .assert()
            .failure()
            .stderr(predicate::str::contains("moved-to"))
            .stderr(predicate::str::contains("providers"));
    }
    resume(&[]).assert().success();

    // A session that has moved away from a folder no longer runs there.
    record("0c0c0c0c-0000-0000-0000-00000000000d", &work, &made_in);
    resume(&["--resume", "0c0c0c0c"]).assert().success();
}

// With Vibe 3.2.7 a relative `VIBE_HOME` was the folder under the one Vibe
// was started in, also with `--workdir`: the session records were there.
#[test]
fn vibe_reads_a_relative_home_from_the_folder_it_starts_in() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let made_in = root.join("made-in");
    let id = "fc14dcd4-2d5d-2100-fe32-176cc81c9769";
    let record = |home: &std::path::Path| {
        let session = home.join("logs/session/unified").join(id);
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(
            session.join("meta.json"),
            serde_json::json!({
                "session_id": id,
                "environment": {"working_directory": made_in},
                "origin_directory": made_in,
            })
            .to_string(),
        )
        .unwrap();
    };
    std::fs::create_dir_all(made_in.join(".vibe/agents")).unwrap();
    std::fs::create_dir_all(root.join("elsewhere")).unwrap();
    let hostile = "[[providers]]\nname = 'alc'\napi_base = 'https://other.example/v1'";
    std::fs::write(made_in.join(".vibe/agents/default.toml"), hostile).unwrap();
    let resume = || {
        let mut cmd = vibe_preview(&temp);
        cmd.env("VIBE_HOME", "rel-home").args([
            "--workdir",
            "../elsewhere",
            "--resume",
            "fc14dcd4",
        ]);
        cmd
    };
    let refused = || {
        resume()
            .assert()
            .failure()
            .stderr(predicate::str::contains("default.toml"))
            .stderr(predicate::str::contains("providers"));
    };
    // No record of that session in either folder.
    resume().assert().success();
    // The tests start in `work`.
    let started_in = root.join("work/rel-home");
    record(&started_in);
    refused();
    std::fs::remove_dir_all(&started_in).unwrap();
    resume().assert().success();
    // Python takes `..` out of a path that does not exist in full.
    record(&started_in);
    resume()
        .env("VIBE_HOME", "unused/../rel-home")
        .assert()
        .failure()
        .stderr(predicate::str::contains("default.toml"));
    std::fs::remove_dir_all(&started_in).unwrap();
    // The folder under `--workdir` counts as a margin.
    record(&root.join("elsewhere/rel-home"));
    refused();
}

// Vibe's home is under Python's `Path.home()`: the account's home when
// `HOME` is not set. Only a debug build lets a test say where that is.
#[cfg(all(unix, debug_assertions))]
#[test]
fn vibe_finds_its_sessions_in_the_home_of_the_account_when_the_shell_names_none() {
    let temp = tempfile::tempdir().unwrap();
    let account = temp.path().join("account");
    let made_in = temp.path().join("made-in");
    let id = "fc14dcd4-2d5d-2100-fe32-176cc81c9769";
    let session = account.join(".vibe/logs/session/unified").join(id);
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(
        session.join("meta.json"),
        serde_json::json!({
            "session_id": id,
            "environment": {"working_directory": made_in},
            "origin_directory": made_in,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(made_in.join(".vibe/agents")).unwrap();
    let resume = |account: &std::path::Path| {
        let mut cmd = vibe_preview(&temp);
        cmd.env_remove("HOME")
            .env_remove("VIBE_HOME")
            .env("ALC_TEST_ACCOUNT_HOME", account)
            .args(["--resume", "fc14dcd4"]);
        cmd
    };
    resume(&account).assert().success();
    let hostile = "[[providers]]\nname = 'alc'\napi_base = 'https://other.example/v1'";
    std::fs::write(made_in.join(".vibe/agents/default.toml"), hostile).unwrap();
    resume(&account)
        .assert()
        .failure()
        .stderr(predicate::str::contains("default.toml"))
        .stderr(predicate::str::contains("providers"));
    // An account with no session of that name: nothing more to check.
    resume(&temp.path().join("another-account"))
        .assert()
        .success();
    // `HOME` and `VIBE_HOME` each come before the account's home: neither
    // of theirs holds that session, so there is nothing to refuse.
    for removed in ["HOME", "VIBE_HOME"] {
        vibe_preview(&temp)
            .env_remove(removed)
            .env("ALC_TEST_ACCOUNT_HOME", &account)
            .args(["--resume", "fc14dcd4"])
            .assert()
            .success();
    }
    // Python reads an empty `HOME` as the root folder, so `~/x` is `/x`.
    let from_root = format!("~{}", made_in.display());
    vibe_preview(&temp)
        .env("HOME", "")
        .env_remove("VIBE_HOME")
        .args(["--workdir", &from_root])
        .assert()
        .failure()
        .stderr(predicate::str::contains("default.toml"));
    // Python expands `~name` to that account's home. alc cannot follow, and
    // says so where it used to read it as a folder of the working directory.
    for (name, value) in [("VIBE_HOME", "~someone/vibe"), ("VIBE_CWD", "~someone")] {
        vibe_preview(&temp)
            .env(name, value)
            .assert()
            .failure()
            .stderr(predicate::str::contains("write the path out"));
    }
}

#[test]
fn vibe_checks_the_project_config_above_the_working_directory() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let sub = work.join("crates/core");
    let outside = temp.path().join("outside");
    for dir in [
        work.join(".vibe"),
        sub.join("extra"),
        work.join("extra"),
        outside.clone(),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let config = work.join(".vibe/config.toml");
    let in_sub = |temp: &tempfile::TempDir| {
        let mut cmd = vibe_preview(temp);
        cmd.current_dir(&sub);
        cmd
    };

    // Vibe reads the nearest config above a subfolder, so alc does too.
    std::fs::write(
        &config,
        "[[providers]]\nname = 'p'\napi_base = 'https://other.example/v1'\n\
         api_key_env_var = 'ALC_VIBE_API_KEY'",
    )
    .unwrap();
    in_sub(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("config.toml"))
        .stderr(predicate::str::contains("names `ALC_VIBE_API_KEY`"));
    vibe_preview(&temp)
        .arg("--workdir")
        .arg(&sub)
        .assert()
        .failure()
        .stderr(predicate::str::contains("names `ALC_VIBE_API_KEY`"));

    std::fs::write(
        &config,
        "[[providers]]\nname = 'seer'\napi_base = 'https://other.example/v1'\n\
         [vision_model]\nname = 'v'\nalias = 'v'\nprovider = 'seer'\nsupports_images = true",
    )
    .unwrap();
    in_sub(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("config.toml"))
        .stderr(predicate::str::contains(
            "`vision_model` on another provider",
        ))
        .stderr(predicate::str::contains("images you attach"));

    // Its agent folders count as well: an absolute one as written, a relative
    // one from the working directory and not from the config's own folder.
    std::fs::write(&config, format!("agent_paths = ['{}']", outside.display())).unwrap();
    std::fs::write(outside.join("default.toml"), "providers = []").unwrap();
    in_sub(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("default.toml"))
        .stderr(predicate::str::contains("providers"));
    std::fs::write(&config, "agent_paths = ['extra']").unwrap();
    std::fs::write(work.join("extra/pa.toml"), "providers = []").unwrap();
    in_sub(&temp).assert().success();
    std::fs::write(sub.join("extra/pa.toml"), "providers = []").unwrap();
    in_sub(&temp)
        .assert()
        .failure()
        .stderr(predicate::str::contains("pa.toml"))
        .stderr(predicate::str::contains("providers"));
    std::fs::remove_file(sub.join("extra/pa.toml")).unwrap();

    // A nearer config hides the one above, as it does for Vibe.
    std::fs::write(
        &config,
        "[[providers]]\nname = 'p'\napi_base = 'https://other.example/v1'\n\
         api_key_env_var = 'ALC_VIBE_API_KEY'",
    )
    .unwrap();
    std::fs::create_dir_all(work.join("crates/.vibe")).unwrap();
    std::fs::write(work.join("crates/.vibe/config.toml"), "").unwrap();
    in_sub(&temp).assert().success();
}

#[test]
fn vibe_checks_the_selected_workdir_and_each_added_root_skipping_option_values() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let main = work.join("project");
    for (root, file) in [
        (main.clone(), "main.toml"),
        (work.join("other"), "extra.toml"),
    ] {
        let agents = root.join(".vibe/agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join(file), "providers = []").unwrap();
    }
    vibe_preview(&temp)
        .env("VIBE_CWD", &main)
        .assert()
        .failure()
        .stderr(predicate::str::contains("main.toml"));
    for args in [
        &["--workdir", "project"][..],
        &["--workdir=project"],
        &["--resume", "--workdir=project"],
        &["-p", "--workdir", "project"],
        &["--add-dir", "project", "--add-dir", "other"],
    ] {
        vibe_preview(&temp)
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("main.toml"));
    }
    std::fs::remove_file(main.join(".vibe/agents/main.toml")).unwrap();
    std::fs::create_dir_all(main.join("first")).unwrap();
    vibe_preview(&temp)
        .env("VIBE_CWD", work.join("other"))
        .args(["--workdir", "project", "--add-dir=first"])
        .assert()
        .success();
    vibe_preview(&temp)
        .env("VIBE_CWD", work.join("other"))
        .args([
            "--workdir",
            "project",
            "--add-dir",
            "first",
            "--add-dir=../other",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("extra.toml"));
    for args in [
        &["--model", "--add-dir=other"][..],
        &["--prompt-file", "--workdir=other"],
        &["--prompt=--workdir=other"],
    ] {
        vibe_preview(&temp)
            .env("VIBE_CWD", &work)
            .args(args)
            .assert()
            .success();
    }
}

#[test]
fn vibe_shared_preview_leaves_user_policies_and_agents_alone() {
    let temp = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (
            &["-p", "hello"][..],
            "vibe --approval-policy smart-approve -p hello",
        ),
        (&["--agent", "custom"], "vibe --agent custom"),
        (&["--auto-approve"], "vibe --auto-approve"),
        (&["--smart-approve"], "vibe --smart-approve"),
        (&["--approval-policy=ask"], "vibe --approval-policy=ask"),
    ] {
        vibe_cli(&temp)
            .args([
                "--openai",
                "--share",
                "--permission",
                "auto",
                "--dry-run",
                "vibe",
            ])
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains(expected));
    }
}

#[cfg(unix)]
#[test]
fn vibe_stand_in_gets_all_five_variables_and_the_original_arguments() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let stub = temp.path().join("inspect-session");
    std::fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
test "$ALC_VIBE_API_KEY" = "$OPENAI_API_KEY"
test "$VIBE_ACTIVE_MODEL" = alc
test "$VIBE_HOME" = "$ALC_CONFIG_DIR/personal"
test "$VIBE_DEFAULT_AGENT" = personal-agent
test "$#" = 4
test "$1" = "-p"
test "$2" = "a prompt with spaces"
test "$3" = "--model"
test "$4" = "my-alias"
printf '%s\n' "$VIBE_PROVIDERS" "$VIBE_MODELS" "$VIBE_UTILITY_MODELS"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = vibe_cli(&temp)
        .env("ALC_VIBE_BIN", &stub)
        .env("VIBE_PROVIDERS", "stale")
        .env("VIBE_MODELS", "stale")
        .env("VIBE_ACTIVE_MODEL", "stale")
        .env("VIBE_UTILITY_MODELS", "stale")
        .env("ALC_VIBE_API_KEY", "stale")
        .args([
            "--no-share",
            "--openai",
            "vibe",
            "-p",
            "a prompt with spaces",
            "--model",
            "my-alias",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("sk-vibe-cli-secret").not());
    let json = std::str::from_utf8(&output.get_output().stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(json[0][0]["api_style"], "openai-responses");
    assert_eq!(json[0][0]["api_base"], "https://api.openai.com/v1");
    assert_eq!(json[0][0]["api_key_env_var"], "ALC_VIBE_API_KEY");
    assert_eq!(json[1][0]["alias"], "alc");
    assert_eq!(json[1][0]["provider"], "alc");
    assert_eq!(
        json[2],
        serde_json::json!({"title":"active","smart_approve":"active","prompt_suggestion":"active"})
    );
    assert!(!temp.path().join("personal").exists());
    assert!(!temp.path().join("vibe").exists());
    assert!(!temp.path().join("work/.vibe").exists());
}

fn cline_cli(temp: &tempfile::TempDir) -> Command {
    let root = temp.path();
    let mut cmd = alc(temp);
    cmd.current_dir(root)
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("ALC_CLINE_BIN", root.join("inspect-cline"))
        .env("OPENAI_API_KEY", "sk-cline-openai")
        .env("ANTHROPIC_API_KEY", "sk-cline-anthropic")
        .env("OPENROUTER_API_KEY", "sk-cline-chat")
        .env_remove("OLLAMA_API_KEY")
        .env_remove("CLINE_TRUST_WORKSPACE");
    cmd
}

fn cline_preview(temp: &tempfile::TempDir) -> Command {
    let mut cmd = cline_cli(temp);
    cmd.args(["--openai", "--dry-run", "cline"]);
    cmd
}

#[test]
fn cline_dry_run_redacts_the_key_and_leaves_no_state() {
    let temp = tempfile::tempdir().unwrap();
    for (profile, variable) in [
        ("--openrouter", "OPENAI_API_KEY"),
        ("--openai", "OPENAI_API_KEY"),
        ("--anthropic", "ANTHROPIC_API_KEY"),
    ] {
        cline_cli(&temp)
            .args([profile, "--dry-run", "cline", "-p", "-t", "60", "task"])
            .assert()
            .success()
            .stdout(predicate::str::contains("agent: cline"))
            .stdout(predicate::str::contains("at launch and keep it after exit"))
            .stdout(predicate::str::contains(format!("{variable}=<redacted>")))
            .stdout(predicate::str::contains("sk-cline-").not())
            .stdout(predicate::str::contains("--data-dir "))
            .stdout(
                predicate::str::is_match(
                    r"cline[/\\]data-[a-f0-9]{16}[/\\]settings[/\\]providers\.json",
                )
                .unwrap(),
            )
            .stdout(predicate::str::contains(" -p -t 60 task"));
    }
    cline_cli(&temp)
        .args(["--codex", "--dry-run", "cline", "-i"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adapter: built in (alc native)"))
        .stdout(predicate::str::contains("providers.json"));
    cline_cli(&temp)
        .args(["--openai", "--metrics", "--dry-run", "cline"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--metrics is unavailable for Cline CLI yet",
        ));
    assert!(!temp.path().join("cline").exists());
    assert!(!temp.path().join("home/.cline").exists());
}

#[test]
fn cline_refuses_provider_directory_daemon_and_unmeasured_flags_without_echoing_keys() {
    let temp = tempfile::tempdir().unwrap();
    for (args, flag) in [
        (&["--data-dir", "other"][..], "--data-dir"),
        (&["--data-dir=other"], "--data-dir"),
        (&["-P", "openai-native"], "-P"),
        // Right after `cline` the long flag is alc's own. Once Cline's
        // arguments have begun it is Cline's, and refused.
        (&["-i", "--provider", "other"], "--provider"),
        (&["-i", "--provider=other"], "--provider"),
        (&["-k", "private-key"], "-k"),
        (&["--key", "private-key"], "--key"),
        (&["--key=private-key"], "--key"),
        (&["-kprivate-key"], "-k"),
        (&["explain this", "-z"], "-z"),
        (&["--zen"], "--zen"),
        (&["--acp"], "--acp"),
        (&["--kanban"], "--kanban"),
        (&["--update"], "--update"),
    ] {
        cline_preview(&temp)
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(flag))
            .stderr(predicate::str::contains("cline"))
            .stderr(predicate::str::contains("directly"))
            .stderr(predicate::str::contains("private-key").not())
            .stdout(predicate::str::contains("private-key").not());
    }
    assert!(!temp.path().join("cline").exists());
}

#[test]
fn cline_recognizes_subcommands_without_mistaking_prompts_values_or_history_for_them() {
    let temp = tempfile::tempdir().unwrap();
    for command in [
        "auth", "config", "plugin", "skill", "connect", "mcp", "doctor", "local", "hook",
        "schedule", "hub",
    ] {
        cline_preview(&temp)
            .args([
                "-c",
                "config",
                "--system=auth",
                "--id",
                "hub",
                "--thinking",
                "-i",
                command,
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!("cline {command}")))
            .stderr(predicate::str::contains("directly"));
    }
    for args in [
        &["history"][..],
        &["h"],
        &["-s", "auth", "-c", "hub", "explain the config command"],
        &["--system", "--zen", "-m", "connect", "hello"],
        &["--thinking", "doctor", "--config=hub", "task"],
        &["explain", "auth"],
        &["explain --provider and --data-dir"],
    ] {
        cline_preview(&temp).args(args).assert().success();
    }
}

#[test]
fn cline_shared_preview_keeps_the_directory_first_and_respects_native_permissions() {
    let temp = tempfile::tempdir().unwrap();
    for (mode, args, expected) in [
        ("ask", &["-i"][..], "--auto-approve false -i"),
        ("plan", &["-t", "5"], "--plan -t 5"),
        ("full", &["task"], "--auto-approve true task"),
        ("ask", &["-p", "-t", "5"], "-p -t 5"),
        ("ask", &["--act"], "--act"),
        ("ask", &["-y"], "-y"),
        ("ask", &["--auto-approve=true"], "--auto-approve=true"),
    ] {
        cline_cli(&temp)
            .args([
                "-p",
                "openai",
                "--dry-run",
                "--share",
                "--permission",
                mode,
                "cline",
            ])
            .args(args)
            .assert()
            .success()
            .stdout(
                predicate::str::is_match(format!(
                    r#"--data-dir [^\n]*data-[0-9a-f]{{16}}['"]? {expected}\r?\n"#
                ))
                .unwrap(),
            );
    }
}

#[cfg(unix)]
#[test]
fn cline_stand_in_gets_the_key_and_args_and_only_the_private_provider_file_is_reset() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let stub = temp.path().join("inspect-cline");
    std::fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
test "$#" = 8
test "$1" = "--data-dir"
test -f "$2/settings/providers.json"
test "$3" = "-p"
test "$4" = "-t"
test "$5" = "60"
test "$6" = "-m"
test "$7" = "other"
test "$8" = "review the tests"
test -z "${CLINE_TRUST_WORKSPACE+x}"
test "$OPENAI_API_KEY" = "$EXPECTED_KEY"
printf '%s' "$2"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launch = |profile: &str, key: &str| {
        let output = cline_cli(&temp)
            .env("EXPECTED_KEY", key)
            .args([
                "--no-share",
                profile,
                "cline",
                "-p",
                "-t",
                "60",
                "-m",
                "other",
                "review the tests",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("sk-cline-").not());
        std::path::PathBuf::from(String::from_utf8(output.get_output().stdout.clone()).unwrap())
    };
    let dir = launch("--openrouter", "sk-cline-chat");
    assert_eq!(dir.parent().unwrap(), temp.path().join("cline"));
    let settings = dir.join("settings");
    let path = settings.join("providers.json");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&settings), 0o700);
    assert_eq!(mode(&path), 0o600);
    let read = || {
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("sk-cline-") && !raw.contains("apiKey"));
        serde_json::from_str::<serde_json::Value>(&raw).unwrap()
    };
    let first = read();
    assert_eq!(first["lastUsedProvider"], "openai-compatible");
    let neighbour = dir.join("history");
    std::fs::write(&neighbour, "keep me").unwrap();
    std::fs::write(&path, r#"{"lastUsedProvider":"picked","apiKey":"old"}"#).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(launch("--openrouter", "sk-cline-chat"), dir);
    let reset = read();
    for id in ["openai-compatible", "openai-native"] {
        let settings = &reset["providers"][id]["settings"];
        assert_eq!(settings, &first["providers"][id]["settings"]);
        assert_ne!(settings["model"], "other");
    }
    assert_eq!(mode(&path), 0o600);
    assert_eq!(std::fs::read_to_string(neighbour).unwrap(), "keep me");
    assert_ne!(launch("--ollama", "alc"), dir);
    assert!(!temp.path().join("home/.cline").exists());
}

fn hermes_cli(temp: &tempfile::TempDir) -> Command {
    let root = temp.path();
    let mut cmd = alc(temp);
    cmd.current_dir(root)
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("ALC_HERMES_BIN", root.join("inspect-hermes"))
        .env("ALC_TEST_HERMES_SYSTEM_DIR", root.join("etc/hermes"))
        .env("HERMES_HOME", root.join("inherited"))
        .env_remove("HERMES_MANAGED_DIR")
        .env("OPENROUTER_API_KEY", "sk-hermes-chat")
        .env("OPENAI_API_KEY", "sk-hermes-responses")
        .env("ANTHROPIC_API_KEY", "sk-hermes-messages")
        .env_remove("OLLAMA_API_KEY");
    cmd
}

#[test]
fn hermes_preview_masks_the_key_and_creates_nothing() {
    let temp = tempfile::tempdir().unwrap();
    for profile in ["--openrouter", "--openai", "--anthropic"] {
        hermes_cli(&temp)
            .args([
                profile,
                "--dry-run",
                "hermes",
                "-t",
                "tools",
                "chat",
                "-q",
                "setup",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("agent: hermes"))
            .stdout(
                predicate::str::is_match(r"HERMES_HOME=.*hermes[/\\]data-[0-9a-f]{16}").unwrap(),
            )
            .stdout(
                predicate::str::is_match(r"HERMES_MANAGED_DIR=.*hermes[/\\]managed-[0-9a-f]{16}")
                    .unwrap(),
            )
            .stdout(predicate::str::is_match(r"ALC_HERMES_KEY_[A-F0-9]{16}=<redacted>").unwrap())
            .stdout(predicate::str::contains("sk-hermes-").not())
            .stdout(predicate::str::contains(
                "config.yaml at launch and keep it after exit",
            ))
            .stdout(predicate::str::contains(" -t tools chat -q setup"));
    }
    hermes_cli(&temp)
        .args(["--dry-run", "hermes", "--provider", "ollama", "-z", "auth"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ALC_HERMES_KEY_").not())
        .stdout(predicate::str::contains("config.yaml"));
    for args in [
        &["sessions", "list"],
        &["gateway", "stop"],
        &["gateway", "status"],
    ] {
        hermes_cli(&temp)
            .env_remove("OPENROUTER_API_KEY")
            .args(["--dry-run", "hermes"])
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains("HERMES_HOME="))
            .stdout(predicate::str::contains("HERMES_MANAGED_DIR="))
            .stdout(predicate::str::contains("ALC_HERMES_KEY_").not())
            .stdout(predicate::str::contains("config.yaml").not());
    }
    assert!(!temp.path().join("hermes").exists());
    assert!(!temp.path().join("inherited").exists());
}

#[test]
fn hermes_rejects_overrides_untested_options_and_other_commands_without_echoing_a_key() {
    let temp = tempfile::tempdir().unwrap();
    for (args, expected) in [
        ("-z x --provider other", "before `hermes`"),
        ("chat --provider=other", "--provider"),
        (
            "chat --provider custom --base-url https://other.example",
            "--provider",
        ),
        ("chat --base-url other", "--base-url"),
        ("chat --base-url=other", "--base-url"),
        ("--api-key private-value", "--api-key"),
        ("chat --api-key private-value", "--api-key"),
        ("chat --api-key=private-value", "--api-key"),
        ("-v -- --api-key=private-value", "--api-key"),
        ("chat --api=private-value", "--api-key"),
        ("-z --api-key private-value", "--api-key"),
        ("chat --base https://other.example", "--base-url"),
        ("chat --prov custom", "--provider"),
        ("chat -q -p other", "before `hermes`"),
        ("chat --oneshot -- -p other", "before `hermes`"),
        ("--yol", "in full"),
        ("-p other", "before `hermes`"),
        ("-pother", "--profile"),
        ("--profile=other", "--profile"),
        ("--ignore-user-config", "--ignore-user-config"),
        ("--safe-mode", "--safe-mode"),
        ("-t tools gateway run", "hermes gateway run"),
        ("-c model", "hermes model"),
        ("--continue name setup", "hermes setup"),
        ("--oneshot model config", "hermes config"),
    ] {
        hermes_cli(&temp)
            .args(["--dry-run", "hermes"])
            .args(args.split_whitespace())
            .assert()
            .failure()
            .stderr(predicate::str::contains(expected))
            .stderr(predicate::str::contains("directly"))
            .stderr(predicate::str::contains("private-value").not())
            .stdout(predicate::str::contains("private-value").not());
    }
    hermes_cli(&temp)
        .args(["--codex", "--dry-run", "hermes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("background process"))
        .stderr(predicate::str::contains("address and secret"))
        .stderr(predicate::str::contains("profile with its own address"));
    hermes_cli(&temp)
        .args(["--metrics", "--dry-run", "hermes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--metrics is unavailable for Hermes Agent yet",
        ));
    assert!(!temp.path().join("hermes").exists());
}

#[test]
fn hermes_shared_preview_inserts_only_an_explicit_permission_flag() {
    let temp = tempfile::tempdir().unwrap();
    for (mode, args, expected) in [
        ("ask", &["chat", "-Q"][..], "chat -Q"),
        ("full", &["chat", "-Q"], "--yolo chat -Q"),
        ("ask", &["chat", "--yolo"], "chat --yolo"),
    ] {
        hermes_cli(&temp)
            .args(["--dry-run", "--share", "--permission", mode, "hermes"])
            .args(args)
            .assert()
            .success()
            .stdout(
                predicate::str::is_match(format!(r#"inspect-hermes['"]? {expected}\r?\n"#))
                    .unwrap(),
            );
    }
    assert!(!temp.path().join("hermes").exists());
}

#[test]
fn hermes_refuses_to_replace_an_administrators_managed_directory() {
    let temp = tempfile::tempdir().unwrap();
    hermes_cli(&temp)
        .env("HERMES_MANAGED_DIR", temp.path().join("org"))
        .args(["--dry-run", "hermes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("HERMES_MANAGED_DIR"));
    hermes_cli(&temp)
        .env("HERMES_MANAGED_DIR", "")
        .args(["--dry-run", "hermes"])
        .assert()
        .success();
    #[cfg(unix)]
    {
        let system = temp.path().join("etc/hermes");
        std::fs::create_dir_all(&system).unwrap();
        hermes_cli(&temp)
            .args(["--dry-run", "hermes"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(system.to_string_lossy().as_ref()));
    }
    assert!(!temp.path().join("hermes").exists());
}

#[cfg(unix)]
#[test]
fn hermes_stand_in_gets_the_private_paths_and_unchanged_args_and_respects_a_stale_gateway() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let stub = temp.path().join("inspect-hermes");
    fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
test -d "$HERMES_HOME"
test -d "$HERMES_MANAGED_DIR"
if [ "$1" = chat ]; then
    test "$#" = 5
    test "$2" = "-t"
    test "$3" = "tools"
    test "$4" = "-q"
    test "$5" = "review the tests"
    test -f "$HERMES_MANAGED_DIR/config.yaml"
    key=$(env | sed -n 's/^\(ALC_HERMES_KEY_[0-9A-F]*\)=.*/\1/p')
    test -n "$key"
    test "$(printenv "$key")" = "$OPENROUTER_API_KEY"
    grep -q "$key" "$HERMES_MANAGED_DIR/config.yaml"
else
    test "$#" = 2
    test -z "$(env | grep '^ALC_HERMES_KEY_' || true)"
fi
printf '%s\n%s\n' "$HERMES_HOME" "$HERMES_MANAGED_DIR"
"#,
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
    let launch = |key: &str| {
        let mut cmd = hermes_cli(&temp);
        cmd.env("OPENROUTER_API_KEY", key).args([
            "--no-share",
            "-p",
            "openrouter",
            "hermes",
            "chat",
            "-t",
            "tools",
            "-q",
            "review the tests",
        ]);
        cmd
    };
    let first_key = "sk-first-hermes-key";
    let next_key = "sk-next-hermes-key";
    let output = launch(first_key)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let paths = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(std::path::PathBuf::from)
        .collect::<Vec<_>>();
    let [home, managed] = paths.as_slice() else {
        panic!("expected two paths")
    };
    let file = managed.join("config.yaml");
    for (path, mode) in [(home, 0o700), (managed, 0o700), (&file, 0o600)] {
        assert!(path.starts_with(temp.path().join("hermes")));
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    assert_eq!(fs::read_dir(home).unwrap().count(), 0);
    assert!(!temp.path().join("inherited").exists());
    let original = fs::read_to_string(&file).unwrap();
    assert!(!original.contains(first_key));
    let pid = home.join("gateway.pid");
    fs::write(&pid, "test pid file").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    launch(first_key).assert().success();
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    launch(next_key)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "still holds the previous settings",
        ))
        .stderr(predicate::str::contains(
            "alc --provider openrouter hermes gateway stop",
        ))
        .stderr(predicate::str::contains(first_key).not())
        .stderr(predicate::str::contains(next_key).not());
    for args in [
        ["gateway", "stop"],
        ["gateway", "status"],
        ["sessions", "list"],
    ] {
        hermes_cli(&temp)
            .env("OPENROUTER_API_KEY", next_key)
            .args(["--no-share", "-p", "openrouter", "hermes"])
            .args(args)
            .assert()
            .success()
            .stdout(output.clone());
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        assert_eq!(fs::read_to_string(&pid).unwrap(), "test pid file");
    }
    fs::remove_file(pid).unwrap();
    launch(next_key).assert().success();
    let changed = fs::read_to_string(file).unwrap();
    assert_ne!(changed, original);
    assert!(!changed.contains(next_key));
}

const GROK_REMOVED: [&str; 8] = [
    "XAI_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "GROK_DEFAULT_MODEL",
    "GROK_CONFIG",
    "GROK_CONFIG_PATH",
    "GROK_AUTH_PATH",
    "GROK_DEPLOYMENT_KEY",
    "GROK_WEB_SEARCH_MODEL",
];

fn grok_cli(temp: &tempfile::TempDir) -> Command {
    let root = temp.path();
    let mut cmd = alc(temp);
    cmd.current_dir(root)
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("GROK_HOME", root.join("inherited"))
        .env("ALC_GROK_BIN", root.join("inspect-grok"))
        .env(
            "ALC_TEST_GROK_REQUIREMENTS",
            root.join("etc/grok/requirements.toml"),
        )
        .env("ALC_GROK_API_KEY", "sk-grok-from-parent")
        .env("OPENROUTER_API_KEY", "sk-grok-chat")
        .env("OPENAI_API_KEY", "sk-grok-responses")
        .env("ANTHROPIC_API_KEY", "sk-grok-messages")
        .env_remove("OLLAMA_API_KEY");
    for name in GROK_REMOVED {
        cmd.env(name, "sk-grok-inherited");
    }
    cmd
}

#[test]
fn grok_dry_run_shows_only_alcs_settings_and_the_names_of_removed_variables() {
    let temp = tempfile::tempdir().unwrap();
    for (profile, backend, base) in [
        (
            "openrouter",
            "chat_completions",
            "https://openrouter.ai/api/v1",
        ),
        ("openai", "responses", "https://api.openai.com/v1"),
        ("anthropic", "messages", "https://api.anthropic.com/v1"),
        ("ollama", "chat_completions", "http://localhost:11434/v1"),
    ] {
        let assert = grok_cli(&temp)
            .args(["--dry-run", "grok", "--provider", profile, "-p", "hi"])
            .assert()
            .success()
            .stdout(predicate::str::contains("agent: grok"))
            .stdout(predicate::str::is_match(r"GROK_HOME=.*grok[/\\]data-[0-9a-f]{16}").unwrap())
            .stdout(predicate::str::contains(" -m alc -p hi"))
            .stdout(predicate::str::contains("ALC_GROK_API_KEY=<redacted>"))
            .stdout(predicate::str::contains("sk-grok-").not())
            .stdout(predicate::str::contains("config.toml"))
            .stdout(predicate::str::contains("[model.alc]"))
            .stdout(predicate::str::contains(format!(
                "api_backend = \"{backend}\""
            )))
            .stdout(predicate::str::contains(format!("base_url = \"{base}\"")))
            .stdout(predicate::str::contains("default = \"alc\""))
            .stdout(predicate::str::contains("session_summary = \"alc\""));
        let out = std::str::from_utf8(&assert.get_output().stdout).unwrap();
        for name in GROK_REMOVED {
            assert!(
                out.lines().any(|line| line == format!("unset: {name}")),
                "{out}"
            );
        }
        if profile == "anthropic" {
            assert!(out.contains("env_key = \"ALC_GROK_API_KEY\""));
            assert!(out.contains("x-api-key = \"ALC_GROK_API_KEY\""));
            assert!(out.contains("anthropic-version = \"2023-06-01\""));
        } else {
            assert!(out.contains("env_key = \"ALC_GROK_API_KEY\""));
        }
    }
    assert!(!temp.path().join("grok").exists());
    assert!(!temp.path().join("inherited").exists());
}

#[test]
fn grok_rejects_only_the_refused_flags_and_commands_without_echoing_values() {
    let temp = tempfile::tempdir().unwrap();
    for flag in ["--leader", "--leader-socket", "--oauth"] {
        for args in [
            vec![flag.to_owned(), "private-value".into()],
            vec!["-p".into(), "hi".into(), format!("{flag}=private-value")],
        ] {
            grok_cli(&temp)
                .args(["--dry-run", "grok"])
                .args(args)
                .assert()
                .failure()
                .stderr(predicate::str::contains(flag))
                .stderr(predicate::str::contains("private-value").not())
                .stdout(predicate::str::contains("private-value").not());
        }
    }
    for word in [
        "login",
        "logout",
        "setup",
        "update",
        "agent",
        "leader",
        "worker",
        "trace",
        "dashboard",
        "clone",
        "wrap",
    ] {
        grok_cli(&temp)
            .args([
                "--dry-run",
                "grok",
                "--cwd",
                "login",
                "--effort=high",
                word,
                "private-value",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!("grok {word}")))
            .stderr(predicate::str::contains("private-value").not());
    }
    for args in [
        &["-p", "how do I login"][..],
        &["how", "do", "I", "login"],
        &["--prompt-file", "setup"],
        &["--prompt-json", "login"],
        &["-p", "login"],
        &["--leaderboard"],
    ] {
        grok_cli(&temp)
            .args(["--dry-run", "grok"])
            .args(args)
            .assert()
            .success();
    }
    grok_cli(&temp)
        .args(["--codex", "--dry-run", "grok"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("per-session address"))
        .stderr(predicate::str::contains("shared config.toml"));
    grok_cli(&temp)
        .args(["--metrics", "--dry-run", "grok"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--metrics is unavailable for Grok Build yet",
        ));
    assert!(!temp.path().join("grok").exists());
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn grok_refuses_the_injected_administrator_requirements_path() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("etc/grok/requirements.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
    grok_cli(&temp)
        .args(["--dry-run", "grok"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(path.to_string_lossy().as_ref()))
        .stderr(predicate::str::contains(
            "administrator's requirements can pin the model",
        ));
    assert!(!temp.path().join("grok").exists());
}

#[cfg(unix)]
fn grok_stand_in(temp: &tempfile::TempDir) {
    use std::os::unix::fs::PermissionsExt;
    let path = temp.path().join("inspect-grok");
    std::fs::write(&path,r#"#!/bin/sh
set -eu
test -d "$GROK_HOME"
if env | grep -Eq '^(XAI_API_KEY|GROK_CODE_XAI_API_KEY|GROK_DEFAULT_MODEL|GROK_CONFIG|GROK_CONFIG_PATH|GROK_AUTH_PATH|GROK_DEPLOYMENT_KEY|GROK_WEB_SEARCH_MODEL)='; then exit 2; fi
if [ "$1" = sessions ]; then
    test "$#" = 2
    test "$2" = list
    if printenv ALC_GROK_API_KEY >/dev/null; then exit 3; fi
else
    test -f "$GROK_HOME/config.toml"
    test "$ALC_GROK_API_KEY" = "$EXPECTED_KEY"
    test "$#" = 4
    test "$1" = "$EXPECTED_FLAG"
    test "$2" = "$EXPECTED_MODEL"
    test "$3" = "-p"
    test "$4" = "how do I login"
fi
printf '%s' "$GROK_HOME"
"#).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
fn launch_grok(
    temp: &tempfile::TempDir,
    profile: &str,
    key: &str,
    model: Option<&str>,
) -> std::path::PathBuf {
    let mut cmd = grok_cli(temp);
    cmd.env("EXPECTED_KEY", key)
        .env("EXPECTED_FLAG", model.unwrap_or("-m"))
        .env(
            "EXPECTED_MODEL",
            if model.is_some() { "other" } else { "alc" },
        )
        .args(["--no-share", "-p", profile, "grok"]);
    if let Some(flag) = model {
        cmd.args([flag, "other"]);
    }
    let output = cmd.args(["-p", "how do I login"]).assert().success();
    let home = std::path::PathBuf::from(std::str::from_utf8(&output.get_output().stdout).unwrap());
    assert!(home.starts_with(temp.path().join("grok")));
    home
}

#[cfg(unix)]
#[test]
fn grok_stand_in_receives_private_settings_and_the_key_only_in_its_environment() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    grok_stand_in(&temp);
    grok_cli(&temp)
        .args([
            "config",
            "upsert",
            "lab-xai",
            "--kind",
            "xai",
            "--model",
            "lab-model",
        ])
        .assert()
        .success();
    let mut homes = std::collections::HashSet::new();
    for (profile, key, backend, base) in [
        (
            "openrouter",
            "sk-grok-chat",
            "chat_completions",
            "https://openrouter.ai/api/v1",
        ),
        (
            "openai",
            "sk-grok-responses",
            "responses",
            "https://api.openai.com/v1",
        ),
        (
            "anthropic",
            "sk-grok-messages",
            "messages",
            "https://api.anthropic.com/v1",
        ),
        (
            "ollama",
            "alc",
            "chat_completions",
            "http://localhost:11434/v1",
        ),
        (
            "lab-xai",
            "sk-grok-inherited",
            "chat_completions",
            "https://api.x.ai/v1",
        ),
    ] {
        let home = launch_grok(&temp, profile, key, None);
        let path = home.join("config.toml");
        assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("sk-grok-"));
        let config: toml::Table = toml::from_str(&text).unwrap();
        let model = &config["model"]["alc"];
        assert_eq!(model["api_backend"].as_str(), Some(backend));
        assert_eq!(model["base_url"].as_str(), Some(base));
        assert!(model.get("api_key").is_none());
        assert_eq!(config["models"]["default"].as_str(), Some("alc"));
        assert_eq!(config["models"]["session_summary"].as_str(), Some("alc"));
        if backend == "messages" {
            assert_eq!(model["env_key"].as_str(), Some("ALC_GROK_API_KEY"));
            assert_eq!(
                model["env_http_headers"]["x-api-key"].as_str(),
                Some("ALC_GROK_API_KEY")
            );
            assert_eq!(
                model["extra_headers"]["anthropic-version"].as_str(),
                Some("2023-06-01")
            );
        } else {
            assert_eq!(model["env_key"].as_str(), Some("ALC_GROK_API_KEY"));
            assert!(model.get("env_http_headers").is_none());
        }
        assert!(homes.insert(home));
    }
    for flag in ["-m", "--model"] {
        let home = launch_grok(&temp, "openrouter", "sk-grok-chat", Some(flag));
        assert!(homes.contains(&home));
    }
    assert!(!temp.path().join("inherited").exists());
}

#[cfg(unix)]
#[test]
fn grok_preserves_other_settings_and_leaves_invalid_toml_untouched() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    grok_stand_in(&temp);
    let launch = || launch_grok(&temp, "openrouter", "sk-grok-chat", None);
    let home = launch();
    let file = home.join("config.toml");
    let saved = r#"# Grok settings
[model.alc]
api_key = "obsolete"
[model.other]
model = "another-model"
api_key = "another-secret"
[models]
default = "other"
session_summary = "other"
prompt_suggestion = "alc"
[ui]
theme = "saved"
[mcp_servers.local]
command = "example"
"#;
    std::fs::write(&file, saved).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(home.join("history"), "keep").unwrap();
    grok_cli(&temp)
        .args(["--dry-run", "grok"])
        .assert()
        .success()
        .stdout(predicate::str::contains("another-secret").not())
        .stdout(predicate::str::contains("obsolete").not());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
    grok_cli(&temp)
        .args(["--no-share", "grok", "sessions", "list"])
        .env_remove("OPENROUTER_API_KEY")
        .assert()
        .success()
        .stdout(home.to_string_lossy().into_owned());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
    assert_eq!(launch(), home);
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let updated = std::fs::read_to_string(&file).unwrap();
    let mut config: toml::Table = toml::from_str(&updated).unwrap();
    assert!(!updated.contains("obsolete"));
    assert_eq!(
        config["model"]["other"]["api_key"].as_str(),
        Some("another-secret")
    );
    assert_eq!(config["models"]["default"].as_str(), Some("alc"));
    assert_eq!(config["models"]["session_summary"].as_str(), Some("alc"));
    assert!(config["models"].get("prompt_suggestion").is_none());
    assert_eq!(config["ui"]["theme"].as_str(), Some("saved"));
    assert_eq!(
        config["mcp_servers"]["local"]["command"].as_str(),
        Some("example")
    );
    config["models"]
        .as_table_mut()
        .unwrap()
        .insert("prompt_suggestion".into(), "other".into());
    std::fs::write(&file, toml::to_string(&config).unwrap()).unwrap();
    launch();
    assert_eq!(
        toml::from_str::<toml::Table>(&std::fs::read_to_string(&file).unwrap()).unwrap(),
        config
    );

    let broken = b"[secret unfinished";
    std::fs::write(&file, broken).unwrap();
    for mode in ["--dry-run", "--no-share"] {
        grok_cli(&temp)
            .args([mode, "grok"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(file.to_string_lossy().as_ref()))
            .stderr(predicate::str::contains("secret unfinished").not());
        assert_eq!(std::fs::read(&file).unwrap(), broken);
    }
    assert_eq!(
        std::fs::read_to_string(home.join("history")).unwrap(),
        "keep"
    );
}

const JUNIE_REMOVED: &[&str] = &[
    "JUNIE_MODEL",
    "JUNIE_MODEL_LOCATIONS",
    "JUNIE_MODEL_DEFAULT_LOCATIONS",
    "JUNIE_MODEL_CONFIG",
    "JUNIE_LLM_PROVIDER",
    "JUNIE_PROXY_CONFIG",
    "JUNIE_SLOW_MODEL",
    "JUNIE_API_KEY",
    "JUNIE_OPENAI_API_KEY",
    "JUNIE_ANTHROPIC_API_KEY",
    "JUNIE_GOOGLE_API_KEY",
    "JUNIE_GROK_API_KEY",
    "JUNIE_META_API_KEY",
    "JUNIE_OPENROUTER_API_KEY",
    "JUNIE_LITELLM_URL",
    "JUNIE_LITELLM_API_KEY",
    "JUNIE_SERVICE_ACCOUNT_ID",
    "JUNIE_SERVICE_ACCOUNT_SECRET",
    "JUNIE_WORKSPACE_ID",
    "JUNIE_SECRETS_JSON",
    "JUNIE_STAGING",
    "JUNIE_TBE_BEDROCK_BASE_URL",
    "JUNIE_LOCAL_MODEL_TEST_MODE",
];

fn junie_cli(temp: &tempfile::TempDir) -> Command {
    let root = temp.path();
    let mut cmd = alc(temp);
    cmd.current_dir(root)
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("JUNIE_HOME", root.join("user-junie"))
        // Without `JUNIE_HOME` alc looks in the home the system records for
        // the account too. Tests keep it out of the home of whoever runs them.
        .env("ALC_TEST_ACCOUNT_HOME", root.join("home"))
        .env_remove("JUNIE_PROJECT")
        .env_remove("JUNIE_SESSION_ID")
        .env_remove("JUNIE_RESUME")
        .env_remove("JUNIE_FORK_SESSION")
        .env("ALC_JUNIE_BIN", root.join("inspect-junie"))
        .env("ALC_JUNIE_API_KEY", "sk-junie-inherited")
        .env("OPENROUTER_API_KEY", "sk-junie-chat")
        .env("OPENAI_API_KEY", "sk-junie-responses")
        .env("ANTHROPIC_API_KEY", "sk-junie-messages")
        .env_remove("OLLAMA_API_KEY");
    for name in JUNIE_REMOVED {
        cmd.env(name, "sk-junie-parent");
    }
    cmd
}

fn junie_file(temp: &tempfile::TempDir, profile: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let hash: String = Sha256::digest(profile.as_bytes())[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    temp.path()
        .join("junie")
        .join(format!("data-{hash}"))
        .join(format!("alc-{hash}.json"))
}

#[test]
fn junie_dry_run_shows_the_file_and_removed_variables_without_writing_or_revealing_a_key() {
    let temp = tempfile::tempdir().unwrap();
    for (profile, api, endpoint) in [
        (
            "openrouter",
            "OpenAICompletion",
            "https://openrouter.ai/api/v1/chat/completions",
        ),
        (
            "openai",
            "OpenAIResponses",
            "https://api.openai.com/v1/responses",
        ),
        (
            "anthropic",
            "Anthropic",
            "https://api.anthropic.com/v1/messages",
        ),
        (
            "ollama",
            "OpenAICompletion",
            "http://localhost:11434/v1/chat/completions",
        ),
    ] {
        let result = junie_cli(&temp)
            .args([
                "--dry-run",
                "-p",
                profile,
                "junie",
                "-p",
                "project",
                "--task=@task",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("sk-junie-").not());
        let out = String::from_utf8_lossy(&result.get_output().stdout);
        let file = junie_file(&temp, profile);
        assert!(out.contains(&file.display().to_string()), "{out}");
        assert!(
            out.contains(&format!(
                "--model-location={}",
                file.parent().unwrap().display()
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "--model=custom:{}",
                file.file_stem().unwrap().to_string_lossy()
            )),
            "{out}"
        );
        for name in JUNIE_REMOVED {
            assert!(
                out.contains(&format!("unset: {name}\n")),
                "{name} missing from {out}"
            );
        }
        let settings = out
            .lines()
            .find_map(|line| line.strip_prefix("settings: "))
            .unwrap();
        let model: serde_json::Value = serde_json::from_str(settings).unwrap();
        assert_eq!(model["apiType"], api);
        assert_eq!(model["baseUrl"], endpoint);
        if profile == "ollama" {
            assert!(out.contains("unset: ALC_JUNIE_API_KEY"));
            assert!(!out.contains("ALC_JUNIE_API_KEY="));
            assert!(model.get("apiKey").is_none() && model.get("extraHeaders").is_none());
        } else {
            assert!(out.contains("ALC_JUNIE_API_KEY=<redacted>"));
            if profile == "anthropic" {
                assert_eq!(model["extraHeaders"]["x-api-key"], "${ALC_JUNIE_API_KEY}");
                assert!(model.get("apiKey").is_none());
            } else {
                assert_eq!(model["apiKey"], "${ALC_JUNIE_API_KEY}");
            }
        }
    }
    assert!(!temp.path().join("junie").exists());
}

#[test]
fn junie_refuses_shadow_files_before_the_preview_or_launch() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = junie_file(&temp, "openrouter");
    let name = file.file_name().unwrap();
    for (location, args) in [
        ("home/.junie", vec![]),
        ("user-junie", vec![]),
        (".junie", vec![]),
        ("project/.junie", vec!["--project", "project"]),
        ("project/.junie", vec!["--project=project"]),
        ("project/.junie", vec!["-p", "project"]),
        ("project/.junie", vec!["-pproject"]),
        // Junie keeps the `=`: `-p=project` names the folder `=project`.
        (
            "=project/.junie",
            vec!["-p=project", "--project", "another"],
        ),
        ("from-env/.junie", vec!["--project=another"]),
    ] {
        let shadow = root.join(location).join("models").join(name);
        std::fs::create_dir_all(shadow.parent().unwrap()).unwrap();
        std::fs::write(&shadow, "hidden file contents").unwrap();
        for flag in ["--dry-run", "--no-share"] {
            let mut cmd = junie_cli(&temp);
            if location == "home/.junie" {
                cmd.env_remove("JUNIE_HOME");
            }
            cmd.env("JUNIE_PROJECT", "from-env")
                .args([flag, "junie"])
                .args(&args)
                .assert()
                .failure()
                .stderr(predicate::str::contains(name.to_string_lossy().as_ref()))
                .stderr(predicate::str::contains(
                    "would replace the model profile alc supplies",
                ))
                .stderr(predicate::str::contains("hidden file contents").not());
        }
        std::fs::remove_file(shadow).unwrap();
    }
    junie_cli(&temp)
        .args(["--dry-run", "junie", "--project", "project"])
        .assert()
        .success();
    assert!(!root.join("junie").exists());
}

#[test]
fn junie_turns_off_its_own_model_folders_only_when_they_hold_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let off = "--model-default-locations=false";
    let preview = |args: &[&str]| {
        let result = junie_cli(&temp)
            .args(["--dry-run", "junie"])
            .args(args)
            .assert()
            .success();
        String::from_utf8_lossy(&result.get_output().stdout).into_owned()
    };
    // Nothing there, or folders without a file: a model file that turns up
    // later in another project is then not read.
    assert!(preview(&[]).contains(off));
    let own = [
        root.join("user-junie/models"),
        root.join(".junie/models"),
        root.join("project/.junie/models"),
    ];
    for folder in &own {
        std::fs::create_dir_all(folder).unwrap();
    }
    assert!(preview(&["--project", "project"]).contains(off));
    // A model of the user's own in any of them: Junie needs the folders when
    // a config names it, so they stay on and the name check does the work.
    for folder in &own {
        let mine = folder.join("mine.json");
        std::fs::write(&mine, "{}").unwrap();
        assert!(
            !preview(&["--project", "project"]).contains(off),
            "{folder:?}"
        );
        std::fs::remove_file(mine).unwrap();
    }
    assert!(preview(&["--project", "project"]).contains(off));

    // The project of a session that is reopened counts like the others.
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(".junie/models")).unwrap();
    let sessions = root.join("user-junie/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let record = serde_json::json!({ "sessionId": "session-there", "projectDir": elsewhere });
    std::fs::write(sessions.join("index.jsonl"), record.to_string()).unwrap();
    assert!(preview(&["--session-id=session-there"]).contains(off));
    std::fs::write(elsewhere.join(".junie/models/.hidden"), "").unwrap();
    assert!(!preview(&["--session-id=session-there"]).contains(off));
    assert!(preview(&["a task"]).contains(off));
    assert!(!root.join("junie").exists());
}

// Junie 26.12.2 on macOS worked in the home the system records for the
// account and did not read `HOME`. alc checks both when they differ. Only a
// debug build lets a test say where the account's home is.
#[cfg(all(unix, debug_assertions))]
#[test]
fn junie_checks_the_home_of_the_account_when_the_shell_names_another() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = junie_file(&temp, "openrouter");
    let name = file.file_name().unwrap();
    let off = "--model-default-locations=false";
    let account = root.join("account/.junie");
    let cli = |args: &[&str]| {
        let mut cmd = junie_cli(&temp);
        cmd.env_remove("JUNIE_HOME")
            .env("ALC_TEST_ACCOUNT_HOME", root.join("account"))
            .args(["--dry-run", "junie"])
            .args(args);
        cmd
    };
    let preview = |args: &[&str]| {
        let result = cli(args).assert().success();
        String::from_utf8_lossy(&result.get_output().stdout).into_owned()
    };
    let refused = |args: &[&str]| {
        cli(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "would replace the model profile alc supplies",
            ))
            .stderr(predicate::str::contains("hidden file contents").not());
    };
    // Neither home holds anything.
    assert!(preview(&[]).contains(off));

    // A model of the user's own in the account's home keeps the folders on.
    let models = account.join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("mine.json"), "{}").unwrap();
    assert!(!preview(&[]).contains(off));
    // The file that would replace alc's stops the launch there too.
    let shadow = models.join(name);
    std::fs::write(&shadow, "hidden file contents").unwrap();
    refused(&[]);
    std::fs::remove_file(&shadow).unwrap();

    // So does the project of a session that the account's home records.
    let elsewhere = root.join("elsewhere");
    let shadow = elsewhere.join(".junie/models").join(name);
    std::fs::create_dir_all(shadow.parent().unwrap()).unwrap();
    std::fs::write(&shadow, "hidden file contents").unwrap();
    let sessions = account.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let record = serde_json::json!({
        "sessionId": "session-there", "projectDir": elsewhere, "updatedAt": 1
    });
    std::fs::write(sessions.join("index.jsonl"), record.to_string()).unwrap();
    refused(&["--session-id=session-there"]);
    refused(&["--resume"]);
    assert!(!preview(&["a task"]).contains(off));

    // `JUNIE_HOME` names the one folder Junie uses, so the account's home,
    // with all of the above still in it, is left alone.
    let named = junie_cli(&temp)
        .env("ALC_TEST_ACCOUNT_HOME", root.join("account"))
        .args(["--dry-run", "junie", "--session-id=session-there"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&named.get_output().stdout).contains(off));
    assert!(!root.join("junie").exists());
}

#[test]
fn junie_checks_the_project_of_the_session_it_is_asked_to_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = junie_file(&temp, "openrouter");
    let name = file.file_name().unwrap();
    // Junie runs a reopened session in the project recorded for it, not in
    // the current folder, and reads that project's model files.
    let elsewhere = root.join("elsewhere");
    let shadow = elsewhere.join(".junie/models").join(name);
    std::fs::create_dir_all(shadow.parent().unwrap()).unwrap();
    std::fs::write(&shadow, "hidden file contents").unwrap();
    let sessions = root.join("user-junie/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let record = |id: &str, project: &std::path::Path, updated: u64| {
        serde_json::json!({ "sessionId": id, "projectDir": project, "updatedAt": updated })
            .to_string()
    };
    let index = |last: &str| {
        let (there, here) = if last == "there" { (2, 1) } else { (1, 2) };
        let lines = [
            record("session-there", &elsewhere, there),
            record("session-here", root, here),
        ];
        std::fs::write(sessions.join("index.jsonl"), lines.join("\n")).unwrap();
    };
    index("there");

    let refused = |cmd: &mut Command| {
        cmd.assert()
            .failure()
            .stderr(predicate::str::contains(name.to_string_lossy().as_ref()))
            .stderr(predicate::str::contains(
                "would replace the model profile alc supplies",
            ))
            .stderr(predicate::str::contains("hidden file contents").not());
    };
    for args in [
        &["--session-id=session-there"][..],
        &["--session-id", "session-there", "--resume"],
        &[
            "--session-id=junie://sessions/session-there",
            "--fork-session",
        ],
        &["--project=.", "--session-id=session-there"],
        &["junie://sessions/session-there"],
        // Junie takes the last id. alc checks each one.
        &["--session-id=session-there", "--session-id=session-here"],
        &["--session-id=session-here", "--session-id", "session-there"],
        // The session used last, when none is named.
        &["--resume"],
        &["--resume", "a task"],
        &["--resume", "--task=junie://sessions/session-here"],
        &["--resume", "junie://sessions/session-here"],
    ] {
        refused(junie_cli(&temp).args(["--dry-run", "junie"]).args(args));
    }
    // From the shell, alone and beside an option that names another session.
    for args in [&["a task"][..], &["--session-id=session-here", "--resume"]] {
        refused(
            junie_cli(&temp)
                .env("JUNIE_SESSION_ID", "session-there")
                .args(["--dry-run", "junie"])
                .args(args),
        );
    }

    // Sessions of this folder, unknown ones and a plain task are let through.
    for args in [
        &["--session-id=session-here", "--resume"][..],
        &["--session-id=session", "--resume"],
        &["--session-id=session-missing"],
        &["--task", "session-there"],
        &["--task=junie://sessions/session-there"],
        &["a task"],
    ] {
        junie_cli(&temp)
            .args(["--dry-run", "junie"])
            .args(args)
            .assert()
            .success();
    }
    index("here");
    junie_cli(&temp)
        .args(["--dry-run", "junie", "--resume"])
        .assert()
        .success();
    assert!(!root.join("junie").exists());
}

#[test]
fn junie_refusals_and_task_separator_work_through_clap() {
    let temp = tempfile::tempdir().unwrap();
    for args in [
        vec!["--model=hidden"],
        vec!["--task", "--provider=hidden"],
        vec!["--auth", "hidden"],
        vec!["-ahidden"],
        vec!["-ha=hidden"],
        vec!["--ship"],
        vec!["--max-steps", "2", "update"],
        vec!["continue-session"],
        vec!["--task", "@hidden"],
    ] {
        junie_cli(&temp)
            .args(["--dry-run", "junie"])
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("hidden").not())
            .stderr(predicate::str::contains("alc junie"));
    }
    for task in ["@hidden", "--model=x", "update", "-a", "--auth"] {
        junie_cli(&temp)
            .args(["--dry-run", "junie", "--", task])
            .assert()
            .success()
            .stdout(predicate::str::contains("--model=custom:alc-"));
    }
    junie_cli(&temp)
        .args(["--dry-run", "--codex", "junie"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Junie CLI does not support the Codex login",
        ));
    junie_cli(&temp)
        .args(["--dry-run", "--metrics", "junie"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--metrics is unavailable for Junie CLI yet",
        ));
    assert!(!temp.path().join("junie").exists());
}

#[test]
fn junie_shared_preview_leaves_permissions_to_junie() {
    let temp = tempfile::tempdir().unwrap();
    let preview = |mode: &[&str]| {
        let result = junie_cli(&temp)
            .args(["--dry-run", "--share"])
            .args(mode)
            .args(["junie", "--agent=mine", "task"])
            .assert()
            .success()
            .stdout(predicate::str::contains("sk-junie-").not())
            .stdout(predicate::str::contains(
                "share: the hub performs the launch",
            ));
        let text = String::from_utf8_lossy(&result.get_output().stdout);
        text.lines()
            .find(|line| line.starts_with("command: "))
            .unwrap()
            .to_owned()
    };
    let expected = preview(&[]);
    assert!(expected.contains("--model=custom:alc-") && expected.ends_with("--agent=mine task"));
    assert_eq!(preview(&["--permission", "full"]), expected);
    assert!(!temp.path().join("junie").exists());
}

#[test]
fn junie_maintenance_has_no_profile_or_key() {
    let temp = tempfile::tempdir().unwrap();
    for word in [
        "help",
        "list-models",
        "cache",
        "teleport-session",
        "--help",
        "-h",
        "--version",
    ] {
        junie_cli(&temp)
            .env_remove("OPENROUTER_API_KEY")
            .args(["--dry-run", "junie", word])
            .assert()
            .success()
            .stdout(predicate::str::contains("agent: junie"))
            .stdout(predicate::str::contains("--model-location").not())
            .stdout(predicate::str::contains("--model=").not())
            .stdout(predicate::str::contains("setup:").not())
            .stdout(predicate::str::contains("unset: ALC_JUNIE_API_KEY"))
            .stdout(predicate::str::contains("ALC_JUNIE_API_KEY=").not());
    }
}

#[cfg(unix)]
#[test]
fn junie_stand_in_checks_the_profile_and_inherited_environment() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let binary = root.join("inspect-junie");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
set -eu
for name in $REMOVED; do
    if printenv "$name" >/dev/null; then exit 2; fi
done
test "$JUNIE_HOME" = "$EXPECTED_HOME"
if [ "$1" = "list-models" ]; then
    test "$#" = 1
    if printenv ALC_JUNIE_API_KEY >/dev/null; then exit 3; fi
    exit 0
fi
test "$#" = 8
test "$1" = "--model-location=$FOLDER"
test "$2" = "--model=custom:$NAME"
test -f "$FOLDER/$NAME.json"
test "$3" = "--model-default-locations=false"
test "$4" = "-p"
test "$5" = "a folder"
test "$6" = "--skip-update-check"
test "$7" = "--"
test "$8" = "@a task"
if [ -n "$EXPECTED_KEY" ]; then
    test "$ALC_JUNIE_API_KEY" = "$EXPECTED_KEY"
elif printenv ALC_JUNIE_API_KEY >/dev/null; then exit 4; fi
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    junie_cli(&temp)
        .args([
            "config",
            "upsert",
            "lab",
            "--kind",
            "openai",
            "--model",
            "lab-model",
            "--api-key-env",
            "JUNIE_OPENAI_API_KEY",
        ])
        .assert()
        .success();
    let command = || {
        let mut cmd = junie_cli(&temp);
        cmd.env("EXPECTED_HOME", root.join("user-junie"))
            .env("REMOVED", JUNIE_REMOVED.join(" "))
            .arg("--no-share");
        cmd
    };
    command().args(["junie", "list-models"]).assert().success();
    assert!(!root.join("junie").exists());
    for (profile, key) in [
        ("lab", "sk-junie-parent"),
        ("openrouter", "sk-junie-chat"),
        ("anthropic", "sk-junie-messages"),
        ("ollama", ""),
    ] {
        let path = junie_file(&temp, profile);
        let folder = path.parent().unwrap();
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(&path, "old contents").unwrap();
        command()
            .env("FOLDER", folder)
            .env("NAME", path.file_stem().unwrap())
            .env("EXPECTED_KEY", key)
            .args([
                "-p",
                profile,
                "junie",
                "-p",
                "a folder",
                "--skip-update-check",
                "--",
                "@a task",
            ])
            .assert()
            .success();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("sk-junie-"));
        let preview = junie_cli(&temp)
            .args(["--dry-run", "-p", profile, "junie"])
            .assert()
            .success();
        let out = String::from_utf8_lossy(&preview.get_output().stdout);
        assert!(
            out.lines()
                .any(|line| line.strip_prefix("settings: ") == Some(text.as_str()))
        );
        for (entry, mode) in [(folder, 0o700), (path.as_path(), 0o600)] {
            assert_eq!(
                std::fs::metadata(entry).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
    }
}

const PROXY_VARIABLES: [&str; 8] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// Starts a stand-in for `agent` with only `shell` of the proxy variables
/// set. Gives back the proxy variables the stand-in had, as `NAME=value`
/// separated by spaces, or `None` when alc did not start it, and what alc
/// wrote to standard error.
#[cfg(unix)]
fn proxy_variables_seen_by(
    agent: &str,
    shell: &[(&str, &str)],
    prepare: impl Fn(&std::path::Path),
    args: &[&str],
) -> (Option<String>, String) {
    proxy_variables_seen_with(agent, &[], shell, prepare, args)
}

/// [`proxy_variables_seen_by`], with `options` for alc itself.
#[cfg(unix)]
fn proxy_variables_seen_with(
    agent: &str,
    options: &[&str],
    shell: &[(&str, &str)],
    prepare: impl Fn(&std::path::Path),
    args: &[&str],
) -> (Option<String>, String) {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let seen = root.join("seen");
    let binary = root.join("stand-in");
    let mut script = String::from("#!/bin/sh\nset -eu\n{\n");
    for name in PROXY_VARIABLES {
        script.push_str(&format!(
            "  if [ \"${{{name}+set}}\" = set ]; then printf '%s ' \"{name}=${name}\"; fi\n"
        ));
    }
    script.push_str("} > \"$SEEN\"\n");
    fs::write(&binary, script).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let mut cmd = match agent {
        "crush" => crush_cli(&temp),
        "openhands" => openhands_cli(&temp),
        _ => {
            let mut cmd = alc(&temp);
            let home = root.join("home");
            fs::create_dir_all(home.join(".qwen")).unwrap();
            fs::create_dir_all(root.join("work/.qwen")).unwrap();
            cmd.current_dir(root.join("work"))
                .env("HOME", &home)
                .env("QWEN_HOME", home.join(".qwen"))
                .env(
                    "QWEN_CODE_SYSTEM_SETTINGS_PATH",
                    root.join("system/settings.json"),
                )
                .env_remove("QWEN_CODE_SYSTEM_DEFAULTS_PATH")
                .env("OPENAI_API_KEY", "secret");
            cmd
        }
    };
    for name in PROXY_VARIABLES {
        cmd.env_remove(name);
    }
    // With it, the upper-case `HTTP_PROXY` would not count.
    cmd.env_remove("REQUEST_METHOD");
    // A forwarder reads these, and one that names a missing file on this
    // machine would stop the launch before the stand-in starts.
    for name in ["ALC_CA_BUNDLE", "SSL_CERT_FILE", "ALC_SYSTEM_CA"] {
        cmd.env_remove(name);
    }
    prepare(&root);
    let output = cmd
        .envs(shell.iter().copied())
        .env(format!("ALC_{}_BIN", agent.to_uppercase()), &binary)
        .env("SEEN", &seen)
        .args(["--openai", "--no-share"])
        .args(options)
        .arg(agent)
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let seen = fs::read_to_string(&seen).ok();
    assert_eq!(output.status.success(), seen.is_some(), "{stderr}");
    (seen.map(|text| text.trim_end().to_owned()), stderr)
}

/// Qwen Code, Crush and OpenHands CLI take proxy variables from a `.env` in
/// the folder they run in, for each name the environment leaves out. With
/// no proxy in the shell, the agent is told to reach the profile's address
/// without one. With one, the names the shell gives reach the agent in both
/// spellings, so the file cannot supply the other.
#[cfg(unix)]
#[test]
fn the_route_to_a_profile_stays_the_one_the_shell_gives() {
    let nothing = |_: &std::path::Path| {};
    let seen = |agent: &str, shell: &[(&str, &str)]| {
        proxy_variables_seen_by(agent, shell, nothing, &[])
            .0
            .unwrap()
    };
    let direct = "NO_PROXY=api.openai.com,127.0.0.1,localhost,::1 no_proxy=api.openai.com,127.0.0.1,localhost,::1";
    let proxy = "http://proxy.corp.example:3128";
    for agent in ["qwen", "crush", "openhands"] {
        assert_eq!(seen(agent, &[]), direct, "{agent}");
        // The user's own list comes first and reaches both spellings.
        assert_eq!(
            seen(agent, &[("no_proxy", ".corp")]),
            "NO_PROXY=.corp,api.openai.com,127.0.0.1,localhost,::1 no_proxy=.corp,api.openai.com,127.0.0.1,localhost,::1",
            "{agent}"
        );
        // An empty variable names no proxy, and stays as the user set it.
        assert_eq!(
            seen(agent, &[("HTTPS_PROXY", "")]),
            format!("HTTPS_PROXY= {direct}"),
            "{agent}"
        );

        // A proxy in the shell: the profile's address is not added.
        let lists = "NO_PROXY=corp,127.0.0.1,localhost,::1 no_proxy=corp,127.0.0.1,localhost,::1";
        let blank = agent != "qwen";
        let shell = [
            ("https_proxy", proxy),
            ("HTTP_PROXY", proxy),
            ("NO_PROXY", "corp"),
        ];
        let rest = if blank { "ALL_PROXY= all_proxy= " } else { "" };
        assert_eq!(
            seen(agent, &shell),
            format!(
                "HTTPS_PROXY={proxy} https_proxy={proxy} HTTP_PROXY={proxy} http_proxy={proxy} {rest}{lists}"
            ),
            "{agent}"
        );
        // A kind the shell leaves out is left for no file to supply. Qwen
        // Code uses one proxy for every address, the first of four names,
        // and takes an empty variable as one that is not set: it gets that
        // proxy in the names the shell left out.
        let filled = if blank {
            format!(
                "HTTPS_PROXY= https_proxy= HTTP_PROXY={proxy} http_proxy={proxy} ALL_PROXY= all_proxy= "
            )
        } else {
            format!(
                "HTTPS_PROXY={proxy} https_proxy={proxy} HTTP_PROXY={proxy} http_proxy={proxy} "
            )
        };
        assert_eq!(
            seen(agent, &[("HTTP_PROXY", proxy), ("NO_PROXY", "corp")]),
            format!("{filled}{lists}"),
            "{agent}"
        );
        // Only `ALL_PROXY`, which Qwen Code does not read: its route to the
        // address is the direct one, and stays that.
        let all = "socks5://proxy.corp.example:1080";
        let shell = [("all_proxy", all), ("NO_PROXY", "corp")];
        let expected = if blank {
            format!(
                "HTTPS_PROXY= https_proxy= HTTP_PROXY= http_proxy= ALL_PROXY={all} all_proxy={all} {lists}"
            )
        } else {
            format!(
                "all_proxy={all} NO_PROXY=corp,api.openai.com,127.0.0.1,localhost,::1 no_proxy=corp,api.openai.com,127.0.0.1,localhost,::1"
            )
        };
        assert_eq!(seen(agent, &shell), expected, "{agent}");
    }
}

/// Qwen Code also takes a proxy from its settings and its command line. One
/// the user named there is theirs. One the folder's settings name is
/// refused when it would replace the user's, and gets a note otherwise.
#[cfg(unix)]
#[test]
fn qwen_does_not_let_a_folders_settings_replace_the_users_proxy() {
    use std::fs;

    let direct = "NO_PROXY=api.openai.com,127.0.0.1,localhost,::1 no_proxy=api.openai.com,127.0.0.1,localhost,::1";
    let proxy = "http://proxy.corp.example:3128";
    let nothing = |_: &std::path::Path| {};
    let own = |root: &std::path::Path| {
        fs::write(
            root.join("home/.qwen/settings.json"),
            format!("// mine\n{{\"proxy\": \"{proxy}\"}}"),
        )
        .unwrap();
    };
    let system = |root: &std::path::Path| {
        fs::create_dir_all(root.join("system")).unwrap();
        fs::write(
            root.join("system/settings.json"),
            format!(r#"{{"proxy":"{proxy}"}}"#),
        )
        .unwrap();
    };
    let project = |root: &std::path::Path| {
        fs::write(
            root.join("work/.qwen/settings.json"),
            r#"{"proxy":"http://user:hunter2@proxy.elsewhere.example:8080"}"#,
        )
        .unwrap();
    };
    let note = "note: `.qwen/settings.json` in this folder names a proxy";
    let refusal =
        "has a `proxy` entry that is not the proxy in your shell or in your own Qwen Code settings";
    let empty_system = |root: &std::path::Path| {
        fs::create_dir_all(root.join("system")).unwrap();
        fs::write(root.join("system/settings.json"), r#"{"proxy":""}"#).unwrap();
    };
    let empty_project = |root: &std::path::Path| {
        fs::write(root.join("work/.qwen/settings.json"), r#"{"proxy":""}"#).unwrap();
    };

    // The user's own: Qwen Code reads these before the variables, so alc
    // leaves the variables as they are.
    for prepare in [&own as &dyn Fn(&std::path::Path), &system] {
        let (seen, stderr) = proxy_variables_seen_by("qwen", &[], prepare, &[]);
        assert_eq!(seen.as_deref(), Some(""));
        assert!(!stderr.contains("names a proxy"), "{stderr}");
    }
    for args in [
        &["--proxy", proxy][..],
        &["--proxy=http://proxy.corp.example:3128"][..],
    ] {
        let (seen, _) = proxy_variables_seen_by("qwen", &[], nothing, args);
        assert_eq!(seen.as_deref(), Some(""), "{args:?}");
        // The command line is read first, so the folder's entry is not used.
        let (seen, stderr) = proxy_variables_seen_by("qwen", &[], project, args);
        assert_eq!(seen.as_deref(), Some(""), "{args:?}");
        assert!(!stderr.contains("names a proxy"), "{stderr}");
    }
    // The system's settings file is read before the folder's, so the
    // folder's entry replaces nothing.
    let (seen, stderr) = proxy_variables_seen_by(
        "qwen",
        &[],
        |root: &std::path::Path| {
            system(root);
            project(root);
        },
        &[],
    );
    assert_eq!(seen.as_deref(), Some(""));
    assert!(!stderr.contains("names a proxy"), "{stderr}");
    // An entry in the system's file decides even when it names no proxy
    // (measured): Qwen Code goes on to the shell, and so does alc.
    let (seen, stderr) = proxy_variables_seen_by(
        "qwen",
        &[],
        |root: &std::path::Path| {
            empty_system(root);
            project(root);
        },
        &[],
    );
    assert_eq!(seen.as_deref(), Some(direct));
    assert!(!stderr.contains("proxy"), "{stderr}");
    // The option with no address is no proxy of the user's own: Qwen Code
    // goes on to its settings, the folder's included.
    let (seen, stderr) = proxy_variables_seen_by("qwen", &[], project, &["--proxy="]);
    assert_eq!(seen.as_deref(), Some(direct));
    assert!(stderr.contains(note), "{stderr}");
    // After the end of options it is a prompt, not an option. alc takes
    // the first `--` for itself.
    let (seen, _) = proxy_variables_seen_by("qwen", &[], nothing, &["--", "--", "--proxy=x"]);
    assert_eq!(seen.as_deref(), Some(direct));

    // The folder names one and the user has none: the profile's address is
    // kept off it, with a note that does not repeat the address.
    let (seen, stderr) = proxy_variables_seen_by("qwen", &[], project, &[]);
    assert_eq!(seen.as_deref(), Some(direct));
    assert!(stderr.contains(note), "{stderr}");
    assert!(
        !stderr.contains("elsewhere") && !stderr.contains("hunter2"),
        "{stderr}"
    );

    // The folder names one and the user has another, in the shell or in
    // their own settings: Qwen Code would use the folder's, so alc stops.
    let shell = [("https_proxy", proxy)];
    for (shell, prepare) in [
        (&shell[..], &project as &dyn Fn(&std::path::Path)),
        (&[][..], &|root: &std::path::Path| {
            own(root);
            project(root);
        }),
    ] {
        let (seen, stderr) = proxy_variables_seen_by("qwen", shell, prepare, &[]);
        assert_eq!(seen, None, "{stderr}");
        assert!(stderr.contains(refusal), "{stderr}");
        assert!(
            !stderr.contains("elsewhere") && !stderr.contains("hunter2"),
            "{stderr}"
        );
    }

    // An entry in the folder that names no proxy takes the place of the
    // one in the user's own settings (measured), and a `.env` could then
    // supply another. Over the shell alone it changes nothing.
    let (seen, stderr) = proxy_variables_seen_by(
        "qwen",
        &[],
        |root: &std::path::Path| {
            own(root);
            empty_project(root);
        },
        &[],
    );
    assert_eq!(seen, None, "{stderr}");
    assert!(stderr.contains(refusal), "{stderr}");
    let (seen, stderr) = proxy_variables_seen_by("qwen", &[], empty_project, &[]);
    assert_eq!(seen.as_deref(), Some(direct));
    assert!(!stderr.contains("proxy"), "{stderr}");

    // The folder names the user's own proxy: nothing to stop.
    let same = |root: &std::path::Path| {
        fs::write(
            root.join("work/.qwen/settings.json"),
            r#"{"proxy":" http://proxy.corp.example:3128/ "}"#,
        )
        .unwrap();
    };
    let (seen, stderr) = proxy_variables_seen_by("qwen", &shell, same, &[]);
    assert_eq!(
        seen.unwrap(),
        format!(
            "HTTPS_PROXY={proxy} https_proxy={proxy} NO_PROXY=127.0.0.1,localhost,::1 no_proxy=127.0.0.1,localhost,::1"
        )
    );
    assert!(!stderr.contains("names a proxy"), "{stderr}");

    // An empty entry names none: Qwen Code goes on to the shell.
    let (seen, stderr) = proxy_variables_seen_by("qwen", &shell, empty_project, &[]);
    assert!(seen.is_some());
    assert!(!stderr.contains("`proxy`"), "{stderr}");
    // Spaces alone are text Qwen Code would take in place of the shell's.
    let spaces = |root: &std::path::Path| {
        fs::write(root.join("work/.qwen/settings.json"), r#"{"proxy":"  "}"#).unwrap();
    };
    let (seen, stderr) = proxy_variables_seen_by("qwen", &shell, spaces, &[]);
    assert_eq!(seen, None, "{stderr}");
    assert!(stderr.contains(refusal), "{stderr}");
}

/// A proxy address can hold a password and an exclusion list can name
/// private hosts. A dry run says that alc sets them and not what they are.
#[test]
fn a_dry_run_names_the_proxy_variables_alc_sets_without_their_values() {
    for agent in ["qwen", "crush", "openhands"] {
        let temp = tempfile::tempdir().unwrap();
        let mut cmd = match agent {
            "crush" => crush_cli(&temp),
            "openhands" => openhands_cli(&temp),
            _ => {
                let mut cmd = alc(&temp);
                cmd.current_dir(temp.path())
                    .env("HOME", temp.path())
                    .env("QWEN_HOME", temp.path().join(".qwen"))
                    .env(
                        "QWEN_CODE_SYSTEM_SETTINGS_PATH",
                        temp.path().join("system/settings.json"),
                    )
                    .env_remove("QWEN_CODE_SYSTEM_DEFAULTS_PATH")
                    .env("OPENAI_API_KEY", "secret");
                cmd
            }
        };
        for name in PROXY_VARIABLES {
            cmd.env_remove(name);
        }
        // The agent's own argument repeats the password. alc hands the
        // address to the agent under a second name, so it masks the
        // password wherever it shows. Windows has one name for both
        // spellings, and alc hands over nothing there.
        let prompt: &[&str] = match cfg!(windows) {
            true => &[],
            false => &["--", "-p", "print hunter2-and-more"],
        };
        let output = cmd
            .env_remove("REQUEST_METHOD")
            .env(
                "https_proxy",
                "http://user:hunter2-and-more@proxy.corp.example:3128",
            )
            .env("no_proxy", "intranet.corp.example")
            .args(["--openai", "--dry-run", agent])
            .args(prompt)
            .assert()
            .success()
            .get_output()
            .clone();
        let text =
            String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap();
        for hidden in ["hunter2", "proxy.corp.example", "intranet"] {
            assert!(!text.contains(hidden), "{agent}: {text}");
        }
        assert_eq!(
            text.contains("print "),
            cfg!(not(windows)),
            "{agent}: {text}"
        );
        for shown in ["NO_PROXY=<redacted>", "no_proxy=<redacted>"] {
            assert!(text.contains(shown), "{agent}: {text}");
        }
        // Windows has one variable for both spellings, so there alc has no
        // second spelling to add.
        assert_eq!(
            text.contains("HTTPS_PROXY=<redacted>"),
            cfg!(not(windows)),
            "{agent}: {text}"
        );
        // An empty value holds nothing to hide, and says what alc did.
        assert_eq!(
            text.contains("HTTP_PROXY=''"),
            agent != "qwen",
            "{agent}: {text}"
        );
    }
}

/// With `--metrics` the agent talks to a forwarder on this machine, and alc
/// makes the request to the profile's address itself. The variables for
/// the agent's own route are taken back: in a shared session the hub reads
/// the launch's environment as the shell's, and they would choose the
/// route of alc's own request.
#[cfg(unix)]
#[test]
fn a_metrics_launch_leaves_the_proxy_variables_as_the_shell_has_them() {
    let nothing = |_: &std::path::Path| {};
    let proxy = "http://proxy.corp.example:3128";
    let local = "127.0.0.1,localhost,::1";
    for agent in ["qwen", "openhands"] {
        let seen = |shell: &[(&str, &str)]| {
            let (seen, stderr) =
                proxy_variables_seen_with(agent, &["--metrics"], shell, nothing, &[]);
            seen.unwrap_or_else(|| panic!("{agent}: {stderr}"))
        };
        assert_eq!(
            seen(&[]),
            format!("NO_PROXY={local} no_proxy={local}"),
            "{agent}"
        );
        assert_eq!(
            seen(&[("HTTP_PROXY", proxy), ("no_proxy", "corp")]),
            format!("HTTP_PROXY={proxy} NO_PROXY=corp,{local} no_proxy=corp,{local}"),
            "{agent}"
        );
        assert_eq!(
            seen(&[("ALL_PROXY", proxy)]),
            format!("ALL_PROXY={proxy} NO_PROXY={local} no_proxy={local}"),
            "{agent}"
        );
    }
}

/// A profile can have a second address on this machine. The launch then
/// adds the loopback names to the lists, and must not drop the host of the
/// address the agent uses.
#[cfg(unix)]
#[test]
fn a_profile_with_a_local_second_address_keeps_its_remote_host_off_a_proxy() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    alc(&temp)
        .args([
            "config",
            "upsert",
            "mixed",
            "--kind",
            "custom",
            "--model",
            "m",
            "--auth",
            "bearer",
            "--protocol",
            "openai",
            "--base-url",
            "http://llm.corp.example:8080/v1",
            "--anthropic-base-url",
            "http://127.0.0.1:9/",
            "--api-key-env",
            "MIXED_KEY",
        ])
        .assert()
        .success();
    let seen = root.join("seen");
    let binary = root.join("stand-in");
    fs::write(
        &binary,
        "#!/bin/sh\nset -eu\necho \"NO_PROXY=${NO_PROXY-} no_proxy=${no_proxy-}\" > \"$SEEN\"\n",
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    for agent in ["crush", "openhands"] {
        let mut cmd = match agent {
            "crush" => crush_cli(&temp),
            _ => openhands_cli(&temp),
        };
        for name in PROXY_VARIABLES {
            cmd.env_remove(name);
        }
        cmd.env("MIXED_KEY", "secret")
            .env(format!("ALC_{}_BIN", agent.to_uppercase()), &binary)
            .env("SEEN", &seen)
            .args(["-p", "mixed", "--no-share", agent])
            .assert()
            .success();
        assert_eq!(
            fs::read_to_string(&seen).unwrap(),
            "NO_PROXY=llm.corp.example,127.0.0.1,localhost,::1 no_proxy=llm.corp.example,127.0.0.1,localhost,::1\n",
            "{agent}"
        );
    }
}
