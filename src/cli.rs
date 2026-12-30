use std::ffi::OsString;
use std::io::{self, IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::error::{ContextKind, ErrorKind};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::config::{
    Agent, AuthStyle, Config, ContextChoice, Protocol, Provider, ProviderKind, ReasoningEffort,
    Store, validate_profile_name,
};
use crate::model_catalog::{CodexSource, ModelCatalog, ModelInfo};
use crate::remote::{RemoteCommand, WebCommand};
use crate::{antigravity, doctor, launch, ollama, openai_server, remote, tui, update, usage};

#[derive(Debug, Parser)]
#[command(
    name = "alc",
    version,
    about = "Configure once, launch any coding agent with the provider you want",
    long_about = None,
    arg_required_else_help = true
)]
struct Cli {
    /// Select a provider profile by name (or by kind when it is unique).
    #[arg(short = 'p', long, global = true, value_name = "PROFILE")]
    provider: Option<String>,

    /// Shortcut for --provider codex.
    #[arg(long, global = true)]
    codex: bool,

    /// Shortcut for --provider anthropic.
    #[arg(long, global = true)]
    anthropic: bool,

    /// Shortcut for --provider openai.
    #[arg(long, global = true)]
    openai: bool,

    /// Shortcut for --provider openrouter.
    #[arg(long, global = true)]
    openrouter: bool,

    /// Shortcut for --provider ollama.
    #[arg(long, global = true)]
    ollama: bool,

    /// Shortcut for --provider vllm.
    #[arg(long, global = true)]
    vllm: bool,

    /// Shortcut for --provider llamacpp.
    #[arg(long, global = true, visible_alias = "llama-cpp")]
    llamacpp: bool,

    /// Shortcut for --provider deepseek.
    #[arg(long, global = true)]
    deepseek: bool,

    /// Shortcut for --provider moonshot.
    #[arg(long, global = true)]
    moonshot: bool,

    /// Shortcut for --provider zai.
    #[arg(long, global = true)]
    zai: bool,

    /// Shortcut for --provider minimax.
    #[arg(long, global = true)]
    minimax: bool,

    /// Shortcut for --provider groq.
    #[arg(long, global = true)]
    groq: bool,

    /// Shortcut for --provider xai.
    #[arg(long, global = true)]
    xai: bool,

    /// Shortcut for --provider google.
    #[arg(long, global = true)]
    google: bool,

    /// Shortcut for --provider mistral.
    #[arg(long, global = true)]
    mistral: bool,

    /// Shortcut for --provider alibaba.
    #[arg(long, global = true)]
    alibaba: bool,

    /// Shortcut for --provider cerebras.
    #[arg(long, global = true)]
    cerebras: bool,

    /// Shortcut for --provider together.
    #[arg(long, global = true)]
    together: bool,

    /// Shortcut for --provider fireworks.
    #[arg(long, global = true)]
    fireworks: bool,

    /// Shortcut for --provider deepinfra.
    #[arg(long, global = true)]
    deepinfra: bool,

    /// Shortcut for --provider nvidia.
    #[arg(long, global = true)]
    nvidia: bool,

    /// Shortcut for --provider huggingface.
    #[arg(long, global = true)]
    huggingface: bool,

    /// Shortcut for --provider sambanova.
    #[arg(long, global = true)]
    sambanova: bool,

    /// Shortcut for --provider antigravity.
    #[arg(long, global = true, visible_alias = "antigravity")]
    agy: bool,

    /// Print the resolved command and environment without launching it.
    #[arg(long, global = true)]
    dry_run: bool,

    /// Observe supported direct API requests through a local forwarding route.
    /// Existing Codex bridge requests are measured without this flag.
    #[arg(long, global = true)]
    metrics: bool,

    /// Mirror this session to a browser page (see `alc remote`).
    ///
    /// Must appear before the agent's own arguments; `alc share <agent> --
    /// <args>` is the unambiguous form.
    #[arg(long, global = true, env = "ALC_SHARE")]
    share: bool,

    /// Never mirror this session, whatever the configuration says.
    #[arg(long, global = true, conflicts_with = "share")]
    no_share: bool,

    /// Run the agent inside pairmux, so this terminal and the browser page
    /// can hold different sizes, with the page setting the agent's.
    ///
    /// Without it the size is this terminal's and the page scales the
    /// agent's screen to fit its window. Only applies to a shared session:
    /// without one there is only one viewer and nothing to disagree about.
    /// Needs pairmux 1.10.0 or newer (`uv tool install pairmux`). `--tmux` is
    /// its old name and still works.
    //
    // Deliberately no `env`, unlike `--share`. This flag refuses a launch
    // that is not shared, so an `ALC_MUX=1` left in a shell profile would
    // turn every ordinary `alc claude` in that shell into an error - a
    // standing preference that breaks the common case is not one worth
    // having. If it earns one later it belongs in `remote.toml`, beside
    // `auto_share`, where turning it on cannot fail an unshared run.
    #[arg(short = 't', long = "mux", alias = "tmux", global = true)]
    mux: bool,

    /// Bind the session page to this machine's network address instead of
    /// loopback, so a phone on the same Wi-Fi can reach it directly.
    ///
    /// A tunnel does not need this: `tailscale serve` and `cloudflared`
    /// both connect to loopback themselves.
    #[arg(long = "bind-lan", global = true)]
    bind_lan: bool,

    /// Name a shared session on the page, instead of `<agent>@<directory>`.
    #[arg(long, global = true, value_name = "NAME")]
    name: Option<String>,

    /// Permission mode a shared session starts in: plan, ask, auto-edit,
    /// auto, or full.
    #[arg(long, global = true, value_name = "RUNG")]
    permission: Option<String>,

    /// Override the alc config directory (also available as ALC_CONFIG_DIR).
    #[arg(long, global = true, env = "ALC_CONFIG_DIR", hide = true)]
    config_dir: Option<PathBuf>,

    /// Select a retained runtime generation, or legacy, for host management.
    #[arg(long, global = true, value_name = "GENERATION")]
    runtime: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Args)]
pub(crate) struct DoctorArgs {
    /// Print the plain report instead of opening the interactive view.
    #[arg(long)]
    pub plain: bool,

    /// Print the result as JSON, for scripts. The exit status is the same.
    #[arg(long, conflicts_with = "plain")]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the configuration TUI or use a scripting subcommand.
    ///
    /// The TUI has three screens, named across its header: provider
    /// profiles, per-agent defaults, and sharing & remote control - which is
    /// where share-by-default, the bind address and the permission ceiling
    /// live.
    Config(ConfigArgs),
    /// Check agent binaries, credentials, defaults, and compatibility.
    Doctor(DoctorArgs),
    /// Check login quota, token usage, and estimated API cost.
    Usage(usage::query::UsageOptions),
    /// Show client-observed TTFT and tokens per second for recent requests.
    Tps(usage::query::TpsOptions),
    /// Show or refresh the GPT models available through the Codex bridge, or
    /// with --agy the models the Antigravity CLI offers.
    Models(ModelsArgs),
    /// Check for and install the latest alc release.
    Update(UpdateArgs),
    /// Install a verified release payload without loading provider configuration.
    #[command(name = "__install", hide = true)]
    Install(InstallArgs),
    /// Launch a coding agent with its session mirrored to a browser.
    Share(ShareArgs),
    /// Inspect or change the remote-control settings and credentials.
    Remote(RemoteArgs),
    /// Approve a permission change a shared session asked for.
    Confirm(ConfirmArgs),
    /// Start, stop, or inspect the process that owns shared sessions.
    Hub(HubArgs),
    /// List shared sessions.
    #[command(visible_alias = "ls")]
    Sessions(SessionsArgs),
    /// Put this terminal back on a shared session.
    Attach(SessionRef),
    /// Stop a shared session.
    Kill(SessionRef),
    /// Rename a shared session's card.
    Rename(RenameArgs),
    /// Show or stop the background bridge Claude Code sessions reach the Codex
    /// login through.
    Bridge(BridgeArgs),
    /// Prints the credential a Claude Code session asks for through
    /// `apiKeyHelper`. Not for people: alc writes this into its settings files.
    #[command(name = "claude-credential", hide = true)]
    ClaudeCredential(ClaudeCredentialArgs),
    /// Launch Claude Code.
    Claude(ClaudeArgs),
    /// Launch Codex CLI.
    Codex(Passthrough),
    /// Launch OpenCode.
    Opencode(Passthrough),
    /// Launch Pi.
    Pi(Passthrough),
    /// Launch GitHub Copilot CLI.
    Copilot(Passthrough),
    /// Launch Goose.
    Goose(Passthrough),
    /// Launch Qwen Code.
    Qwen(Passthrough),
    /// Launch Kimi Code CLI.
    Kimi(Passthrough),
    /// Launch the Antigravity CLI (agy).
    Agy(Passthrough),
    /// Launch Kilo CLI.
    Kilo(Passthrough),
    /// Launch Aider.
    Aider(Passthrough),
    /// Launch Gemini CLI.
    Gemini(Passthrough),
    /// Launch Crush.
    Crush(Passthrough),
    /// Launch OpenHands CLI.
    Openhands(Passthrough),
    /// Launch Mistral Vibe.
    Vibe(Passthrough),
    /// Launch Cline CLI.
    Cline(Passthrough),
    /// Launch Hermes Agent.
    Hermes(Passthrough),
    /// Launch Grok Build.
    Grok(Passthrough),
    /// Launch Junie CLI.
    Junie(Passthrough),
    /// Serve an agent as an MCP tool other agents can call, over stdio.
    Mcp(McpArgs),
}

#[derive(Debug, Args)]
struct McpArgs {
    #[command(subcommand)]
    server: McpServer,
}

#[derive(Debug, Subcommand)]
enum McpServer {
    /// The Antigravity CLI: one tool, `agy`, that runs `agy --print` on agy's
    /// own sign-in in the working directory and returns its answer. Add it to
    /// any MCP client as a stdio server: `alc mcp agy`.
    Agy,
}

#[derive(Debug, Args)]
struct Passthrough {
    /// Arguments passed unchanged to the coding agent.
    #[arg(
        value_name = "ARGS",
        allow_hyphen_values = true,
        trailing_var_arg = true
    )]
    args: Vec<OsString>,
}

#[derive(Debug, Args)]
struct ClaudeArgs {
    /// GPT model this session starts on (for example gpt-5.6-terra).
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,

    /// Starting Codex reasoning effort: low, medium, high, xhigh, or max
    /// (ultra and persistent are native-Codex only and start at max here).
    #[arg(long, value_name = "LEVEL")]
    effort: Option<ReasoningEffort>,

    /// How much of the model's window to use: standard, or max (uses plan
    /// limits faster past the standard window).
    #[arg(long, value_name = "CHOICE")]
    context: Option<ContextChoice>,

    /// Deprecated and ignored; Claude Code now picks the model in-session.
    /// Kept so old scripts do not forward it to Claude Code, which rejects it.
    #[arg(long, hide = true)]
    no_picker: bool,

    /// Save this run's model, effort and context as the provider's defaults.
    #[arg(long)]
    save: bool,

    /// Give Claude Code the Antigravity CLI as a tool (`alc mcp agy`): it can
    /// hand agy a task, which runs on agy's own sign-in in this project.
    #[arg(long)]
    with_agy: bool,

    /// Arguments passed unchanged to Claude Code.
    #[arg(
        value_name = "ARGS",
        allow_hyphen_values = true,
        trailing_var_arg = true
    )]
    args: Vec<OsString>,
}

#[derive(Debug, Args)]
struct ShareArgs {
    /// claude, codex, opencode, pi, copilot, goose, qwen, kimi, agy, kilo, aider, gemini, crush, openhands, vibe, cline, hermes, grok, or junie.
    agent: Agent,

    /// Arguments passed unchanged to the coding agent.
    #[arg(
        value_name = "ARGS",
        allow_hyphen_values = true,
        trailing_var_arg = true
    )]
    args: Vec<OsString>,
}

#[derive(Debug, Args)]
struct HubArgs {
    #[command(subcommand)]
    command: Option<HubCommand>,
}

#[derive(Debug, Subcommand)]
enum HubCommand {
    /// Start the hub if it is not already running.
    Start(HubStartArgs),
    /// Stop the hub.
    Stop {
        /// Stop the sessions it is running too.
        #[arg(long)]
        drain: bool,
        /// Stop every running hub and every session they run; with
        /// --runtime, only that runtime's.
        #[arg(short = 'a', long)]
        all: bool,
    },
    /// Report whether a hub is running and where its page is.
    Status,
}

#[derive(Debug, Args)]
struct BridgeArgs {
    #[command(subcommand)]
    command: Option<BridgeCommand>,
}

#[derive(Debug, Subcommand)]
enum BridgeCommand {
    /// Report whether the bridge is running, where, and which alc started it.
    Status,
    /// Stop the bridge now; sessions start it again when they next need it.
    Stop,
    /// Run the bridge in this terminal. alc starts it this way itself, and it
    /// is how to see why one will not come up.
    #[command(hide = true)]
    Serve,
}

#[derive(Debug, Args)]
struct ClaudeCredentialArgs {
    /// A bridge route, `session` or `profile:<name>`, as alc wrote it.
    route: String,
}

#[derive(Debug, Args)]
struct HubStartArgs {
    /// Run in this terminal instead of detaching. Used by alc itself when
    /// it starts a hub, and useful for seeing why one will not come up.
    #[arg(long)]
    foreground: bool,
}

#[derive(Debug, Args)]
struct SessionsArgs {
    /// Print the sessions as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SessionRef {
    /// A session id, or an unambiguous prefix of one.
    id: String,
}

#[derive(Debug, Args)]
struct RenameArgs {
    /// A session id, or an unambiguous prefix of one.
    id: String,
    /// The new name.
    name: String,
}

#[derive(Debug, Args)]
struct ConfirmArgs {
    /// The ticket the page showed.
    ticket: String,
}

#[derive(Debug, Args)]
struct RemoteArgs {
    #[command(subcommand)]
    command: Option<RemoteSubcommand>,

    /// Report the resolved posture without binding a socket.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Subcommand)]
enum RemoteSubcommand {
    /// Show whether remote control is on, how it binds, and where its files live.
    Status,
    /// Allow sessions to be shared.
    On,
    /// Refuse to share sessions.
    Off,
    /// Rotate the selected runtime's tokens and report whether its hub revoked old links.
    Token(RemoteTokenArgs),
    /// Answer to another name, for a tunnel's hostname.
    ///
    /// Takes `host[:port]`, or `*.example.com` for a tunnel that mints a
    /// fresh hostname on every run.
    AllowHost {
        /// For example `box.tail1a2b.ts.net` or `*.trycloudflare.com`.
        host: String,
    },
    /// Print the link to the page, including its token.
    Url,
    /// Print the link as a QR code for a phone's camera.
    ///
    /// Only for a link a phone can reach (a LAN or tunnel address); a
    /// loopback link gets the ways to make one instead. Piped, it prints
    /// exactly what `alc remote url` does.
    Qr,
    /// Put the page on a tunnel until Ctrl-C: cloudflare (public, random
    /// hostname) or tailscale (your tailnet only).
    ///
    /// Runs the tunnel program in the foreground against this runtime's hub,
    /// which answers to the tunnel's hostname only while it runs. Nothing is
    /// added to remote.toml.
    Tunnel {
        // Not named `provider`: that is the global --provider flag's id, and
        // clap mixes the two up at runtime.
        /// cloudflare or tailscale.
        #[arg(value_name = "PROVIDER")]
        kind: TunnelKind,
    },
    /// Share every session without passing --share.
    AutoShare {
        /// on or off.
        state: OnOff,
    },
    /// The page's settings, themes and mods folder (prints it without a subcommand).
    Web {
        #[command(subcommand)]
        command: Option<WebSubcommand>,
    },
}

#[derive(Debug, Subcommand)]
enum WebSubcommand {
    /// Print the folder.
    Path,
    /// Report every problem in settings.json, themes/, layouts/ and mods/.
    Check,
    /// List installed mods and themes, and whether each mod is on.
    List,
    /// Install mods, themes and layouts from GitHub or a folder; mods arrive off.
    ///
    /// SOURCE is `owner/repo`, `owner/repo@ref`, `owner/repo/sub/folder@ref`,
    /// `https://github.com/owner/repo[/tree/<ref>/<folder>]`, or a local folder.
    Install {
        source: String,
        /// The id for a single-mod source (default: the repo or folder name).
        #[arg(long)]
        name: Option<String>,
        /// Turn the installed mods on straight away.
        #[arg(long)]
        enable: bool,
        /// Replace mods, themes and layouts that are already installed.
        #[arg(long)]
        force: bool,
    },
    /// Turn a mod on.
    Enable { id: String },
    /// Turn a mod off.
    Disable { id: String },
    /// Delete a mod and its saved state.
    Remove { id: String },
    /// Start a new mod from a template (widget, page, window, background, style, blank).
    New {
        id: String,
        /// The template to copy.
        #[arg(long, default_value = "widget")]
        template: String,
        /// A display name for mod.json.
        #[arg(long)]
        name: Option<String>,
    },
    /// List the official mods, layouts, themes and templates alc ships.
    Catalog,
    /// Install an official mod, layout or theme by id (mods arrive on).
    Add {
        id: String,
        /// Replace an installed copy.
        #[arg(long)]
        force: bool,
    },
    /// List layouts, or apply one: its mods, widgets, theme, background and terminal font.
    #[command(alias = "package")]
    Layout {
        #[command(subcommand)]
        command: Option<LayoutSubcommand>,
    },
}

#[derive(Debug, Subcommand)]
enum LayoutSubcommand {
    /// List the layouts in layouts/ (and a 2.8 packages/ folder).
    List,
    /// Make a layout the page's (installs official mods it needs).
    Apply {
        id: String,
        /// Also turn on the mods it names that were installed from elsewhere
        /// and are off. Read them first: they run with the page's link.
        #[arg(long)]
        enable_mods: bool,
    },
    /// Go back to the default page: the layout's mods off, your own theme back.
    Reset,
    /// Delete layouts/<id>.json.
    Remove { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum TunnelKind {
    Cloudflare,
    Tailscale,
}

#[derive(Debug, Args)]
struct RemoteTokenArgs {
    /// Mint fresh tokens.
    #[arg(long)]
    rotate: bool,
}

#[derive(Debug, Args)]
struct ModelsArgs {
    /// Sync the catalog from your ChatGPT account now (with --agy, ask
    /// `agy models` now).
    #[arg(long)]
    refresh: bool,

    /// Print the catalog as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct UpdateArgs {
    /// Check whether an update is available without installing it.
    #[arg(long, conflicts_with_all = ["force", "from", "download_only", "offline", "rollback"])]
    check: bool,

    /// Reinstall the selected release even when its version is current.
    #[arg(long, conflicts_with = "rollback")]
    force: bool,

    /// Apply a previously downloaded local release bundle.
    #[arg(long, value_name = "BUNDLE_DIR", conflicts_with_all = ["download_only", "rollback"])]
    from: Option<PathBuf>,

    /// Download a verified release bundle without activating it.
    #[arg(long, value_name = "BUNDLE_DIR", conflicts_with_all = ["offline", "rollback"])]
    download_only: Option<PathBuf>,

    /// Do not query GitHub; requires --from or --rollback.
    #[arg(long)]
    offline: bool,

    /// Activate a retained generation (previous, a full digest, or its short ID).
    #[arg(long, value_name = "GENERATION")]
    rollback: Option<String>,
}

#[derive(Debug, Args)]
struct InstallArgs {
    #[arg(long, value_name = "EXECUTABLE")]
    install_to: PathBuf,
    #[arg(long, value_name = "VERSION")]
    version: String,
}

#[derive(Debug, Args)]
struct ConfigArgs {
    #[command(subcommand)]
    command: Option<ConfigCommand>,
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Write the starter configuration if no config exists yet.
    Init,
    /// Print the non-secret configuration and credential status.
    Show,
    /// Print alc's configuration paths.
    Path,
    /// Create or update a provider profile without the TUI.
    Upsert(Box<UpsertArgs>),
    /// Remove a provider profile.
    Remove {
        /// Provider profile name.
        name: String,
    },
    /// Change an agent's default provider profile.
    SetDefault {
        /// claude, codex, opencode, pi, copilot, goose, qwen, kimi, agy, kilo, aider, gemini, crush, openhands, vibe, cline, hermes, grok, or junie.
        agent: Agent,
        /// Provider profile name.
        provider: String,
    },
    /// Save, replace, or clear a provider API key.
    Key(KeyArgs),
    /// Send one short request to each API a profile offers and show the answer.
    /// The provider counts it as normal use.
    Test {
        /// Provider profile name.
        name: String,
    },
}

#[derive(Debug, Args)]
struct UpsertArgs {
    /// Provider profile name.
    name: String,

    /// Provider implementation kind.
    #[arg(long)]
    kind: Option<ProviderKind>,

    /// Default model ID.
    #[arg(long)]
    model: Option<String>,

    /// Default Codex reasoning effort.
    #[arg(long, conflicts_with = "clear_effort")]
    effort: Option<ReasoningEffort>,

    /// Follow the selected model or Codex config instead of forcing an effort.
    #[arg(long)]
    clear_effort: bool,

    /// How much of a Codex or Antigravity model's window to use: standard,
    /// or max (uses plan limits faster past the standard window).
    #[arg(long, value_name = "CHOICE")]
    context: Option<ContextChoice>,

    /// Optional small/fast model ID.
    #[arg(long)]
    small_model: Option<String>,

    /// Provider base URL.
    #[arg(long)]
    base_url: Option<String>,

    /// Separate Anthropic-compatible URL used by Claude Code.
    #[arg(long)]
    anthropic_base_url: Option<String>,

    /// Wire protocol exposed by the provider.
    #[arg(long)]
    protocol: Option<Protocol>,

    /// Authentication header style.
    #[arg(long)]
    auth: Option<AuthStyle>,

    /// Environment variable that may supply the API key.
    #[arg(long)]
    api_key_env: Option<String>,

    /// Named ~/.codex/<name>.config.toml layer.
    #[arg(long)]
    codex_profile: Option<String>,

    /// Codex home holding this profile's login (absolute). Empty clears it.
    #[arg(long, value_name = "DIR")]
    codex_home: Option<String>,

    /// Claude Code config directory holding this profile's login (absolute).
    /// Empty clears it.
    #[arg(long, value_name = "DIR")]
    claude_config_dir: Option<String>,

    /// Profiles that take a bridged turn this one refuses for quota, tried in
    /// order (comma-separated). Empty clears the list.
    #[arg(long, value_name = "NAMES")]
    fallback: Option<String>,

    /// Disable this profile without deleting it.
    #[arg(long, conflicts_with = "enable")]
    disable: bool,

    /// Re-enable this profile.
    #[arg(long)]
    enable: bool,
}

#[derive(Debug, Args)]
struct KeyArgs {
    /// Provider profile name.
    provider: String,

    /// Read the key from stdin instead of a hidden prompt.
    #[arg(long, conflicts_with = "clear")]
    stdin: bool,

    /// Delete the locally saved key.
    #[arg(long)]
    clear: bool,
}

/// The commands that start no agent. The flags that say how to start one are
/// accepted there as everywhere, and left out of their help: they were some
/// eighty of the hundred lines `alc sessions --help` printed.
const STARTS_NOTHING: [&str; 13] = [
    "config", "doctor", "tps", "update", "remote", "confirm", "hub", "sessions", "attach", "kill",
    "rename", "bridge", "mcp",
];

fn parse(args: &[OsString]) -> std::result::Result<Cli, clap::Error> {
    Cli::from_arg_matches(&command().try_get_matches_from(args)?)
}

fn command() -> clap::Command {
    let whole = Cli::command();
    // `--runtime` picks which hub a command talks to.
    let launching: Vec<clap::Arg> = whole
        .get_arguments()
        .filter(|arg| arg.is_global_set() && arg.get_id() != "runtime")
        .map(|arg| arg.clone().hide(true))
        .collect();
    STARTS_NOTHING.iter().fold(whole, |whole, name| {
        whole.mut_subcommand(name, |command| {
            // `alc hub start --bind-lan` is the one that means something, and
            // a command's own flag of the same name is not the global one.
            let hidden: Vec<clap::Arg> = launching
                .iter()
                .filter(|arg| !(*name == "hub" && arg.get_id() == "bind_lan"))
                .filter(|arg| {
                    command
                        .get_arguments()
                        .all(|own| own.get_id() != arg.get_id())
                })
                .cloned()
                .collect();
            command.args(hidden)
        })
    })
}

/// What to say to `alc --share` and the like: flags, and nothing to start.
fn no_command(args: &[OsString]) -> String {
    let given = args[1..]
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "error: `alc {given}` does not say which agent to start\n\n  \
         alc {given} claude\n\n\
         `alc --help` lists the agents and the other commands."
    )
}

pub fn run() -> Result<u8> {
    let args = normalize_short_flags(std::env::args_os().collect());
    let late_p = provider_flag_after_agent(&args);
    let cli = parse(&args).unwrap_or_else(|error| {
        if error.kind() == ErrorKind::MissingSubcommand {
            eprintln!("{}", no_command(&args));
            std::process::exit(error.exit_code());
        }
        if let Some(agent) = late_p
            && error
                .get(ContextKind::InvalidArg)
                .is_some_and(|name| name.to_string().starts_with("--provider"))
        {
            let _ = error.print();
            eprintln!("\n{}", own_p_hint(agent));
            std::process::exit(error.exit_code());
        }
        error.exit()
    });
    // Decided on what clap parsed, not on dispatch's scan of the raw words:
    // a front whose installed copy is damaged runs only these two.
    crate::runtime::refuse_while_damaged(matches!(
        cli.command,
        Command::Update(_) | Command::Doctor(_)
    ))?;
    let scope = match cli.runtime.as_deref() {
        Some(scope) => crate::runtime::RuntimeScope::parse(scope)?,
        None if matches!(cli.command, Command::ClaudeCredential(_))
            || matches!(
                cli.command,
                Command::Bridge(BridgeArgs {
                    command: Some(BridgeCommand::Serve)
                })
            )
            || matches!(
                cli.command,
                Command::Hub(HubArgs {
                    command: Some(HubCommand::Start(HubStartArgs { foreground: true }))
                })
            ) =>
        {
            crate::runtime::RuntimeScope::Legacy
        }
        None => crate::runtime::generation_scope()?,
    };
    crate::runtime::initialize(scope, cli.runtime.is_some())?;
    if let Some(dir) = &cli.config_dir {
        crate::config::remember_dir(dir);
    }
    if let Command::Install(args) = &cli.command {
        return update::install_payload(&args.install_to, &args.version);
    }
    let requested_provider = provider_selector(&cli)?;
    if let Command::Update(args) = &cli.command {
        return update::run(
            args.check,
            args.force,
            args.from.as_deref(),
            args.download_only.as_deref(),
            args.offline,
            args.rollback.as_deref(),
        );
    }
    if let Command::Mcp(args) = &cli.command {
        let store = Store::load_without_credentials(cli.config_dir.clone())?;
        return match args.server {
            McpServer::Agy => crate::agy_mcp::serve(&store),
        };
    }
    match &cli.command {
        Command::Tps(args) => {
            let store = Store::load_without_credentials(cli.config_dir.clone())?;
            return usage::query::run_tps(&store.dir, &store.config, args);
        }
        Command::Usage(args) if args.offline => {
            let store = Store::load_without_credentials(cli.config_dir.clone())?;
            return usage::run_statistics(&store, requested_provider.as_deref(), args);
        }
        _ => {}
    }
    let mut store = Store::load(cli.config_dir.clone())?;
    if let (Some(agent), Some(requested)) = (late_p, requested_provider.as_deref()) {
        refuse_prompt_as_provider(&store.config, agent, requested)?;
    }
    // A bridged session killed before it could put Claude Code's default
    // model back left a record; the next ordinary command finishes the job,
    // so a plain `claude` is broken for as short a time as alc can manage.
    // One listing of a directory that is nearly always absent. Not for
    // `doctor`, which does it itself in order to report it, nor for the two
    // commands Claude Code and the bridge run on their own, unseen.
    if !matches!(
        cli.command,
        Command::Doctor(_) | Command::ClaudeCredential(_) | Command::Bridge(_)
    ) {
        let records = crate::agents::claude::default_model_records(&store.dir);
        for repair in crate::agents::claude::recover_stale_defaults(&records) {
            eprintln!(
                "alc: {} (a bridged session ended without doing it)",
                repair.describe()
            );
        }
    }
    let sharing = Sharing {
        metrics: cli.metrics,
        enabled: cli.share && !cli.no_share,
        forced_off: cli.no_share,
        lan: cli.bind_lan,
        name: cli.name.clone(),
        permission: cli.permission.clone(),
        mux: cli.mux,
    };

    match cli.command {
        Command::Config(args) => run_config(&mut store, args),
        Command::Doctor(args) if args.json => Ok(if doctor::run_json(&store)? { 0 } else { 1 }),
        Command::Doctor(args) if crate::dashboard::wanted(args.plain) => {
            doctor::run_interactive(&store)
        }
        Command::Doctor(_) => Ok(if doctor::run(&store)? { 0 } else { 1 }),
        Command::Usage(args) => usage::run_statistics(&store, requested_provider.as_deref(), &args),
        Command::Tps(_) => unreachable!("tps is handled without credentials"),
        Command::Models(args) => {
            // `--agy` is the global provider shortcut, so `alc models --agy`
            // and `alc --provider <an antigravity profile> models` both mean
            // the Antigravity list. `--provider` is resolved as a launch of
            // agy would resolve it: a profile name, or a kind with exactly
            // one profile.
            let antigravity = cli.agy
                || requested_provider.as_deref().is_some_and(|name| {
                    store
                        .config
                        .resolve(Agent::Agy, Some(name))
                        .is_ok_and(|(_, provider)| provider.kind == ProviderKind::Antigravity)
                });
            if antigravity {
                run_antigravity_models(&store, &args)
            } else {
                run_models(&store, args)
            }
        }
        Command::Update(_) => unreachable!("update is handled before config loading"),
        Command::Install(_) => unreachable!("installation is handled before config loading"),
        Command::Mcp(_) => unreachable!("MCP servers are handled before credentials are loaded"),
        Command::Remote(args) => run_remote(&store, args),
        Command::Confirm(args) => remote::confirm(&store, &args.ticket),
        Command::Hub(args) => {
            let command = match args.command {
                Some(HubCommand::Start(start)) => remote::HubCommand::Start {
                    foreground: start.foreground,
                    bind_lan: cli.bind_lan,
                },
                Some(HubCommand::Stop { drain, all }) => remote::HubCommand::Stop { drain, all },
                None | Some(HubCommand::Status) => remote::HubCommand::Status,
            };
            remote::run_hub(&store, command)
        }
        Command::Sessions(args) => {
            remote::run_hub(&store, remote::HubCommand::List { json: args.json })
        }
        Command::Attach(args) => {
            remote::run_hub(&store, remote::HubCommand::Attach { id: args.id })
        }
        Command::Kill(args) => remote::run_hub(&store, remote::HubCommand::Kill { id: args.id }),
        Command::Rename(args) => remote::run_hub(
            &store,
            remote::HubCommand::Rename {
                id: args.id,
                name: args.name,
            },
        ),
        Command::Bridge(args) => run_bridge(&store, args),
        Command::ClaudeCredential(args) => {
            // Exactly one line on stdout: Claude Code sends all of it as the key.
            println!("{}", crate::bridge_host::credential(&store, &args.route)?);
            Ok(0)
        }
        Command::Share(args) => {
            let sharing = Sharing {
                metrics: cli.metrics,
                enabled: !cli.no_share,
                forced_off: cli.no_share,
                lan: cli.bind_lan,
                name: cli.name.clone(),
                permission: cli.permission.clone(),
                mux: cli.mux,
            };
            match args.agent {
                Agent::Claude => run_claude(
                    &mut store,
                    requested_provider.as_deref(),
                    ClaudeArgs {
                        model: None,
                        effort: None,
                        context: None,
                        no_picker: false,
                        save: false,
                        with_agy: false,
                        args: args.args,
                    },
                    cli.dry_run,
                    sharing,
                ),
                agent => run_agent(
                    &store,
                    agent,
                    requested_provider.as_deref(),
                    args.args,
                    cli.dry_run,
                    sharing,
                ),
            }
        }
        Command::Claude(args) => run_claude(
            &mut store,
            requested_provider.as_deref(),
            args,
            cli.dry_run,
            sharing,
        ),
        Command::Codex(args) => run_agent(
            &store,
            Agent::Codex,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Opencode(args) => run_agent(
            &store,
            Agent::Opencode,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Pi(args) => run_agent(
            &store,
            Agent::Pi,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Copilot(args) => run_agent(
            &store,
            Agent::Copilot,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Goose(args) => run_agent(
            &store,
            Agent::Goose,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Qwen(args) => run_agent(
            &store,
            Agent::Qwen,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Kimi(args) => run_agent(
            &store,
            Agent::Kimi,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Agy(args) => run_agent(
            &store,
            Agent::Agy,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Kilo(args) => run_agent(
            &store,
            Agent::Kilo,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Aider(args) => run_agent(
            &store,
            Agent::Aider,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Gemini(args) => run_agent(
            &store,
            Agent::Gemini,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Crush(args) => run_agent(
            &store,
            Agent::Crush,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Openhands(args) => run_agent(
            &store,
            Agent::Openhands,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Vibe(args) => run_agent(
            &store,
            Agent::Vibe,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Cline(args) => run_agent(
            &store,
            Agent::Cline,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Hermes(args) => run_agent(
            &store,
            Agent::Hermes,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Grok(args) => run_agent(
            &store,
            Agent::Grok,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
        Command::Junie(args) => run_agent(
            &store,
            Agent::Junie,
            requested_provider.as_deref(),
            args.args,
            cli.dry_run,
            sharing,
        ),
    }
}

/// Global options that take a value, so the word after one is not mistaken
/// for the subcommand.
const VALUED_GLOBALS: [&str; 6] = [
    "-p",
    "--provider",
    "--name",
    "--permission",
    "--runtime",
    "--config-dir",
];

/// Where the command is in the raw arguments, looking past `share`, and
/// whether `share` was there.
fn command_index(args: &[OsString]) -> Option<(usize, bool)> {
    let mut index = 1;
    let mut share = false;
    loop {
        let arg = args.get(index)?.to_str()?;
        if arg == "--" {
            return None;
        } else if VALUED_GLOBALS.contains(&arg) {
            index += 2;
        } else if arg == "share" && !share {
            share = true;
            index += 1;
        } else if arg.starts_with('-') {
            index += 1;
        } else {
            return Some((index, share));
        }
    }
}

/// The agent, when a `-p` that alc reads as `--provider` follows its name.
/// Most agents have a `-p` of their own.
fn provider_flag_after_agent(args: &[OsString]) -> Option<Agent> {
    let (index, _) = command_index(args)?;
    let agent = args[index].to_str()?.parse().ok()?;
    args[index + 1..]
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg.as_encoded_bytes().starts_with(b"-p"))
        .then_some(agent)
}

fn own_p_hint(agent: Agent) -> String {
    format!(
        "After the agent name, `-p` still chooses alc's provider. To give {agent} its own `-p`, \
         put `--` right after the name: `alc {agent} -- -p ...`"
    )
}

/// `alc claude -p "a prompt"` reads the prompt as a provider. It says so
/// rather than guess, as a mistyped profile must not become a prompt.
fn refuse_prompt_as_provider(config: &Config, agent: Agent, requested: &str) -> Result<()> {
    if config.providers.contains_key(requested) || requested.parse::<ProviderKind>().is_ok() {
        return Ok(());
    }
    let hint = own_p_hint(agent);
    if validate_profile_name(requested).is_err() || requested.starts_with('-') {
        bail!("`-p` was not followed by a provider profile. {hint}");
    }
    match config.resolve(agent, Some(requested)) {
        Err(error) => bail!("{error}.\n{hint}"),
        Ok(_) => Ok(()),
    }
}

/// Resolve short flags whose meaning depends on the command. Anything
/// after an explicit `--` already belongs to the agent.
fn normalize_short_flags(mut args: Vec<OsString>) -> Vec<OsString> {
    let Some((index, share)) = command_index(&args) else {
        return args;
    };
    let command = args[index].to_str().unwrap_or_default();
    // After the agent name, OpenHands uses -t for tasks, Vibe uses -p
    // for prompts, Junie uses -p for projects, and Cline, Hermes and Grok
    // own both. The long --provider stays alc's while clap parses globals.
    let shortcuts: &[&[u8]] = match command {
        "openhands" => &[b"-t"],
        "vibe" => &[b"-p"],
        "junie" => &[b"-p", b"-h"],
        "cline" | "hermes" | "grok" => &[b"-p", b"-t"],
        _ => &[],
    };
    if !shortcuts.is_empty() {
        if let Some(offset) = args[index + 1..]
            .iter()
            // Junie needs a literal -- even before the first task. Otherwise
            // clap consumes it and Junie expands a task starting with @.
            .take_while(|arg| command == "junie" || *arg != "--")
            .position(|arg| {
                let bytes = arg.as_encoded_bytes();
                shortcuts.iter().any(|flag| bytes.starts_with(flag))
                    || (command == "junie" && matches!(bytes, b"--" | b"--help" | b"--version"))
            })
        {
            let at = index + 1 + offset;
            // Once a passthrough argument has appeared, clap preserves
            // even a literal `--`. Only insert one while it still parses
            // global flags (e.g. `alc openhands --openai -t task`).
            if offset == 0
                || Cli::try_parse_from(&args[..at]).is_ok_and(|cli| match cli.command {
                    Command::Openhands(opts)
                    | Command::Vibe(opts)
                    | Command::Cline(opts)
                    | Command::Hermes(opts)
                    | Command::Grok(opts)
                    | Command::Junie(opts) => opts.args.is_empty(),
                    Command::Share(opts) => opts.args.is_empty(),
                    _ => false,
                })
            {
                args.insert(at, "--".into());
            }
        }
        return args;
    }
    // Clap has no two-letter short flags.
    if share || !matches!(command, "usage" | "tps") {
        return args;
    }
    for arg in &mut args[index + 1..] {
        if arg == "--" {
            break;
        }
        if arg == "-nt" {
            *arg = OsString::from("--no-tui");
        }
    }
    args
}

fn provider_selector(cli: &Cli) -> Result<Option<String>> {
    let shortcuts = [
        (cli.codex, "codex"),
        (cli.anthropic, "anthropic"),
        (cli.openai, "openai"),
        (cli.openrouter, "openrouter"),
        (cli.ollama, "ollama"),
        (cli.vllm, "vllm"),
        (cli.llamacpp, "llamacpp"),
        (cli.deepseek, "deepseek"),
        (cli.moonshot, "moonshot"),
        (cli.zai, "zai"),
        (cli.minimax, "minimax"),
        (cli.groq, "groq"),
        (cli.xai, "xai"),
        (cli.google, "google"),
        (cli.mistral, "mistral"),
        (cli.alibaba, "alibaba"),
        (cli.cerebras, "cerebras"),
        (cli.together, "together"),
        (cli.fireworks, "fireworks"),
        (cli.deepinfra, "deepinfra"),
        (cli.nvidia, "nvidia"),
        (cli.huggingface, "huggingface"),
        (cli.sambanova, "sambanova"),
        (cli.agy, "antigravity"),
    ];
    let selected: Vec<_> = shortcuts
        .into_iter()
        .filter_map(|(enabled, name)| enabled.then_some(name))
        .collect();
    if selected.len() > 1 {
        bail!("provider shortcut flags are mutually exclusive");
    }
    if cli.provider.is_some() && !selected.is_empty() {
        bail!(
            "--provider cannot be combined with a provider shortcut flag; if that `-p` was \
meant for the agent, put the agent's own flags after `--`, as in \
`alc --codex claude -- -p \"...\"`"
        );
    }
    Ok(cli
        .provider
        .clone()
        .or_else(|| selected.first().map(|name| (*name).to_owned())))
}

/// Whether this launch is mirrored to a browser, and how it binds.
#[derive(Debug, Clone)]
struct Sharing {
    metrics: bool,
    enabled: bool,
    /// `--no-share` was passed, so the standing preference is overridden
    /// for this one launch.
    forced_off: bool,
    lan: bool,
    /// A name for the session card, when the user gave one.
    name: Option<String>,
    /// The permission rung the session starts in, when the user named one.
    permission: Option<String>,
    /// Run the agent inside pairmux, so the terminal and the page can hold
    /// different sizes. Only meaningful alongside a mirrored session.
    mux: bool,
}

/// alc's own flags, which `trailing_var_arg` hands to the agent verbatim
/// once the first passthrough token has been seen.
///
/// Appending a flag to a command you already have is the most natural
/// gesture there is, and without this it silently sends `--share` to the
/// model as prompt text, or exits with the agent's own unknown-flag error
/// naming a flag the agent has never heard of.
const ALC_OWNED_FLAGS: [&str; 9] = [
    "--metrics",
    "--share",
    "--no-share",
    "--bind-lan",
    "--name",
    "--permission",
    "--mux",
    // The old name of `--mux`, still accepted.
    "--tmux",
    "-t",
];

/// True when the user typed `--`, which clap consumes before the passthrough
/// reaches us: everything after it is the agent's, including flags alc has a
/// name for.
fn saw_escape() -> bool {
    std::env::args_os().any(|argument| argument == "--")
}

fn reject_swallowed_flags(args: &[OsString], agent: Agent, escaped: bool) -> Result<()> {
    if escaped {
        return Ok(());
    }
    for argument in args {
        let Some(text) = argument.to_str() else {
            continue;
        };
        let name = text.split('=').next().unwrap_or(text);
        // These agents own -t after their names. The colliding -p
        // shortcut is absent from ALC_OWNED_FLAGS.
        if matches!(
            agent,
            Agent::Openhands | Agent::Cline | Agent::Hermes | Agent::Grok
        ) && name == "-t"
        {
            continue;
        }
        if ALC_OWNED_FLAGS.contains(&name) {
            bail!(
                "`{name}` is alc's own flag but it came after the agent's arguments, \
where it would be passed to {agent} instead; put it before the agent name, \
or put the agent's own flags after `--`, as in `alc {agent} -- <args>`"
            );
        }
    }
    Ok(())
}

fn run_agent(
    store: &Store,
    agent: Agent,
    requested_provider: Option<&str>,
    args: Vec<OsString>,
    dry_run: bool,
    sharing: Sharing,
) -> Result<u8> {
    reject_swallowed_flags(&args, agent, saw_escape())?;
    let provider = store.config.resolve(agent, requested_provider)?.1.clone();
    let overrides = if provider.kind == ProviderKind::Codex && agent != Agent::Codex {
        codex_launch_overrides(store, &provider, dry_run)?
    } else {
        launch::LaunchOverrides::default()
    };
    let spec = launch::build(store, agent, requested_provider, &args, &overrides)?;
    run_spec(store, spec, dry_run, sharing)
}

fn run_claude(
    store: &mut Store,
    requested_provider: Option<&str>,
    mut args: ClaudeArgs,
    dry_run: bool,
    sharing: Sharing,
) -> Result<u8> {
    reject_swallowed_flags(&args.args, Agent::Claude, saw_escape())?;
    if let Some(why) = crate::agents::claude::runs_directly(&args.args) {
        let command = args.args[0].to_string_lossy().into_owned();
        if args.model.is_some()
            || args.effort.is_some()
            || args.context.is_some()
            || args.save
            || args.with_agy
        {
            bail!(
                "--model, --effort, --context, --save and --with-agy do not apply to `claude {command}`, which {why}"
            );
        }
        if sharing.enabled {
            bail!("`claude {command}` {why} and runs in this terminal; it cannot be shared");
        }
        return launch::run_session_command(store, requested_provider, &args.args, dry_run);
    }
    let (profile_name, provider) = {
        let (name, provider) = store.config.resolve(Agent::Claude, requested_provider)?;
        (name.to_owned(), provider.clone())
    };
    if args.with_agy {
        args.args.extend(with_agy_args(&store.dir)?);
    }

    if provider.kind != ProviderKind::Codex {
        if args.effort.is_some() || args.context.is_some() || args.save {
            bail!(
                "--effort, --context and --save are available with a Codex provider; \
                 use `alc --codex claude`"
            );
        }
        // A local server can say how much context it really gives the model,
        // which is worth more than Claude Code's 200k guess for an unknown
        // model id. Skipped silently when the server is not running.
        let model = args.model.as_deref().unwrap_or(&provider.model);
        let context_window = match provider.kind {
            ProviderKind::Ollama => ollama::context_window(&provider, model),
            ProviderKind::Llamacpp | ProviderKind::Vllm => {
                let key = store.credentials.key_for(&profile_name, &provider);
                openai_server::context_window(&provider, key.as_deref(), model)
            }
            _ => None,
        };
        let overrides = launch::LaunchOverrides {
            model: args.model,
            context_window,
            ..launch::LaunchOverrides::default()
        };
        let spec = launch::build(
            store,
            Agent::Claude,
            requested_provider,
            &args.args,
            &overrides,
        )?;
        return run_spec(store, spec, dry_run, sharing);
    }

    // Resolved from the profile, not from the machine: a profile that pins
    // its own `codex_home` launches against a different login, and the models
    // it is offered have to come from the account it will actually sign with.
    let source = CodexSource::for_provider(&provider);
    let overrides = if args.model.is_some()
        || args.effort.is_some()
        || args.context.is_some()
        || args.save
    {
        let catalog = load_codex_catalog(store, &source, dry_run);
        let (model, effort) =
            resolve_codex_defaults(&provider, &catalog, args.model.as_deref(), args.effort)?;
        // This run's choice goes through the provider, so the one place that
        // turns a choice into a window decides it for this run too.
        let mut provider = provider;
        provider.context = args.context.unwrap_or(provider.context);
        let choice = provider.context;

        if args.save && !dry_run {
            let entry = store
                .config
                .providers
                .get_mut(&profile_name)
                .context("selected Codex provider disappeared from the config")?;
            entry.model = model.clone();
            entry.reasoning_effort = Some(effort);
            entry.context = choice;
            store.save()?;
            println!(
                "Saved {model} / {effort} / {choice} context as the default for '{profile_name}'."
            );
        }

        let catalog = codex_catalog_for(store, catalog, &model, &source, dry_run);
        codex_session_overrides(&provider, &catalog, model, effort)
    } else {
        codex_launch_overrides(store, &provider, dry_run)?
    };
    let spec = launch::build(
        store,
        Agent::Claude,
        requested_provider,
        &args.args,
        &overrides,
    )?;
    run_spec(store, spec, dry_run, sharing)
}

/// The model and reasoning effort a Codex-backed Claude Code session starts
/// on. Claude Code switches both during the session, so these are defaults,
/// not a fixed choice.
fn resolve_codex_defaults(
    provider: &Provider,
    catalog: &ModelCatalog,
    model: Option<&str>,
    effort: Option<ReasoningEffort>,
) -> Result<(String, ReasoningEffort)> {
    let model = model
        .map(launch::normalize_codex_model)
        .map_or_else(|| launch::resolve_codex_model(provider), Ok)?;
    let effort = effort
        .or(provider.reasoning_effort)
        .or(launch::resolve_codex_effort(provider)?)
        .or_else(|| catalog.find(&model).map(|entry| entry.default_effort))
        .unwrap_or(ReasoningEffort::Medium);

    if let Some(entry) = catalog.find(&model)
        && !entry.supported_efforts.contains(&effort)
    {
        bail!("model '{model}' does not support reasoning effort '{effort}'");
    }
    Ok((model, clamp_for_bridge(effort)))
}

/// The loosest effort the bundled bridge can actually carry.
///
/// Every Codex model but the two Lunas accepts `ultra`, and the bundled
/// claude-codex helper does not - its own effort enum stops at `max`, so a
/// request carrying `ultra` is refused. Every bridged agent's effort reaches
/// that helper one way or another: pinned through `CCP_CODEX_EFFORT` for the
/// Responses and Chat clients, and inside each request for Claude Code,
/// which alc hands `--effort` to directly.
///
/// So it is clamped here, at the one point where a bridged session's effort
/// is decided, and said out loud. Silently downgrading an explicit choice
/// would be worse, and refusing outright would block a session that works
/// perfectly well at `max`.
fn clamp_for_bridge(effort: ReasoningEffort) -> ReasoningEffort {
    if !matches!(effort, ReasoningEffort::Ultra | ReasoningEffort::Persistent) {
        return effort;
    }
    eprintln!(
        "note: the bundled Codex bridge tops out at 'max', so this session uses max rather \
         than {effort}. Native `alc codex` reaches {effort}."
    );
    ReasoningEffort::Max
}

/// Loads the Codex model catalog, syncing it unless this is a dry run
/// (which must never touch the network or disk beyond a plain cache read).
///
/// The dry-run branch is no longer the weaker one: the catalog it reads has
/// the models alc ships put back into it by `ModelCatalog::load` itself, so
/// `--dry-run` reports the same list a real launch would offer even on a
/// machine that has never once synced.
fn load_codex_catalog(store: &Store, source: &CodexSource, dry_run: bool) -> ModelCatalog {
    if dry_run {
        ModelCatalog::load(&store.dir)
    } else {
        ModelCatalog::load_and_refresh_if_due(&store.dir, source)
    }
}

/// The catalog, refreshed early when it has never heard of the model this
/// launch is about to use.
///
/// The catalog is what tells the agent how large the model's context window
/// is, and a cache can be a day older than the model - or, after a release
/// that changed what the catalog keeps, simply missing an entry it used to
/// drop. Launching anyway is not neutral: Claude Code falls back to assuming
/// 200k and starts compacting a 272k session three quarters of the way in,
/// without saying so. Waiting for one `codex debug models` is the cheaper
/// mistake, and only happens when the model really is unknown.
fn codex_catalog_for(
    store: &Store,
    catalog: ModelCatalog,
    model: &str,
    source: &CodexSource,
    dry_run: bool,
) -> ModelCatalog {
    if dry_run || catalog.find(model).is_some() {
        return catalog;
    }
    ModelCatalog::refresh_with(&store.dir, source).unwrap_or(catalog)
}

/// The catalog-backed defaults a Codex-bridged session starts on for any
/// agent: no CLI overrides applied. `run_claude` layers `--model`/`--effort`/
/// `--save` on top of this for Claude Code specifically.
fn codex_launch_overrides(
    store: &Store,
    provider: &Provider,
    dry_run: bool,
) -> Result<launch::LaunchOverrides> {
    let source = CodexSource::for_provider(provider);
    let catalog = load_codex_catalog(store, &source, dry_run);
    let (model, effort) = resolve_codex_defaults(provider, &catalog, None, None)?;
    let catalog = codex_catalog_for(store, catalog, &model, &source, dry_run);
    Ok(codex_session_overrides(provider, &catalog, model, effort))
}

/// What a Codex-bridged session is launched with once its model and effort
/// are settled. Every launch-time read of a catalog window happens here, so
/// the profile's context choice reaches the starting model and each model the
/// agent's own picker offers alike.
fn codex_session_overrides(
    provider: &Provider,
    catalog: &ModelCatalog,
    model: String,
    effort: ReasoningEffort,
) -> launch::LaunchOverrides {
    let context_window = catalog
        .find(&model)
        .map(|entry| launch::codex_context_window(provider, entry));
    let model_options = routable_model_options(catalog)
        .into_iter()
        .map(|mut option| {
            option.context_window = launch::codex_context_window(provider, &option);
            option
        })
        .collect();
    launch::LaunchOverrides {
        model: Some(model),
        reasoning_effort: Some(effort),
        context_window,
        model_options,
    }
}

/// Claude Code's `--mcp-config` for `--with-agy`: this alc, serving
/// `alc mcp agy` over stdio from the same config directory. Appended after
/// everything else, because the option takes any number of values and would
/// swallow a prompt that came after it.
fn with_agy_args(config_dir: &std::path::Path) -> Result<Vec<OsString>> {
    if crate::doctor::resolve(&crate::doctor::binary_for(Agent::Agy)).is_none() {
        bail!(
            "--with-agy hands tasks to the Antigravity CLI, but 'agy' is not installed or not on \
             PATH; install it and sign in with `agy` first"
        );
    }
    // The generation's own immutable path when installed: Claude Code keeps
    // running this server for the whole session, past any update.
    let alc = crate::runtime::self_exe().context("could not find this alc's own path")?;
    Ok(vec![
        "--mcp-config".into(),
        agy_mcp_config(&alc, config_dir)?.into(),
    ])
}

/// The `--mcp-config` document itself. Paths are spelled as the apiKeyHelper
/// spells them: alc's own path is canonical, which on Windows is the
/// verbatim `\\?\C:\...` form, and `cmd` - which may be what starts the
/// server - cannot run a program by that name.
fn agy_mcp_config(alc: &std::path::Path, config_dir: &std::path::Path) -> Result<String> {
    let spell = |path: &std::path::Path, what: &str| -> Result<String> {
        let path = path.to_str().with_context(|| {
            format!("{what} is not valid UTF-8, which Claude Code's MCP config cannot carry")
        })?;
        if cfg!(windows) {
            crate::agents::claude_settings::cmd_path_spelling(path)
        } else {
            Ok(path.to_owned())
        }
    };
    let config = serde_json::json!({
        "mcpServers": {
            "agy": {
                "type": "stdio",
                "command": spell(alc, "alc's own path")?,
                "args": [
                    "--config-dir",
                    spell(config_dir, "alc's configuration directory")?,
                    "mcp",
                    "agy",
                ],
            }
        }
    });
    Ok(config.to_string())
}

/// The catalog entries the bundled bridge can actually route.
///
/// These become the agent's own in-session picker, and the catalog on disk
/// can be a day older than the bridge: an entry the bridge cannot route
/// would fail mid-conversation, which is a worse place to find out than at
/// launch. Every path that builds a picker goes through here, because a
/// filter applied on only some of them is the same bug with a narrower
/// trigger. No answer from the bridge means "no opinion" and leaves the
/// list alone.
fn routable_model_options(catalog: &ModelCatalog) -> Vec<ModelInfo> {
    let routable = launch::bridge_codex_models();
    catalog
        .models
        .iter()
        .filter(|entry| {
            routable
                .as_ref()
                .is_none_or(|routable| routable.contains(&entry.id))
        })
        .cloned()
        .collect()
}

// Merge in the launching shell before a hub or pairmux takes over.
// A child may also have its own proxy settings, absent from this shell.
fn loopback_exclusions(
    store: &Store,
    spec: &mut launch::LaunchSpec,
) -> Option<[(&'static str, String); 2]> {
    let local =
        |url: &str| reqwest::Url::parse(url).is_ok_and(|url| crate::network::loopback(&url));
    let local_provider = store
        .config
        .providers
        .get(&spec.provider_name)
        .is_some_and(|provider| {
            [
                provider.effective_base_url(),
                provider.effective_anthropic_base_url(),
            ]
            .into_iter()
            .flatten()
            .any(local)
        });
    let local_settings = spec
        .settings_plan
        .as_ref()
        .and_then(|plan| plan.document.pointer("/env/ANTHROPIC_BASE_URL")?.as_str())
        .is_some_and(local);
    (spec.is_bridged() || spec.forward.is_some() || local_provider || local_settings).then(|| {
        match &mut spec.settings_plan {
            Some(plan) => plan.exempt_loopback(),
            None => crate::network::child_exclusions(&[]),
        }
    })
}

fn run_spec(
    store: &Store,
    mut spec: launch::LaunchSpec,
    dry_run: bool,
    sharing: Sharing,
) -> Result<u8> {
    if sharing.metrics && !spec.is_bridged() {
        spec.forward = Some(crate::agents::metrics::plan(&spec, store)?);
        // The agent now talks to the forwarder on this machine, and alc
        // makes the request to the profile's address itself.
        spec.drop_kept_route();
    }
    if let Some(reason) = spec
        .forward
        .as_ref()
        .and_then(|plan| plan.coverage_reason.as_ref())
    {
        eprintln!("metrics: {reason}");
    }
    // Decided once, so `--dry-run` reports what a real run would actually
    // do. An explicit `--share` wins, then the standing preference - and
    // the preference is skipped silently for a scripted run, because it
    // must not be the reason somebody's `alc claude -p "…" > out.txt`
    // starts failing. An explicit flag still says so, loudly, because there
    // the user asked for something alc cannot do.
    let share_now = if sharing.enabled {
        true
    } else {
        !sharing.forced_off && remote::shares_by_default(store) && remote::can_share()
    };

    // `--mux` exists to stop two viewers of one session fighting over one
    // size. Without a mirror there is only one viewer, so the flag would be
    // asking alc to add a multiplexer to a session nothing else is watching
    // - and would drag in the whole question of what happens to a detached
    // agent whose Codex adapter lives in the alc process that just exited.
    // Refusing is one message instead of a second code path with a worse
    // answer.
    if sharing.mux && !share_now {
        bail!(
            "`--mux` fixes the size conflict between this terminal and the browser page, \
             so it only applies to a shared session; add `--share`, or drop `--mux`"
        );
    }

    // The document's contents determine its filename, even in a preview.
    // Keep private host lists out of the printed command line.
    let exclusions = loopback_exclusions(store, &mut spec);
    if dry_run {
        if share_now {
            remote::arm_for_dry_run(&mut spec, sharing.permission.as_deref())?;
        }
        // Computed before the command line is printed, because it is what
        // puts `--settings <path>` in the arguments a real run would spawn -
        // without writing the file or starting the bridge that names it.
        let preview = launch::settings_preview(&spec, &store.dir)?;
        let shown = match &preview {
            Some(preview) => {
                let mut shown = spec.clone();
                shown.args = preview.args.clone();
                shown
            }
            None => spec.clone(),
        };
        println!(
            "agent: {}\nprovider: {} ({})\ncommand: {}",
            spec.agent,
            spec.provider_name,
            spec.provider_kind,
            shown.redacted_command()
        );
        if let Some(preview) = &preview {
            println!("settings: {}", preview.document);
            if let Some(bridge) = &preview.bridge {
                println!(
                    "adapter: background bridge ({}), {bridge}",
                    launch::bridge_label()
                );
            }
        }
        if let Some(plan) = &spec.bridge {
            println!(
                "adapter: built in ({}), on an ephemeral loopback port",
                launch::bridge_label()
            );
            // A dry run exists to report what a real run would do, so it has
            // to admit the launch it is describing would be refused.
            if spec.provider_kind == ProviderKind::Codex
                && launch::bridge_codex_models()
                    .is_some_and(|routable| !routable.contains(&plan.model))
            {
                println!(
                    "adapter: WOULD FAIL - the bridge cannot route '{}'; run without --dry-run for the models it does",
                    plan.model
                );
            }
        }
        if spec.forward.is_some() {
            println!(
                "metrics: would observe native API requests through an authenticated loopback forwarding route; TTFT/TPS start with new requests"
            );
        }
        if spec.is_bridged() {
            // A dry run used to be the one path that said nothing at all
            // about where its model list came from, which is why a machine
            // quietly hiding a model looked healthy here.
            let catalog = ModelCatalog::load(&store.dir);
            println!("catalog: {}", catalog.source);
            if !catalog.unreported.is_empty() {
                println!(
                    "catalog: {} restored from the catalog alc ships",
                    catalog.unreported.join(", ")
                );
            }
        }
        if matches!(spec.agent, Agent::Grok | Agent::Junie) {
            for name in &spec.env_remove {
                println!("unset: {}", name.to_string_lossy());
            }
        }
        for entry in &spec.file_setup {
            match entry {
                launch::FileSetup::GrokConfig { path, model } => {
                    if let Some(model) = model {
                        println!(
                            "setup: would update {} at launch and keep it after exit",
                            path.display()
                        );
                        println!("settings: {}", crate::agents::grok::preview(model)?);
                    }
                }
                launch::FileSetup::UpsertJson { path, key, .. } => {
                    println!("setup: would update {} ({key})", path.display());
                }
                launch::FileSetup::WriteTemp {
                    path,
                    cleanup: false,
                    contents,
                    ..
                } if matches!(
                    spec.agent,
                    Agent::Aider | Agent::Cline | Agent::Hermes | Agent::Junie
                ) =>
                {
                    println!(
                        "setup: would rewrite {} at launch and keep it after exit",
                        path.display()
                    );
                    if spec.agent == Agent::Junie {
                        println!("settings: {contents}");
                    }
                }
                launch::FileSetup::WriteTemp { path, .. } => {
                    println!(
                        "setup: temporary config at {} (contents withheld)",
                        path.display()
                    );
                }
            }
        }
        // A dry run exists to report what a real run would do, which
        // includes admitting the launch it is describing would be refused.
        if sharing.mux {
            match remote::mux_status() {
                Ok(found) => println!(
                    "mux: would run the agent under {found}, so this terminal and the page \
                     hold their own sizes"
                ),
                Err(error) => println!("mux: WOULD FAIL - {error}"),
            }
        }
        if share_now {
            println!("share: would mirror this session to a browser page");
            // Which process does the work is not a detail here: a shared
            // launch is performed by the hub, from this spec sent over the
            // control socket, and a spec that arrives there incomplete is
            // how a Codex session once ran with no adapter at all. A dry
            // run that named neither would leave a reader debugging the
            // wrong process.
            if spec.is_bridged() || spec.settings_plan.is_some() || !spec.file_setup.is_empty() {
                println!("share: the hub performs the launch, adapter and setup included");
            }
        }
        return Ok(0);
    }
    if let Some(exclusions) = exclusions {
        for (name, value) in exclusions {
            // An adapter that set the lists itself already has these hosts
            // in them, and the host of the profile's address besides.
            spec.env.entry(name.into()).or_insert_with(|| value.into());
        }
    }
    if share_now {
        launch::notes_for_a_shared_launch(&spec);
        return remote::share(
            store,
            spec,
            sharing.lan,
            sharing.name,
            sharing.permission,
            sharing.mux,
        );
    }
    launch::execute(spec, &store.dir)
}

fn run_remote(store: &Store, args: RemoteArgs) -> Result<u8> {
    let command = match args.command {
        None if args.dry_run => RemoteCommand::DryRun,
        None | Some(RemoteSubcommand::Status) => RemoteCommand::Status,
        Some(RemoteSubcommand::On) => RemoteCommand::Enable,
        Some(RemoteSubcommand::Off) => RemoteCommand::Disable,
        Some(RemoteSubcommand::AllowHost { host }) => RemoteCommand::AllowHost { host },
        Some(RemoteSubcommand::Url) => RemoteCommand::Url,
        Some(RemoteSubcommand::Qr) => RemoteCommand::Qr,
        Some(RemoteSubcommand::Tunnel { kind }) => RemoteCommand::Tunnel(match kind {
            TunnelKind::Cloudflare => remote::TunnelProvider::Cloudflare,
            TunnelKind::Tailscale => remote::TunnelProvider::Tailscale,
        }),
        Some(RemoteSubcommand::AutoShare { state }) => RemoteCommand::AutoShare {
            on: state == OnOff::On,
        },
        Some(RemoteSubcommand::Web { command }) => RemoteCommand::Web(match command {
            None | Some(WebSubcommand::Path) => WebCommand::Path,
            Some(WebSubcommand::Check) => WebCommand::Check,
            Some(WebSubcommand::List) => WebCommand::List,
            Some(WebSubcommand::Install {
                source,
                name,
                enable,
                force,
            }) => WebCommand::Install {
                source,
                name,
                enable,
                force,
            },
            Some(WebSubcommand::Enable { id }) => WebCommand::Enable(id),
            Some(WebSubcommand::Disable { id }) => WebCommand::Disable(id),
            Some(WebSubcommand::Remove { id }) => WebCommand::Remove(id),
            Some(WebSubcommand::New { id, template, name }) => {
                WebCommand::New { id, template, name }
            }
            Some(WebSubcommand::Catalog) => WebCommand::Catalog,
            Some(WebSubcommand::Add { id, force }) => WebCommand::Add { id, force },
            Some(WebSubcommand::Layout { command }) => match command {
                None | Some(LayoutSubcommand::List) => WebCommand::Layouts,
                Some(LayoutSubcommand::Apply { id, enable_mods }) => {
                    WebCommand::ApplyLayout { id, enable_mods }
                }
                Some(LayoutSubcommand::Reset) => WebCommand::ResetLayout,
                Some(LayoutSubcommand::Remove { id }) => WebCommand::RemoveLayout(id),
            },
        }),
        Some(RemoteSubcommand::Token(token)) => {
            if !token.rotate {
                bail!("`alc remote token` needs --rotate; it never prints a token");
            }
            RemoteCommand::RotateTokens
        }
    };
    remote::run_command(store, command)
}

fn run_bridge(store: &Store, args: BridgeArgs) -> Result<u8> {
    match args.command {
        None | Some(BridgeCommand::Status) => {
            for (label, value) in crate::bridge_host::status_rows(&store.dir) {
                println!("{label:<8} {value}");
            }
            Ok(0)
        }
        Some(BridgeCommand::Stop) => {
            match crate::bridge_host::stop(&store.dir)? {
                Some(pid) => println!(
                    "Stopped the bridge (pid {pid}); Claude Code sessions start it again when they next need it."
                ),
                None => println!("No bridge was running."),
            }
            Ok(0)
        }
        Some(BridgeCommand::Serve) => crate::bridge_host::serve(&store.dir),
    }
}

/// One row of `alc models --agy`: the id, its label, and, for an id of a
/// family alc knows, its windows.
fn agy_model_line(model: &antigravity::AgyModel) -> String {
    let suffix = match antigravity::split_wire_id(&model.id) {
        Some((family, _)) => {
            let standard = family.context_window / 1_000;
            let maximum = family.max_context_window / 1_000;
            if maximum > standard {
                format!(" (context {standard}K, max {maximum}K)")
            } else {
                format!(" (context {standard}K)")
            }
        }
        None => String::new(),
    };
    format!("{}: {}{suffix}", model.id, model.label)
}

fn run_antigravity_models(store: &Store, args: &ModelsArgs) -> Result<u8> {
    let catalog = antigravity::models(&store.dir, args.refresh);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&catalog)?);
        return Ok(0);
    }
    println!("Antigravity model catalog");
    println!("source: {}", catalog.source);
    for model in &catalog.models {
        println!("- {}", agy_model_line(model));
    }
    println!("Auto-sync: once a day from `agy models`; run `alc models --agy --refresh` to");
    println!("sync now.");
    Ok(0)
}

fn run_models(store: &Store, args: ModelsArgs) -> Result<u8> {
    let source = CodexSource::detect();
    let catalog = if args.refresh {
        ModelCatalog::refresh_with(&store.dir, &source)?
    } else {
        ModelCatalog::load_and_refresh_if_due(&store.dir, &source)
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&catalog)?);
        return Ok(0);
    }

    println!("Codex bridge model catalog");
    println!("source: {}", catalog.source);
    for model in &catalog.models {
        let efforts = model
            .supported_efforts
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let maximum = if model.max_window() > model.context_window {
            format!(" (max {}K)", model.max_window() / 1_000)
        } else {
            String::new()
        };
        println!(
            "- {}: {} (Codex context: {}K{}; default: {}; efforts: {})",
            model.id,
            model.description,
            model.context_window / 1_000,
            maximum,
            model.default_effort,
            efforts
        );
    }
    for id in &catalog.unreported {
        // Said out loud, because a complete list that only alc believes in
        // reads exactly like one the source agreed with - and the difference
        // is the whole bug this catalog was rebuilt to fix.
        println!(
            "  ({id} comes from the catalog alc ships; the source that answered did not report it)"
        );
    }
    if let Some(reason) = &catalog.fallback_reason {
        println!("fallback: {reason}");
    }
    println!("Auto-sync: once a day from your ChatGPT account, and again as soon as Codex is");
    println!("upgraded; run `alc models --refresh` to sync now.");
    Ok(0)
}

fn run_config(store: &mut Store, args: ConfigArgs) -> Result<u8> {
    match args.command {
        None => {
            if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                bail!(
                    "`alc config` needs an interactive terminal; use `alc config --help` for scripting commands"
                );
            }
            if tui::run(store)? {
                println!("saved {}", store.config_path().display());
                let start = "start an agent on a profile with `alc -p <profile> claude`";
                println!("{start}");
                if let Some(note) = crate::config::other_dir_note(start) {
                    println!("{note}");
                }
            }
            Ok(0)
        }
        Some(ConfigCommand::Init) => {
            store.ensure_saved()?;
            println!("initialized {}", store.config_path().display());
            Ok(0)
        }
        Some(ConfigCommand::Show) => {
            print_config(store)?;
            Ok(0)
        }
        Some(ConfigCommand::Path) => {
            println!("config: {}", store.config_path().display());
            println!("credentials: {}", store.credentials_path().display());
            Ok(0)
        }
        Some(ConfigCommand::Upsert(args)) => {
            upsert(store, *args)?;
            store.save()?;
            println!(
                "saved provider configuration to {}",
                store.config_path().display()
            );
            Ok(0)
        }
        Some(ConfigCommand::Remove { name }) => {
            remove(store, &name)?;
            store.save()?;
            println!("removed provider '{name}'");
            Ok(0)
        }
        Some(ConfigCommand::SetDefault { agent, provider }) => {
            let entry = store
                .config
                .providers
                .get(&provider)
                .with_context(|| format!("provider profile '{provider}' does not exist"))?;
            if !entry.supports(agent) {
                bail!(
                    "provider '{provider}' ({}) cannot be used with {agent}",
                    entry.kind
                );
            }
            store.config.defaults.set(agent, &provider);
            store.save()?;
            println!("default {agent} provider: {provider}");
            Ok(0)
        }
        Some(ConfigCommand::Key(args)) => {
            set_key(store, args)?;
            store.save()?;
            Ok(0)
        }
        Some(ConfigCommand::Test { name }) => {
            let passed = crate::profile_test::run(store, &name, &mut io::stdout().lock())?;
            Ok(u8::from(!passed))
        }
    }
}

fn upsert(store: &mut Store, args: UpsertArgs) -> Result<()> {
    validate_profile_name(&args.name)?;
    let exists = store.config.providers.contains_key(&args.name);
    let kind = args.kind.unwrap_or_else(|| {
        store
            .config
            .providers
            .get(&args.name)
            .map(|provider| provider.kind)
            .unwrap_or(ProviderKind::Custom)
    });
    let provider = store
        .config
        .providers
        .entry(args.name.clone())
        .or_insert_with(|| Provider::for_kind(kind));

    // Where the profile's requests went before this command, when the kind
    // changes: the saved key was for that server.
    let server_before = (provider.kind != kind)
        .then(|| provider.effective_base_url().map(str::to_owned))
        .flatten();
    let main_before = (args.base_url.is_some() && args.anthropic_base_url.is_none())
        .then(|| provider.effective_base_url().map(str::to_owned));
    if provider.kind != kind {
        *provider = Provider::for_kind(kind);
    }
    if let Some(model) = args.model {
        provider.model = model;
    }
    if let Some(effort) = args.effort {
        provider.reasoning_effort = Some(effort);
    } else if args.clear_effort {
        provider.reasoning_effort = None;
    }
    if let Some(choice) = args.context {
        provider.context = choice;
    }
    if let Some(model) = args.small_model {
        provider.small_model = non_empty(model);
    }
    if let Some(base_url) = args.base_url {
        provider.base_url = non_empty(base_url);
    }
    if let Some(base_url) = args.anthropic_base_url {
        provider.anthropic_base_url = non_empty(base_url);
    }
    if let Some(protocol) = args.protocol {
        provider.protocol = protocol;
    }
    if let Some(auth) = args.auth {
        provider.auth = auth;
    }
    if let Some(name) = args.api_key_env {
        provider.api_key_env = non_empty(name);
    }
    if let Some(profile) = args.codex_profile {
        provider.codex_profile = non_empty(profile);
    }
    if let Some(home) = args.codex_home {
        provider.codex_home = non_empty(home);
    }
    if let Some(dir) = args.claude_config_dir {
        provider.claude_config_dir = non_empty(dir);
    }
    if let Some(names) = args.fallback {
        provider.fallback = names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if args.disable {
        provider.enabled = false;
    } else if args.enable {
        provider.enabled = true;
    }

    // `--base-url` alone leaves a second address the user gave earlier where
    // it was, and Claude Code would take the new server's key there.
    if let Some(before) = main_before
        && let (Some(main), Some(second)) = (
            provider.effective_base_url(),
            provider.own_anthropic_base_url(),
        )
        && before.is_none_or(|before| !crate::config::same_server(&before, main))
        && !crate::config::same_server(main, second)
    {
        eprintln!(
            "note: Claude Code on '{}' still goes to {}, with this profile's key. Give the new \
             server's Anthropic address with `--anthropic-base-url`, or pass \
             `--anthropic-base-url ''` to send Claude Code through {} too.",
            args.name,
            server_name(second),
            server_name(main)
        );
    }
    // A key belongs to a server. A profile turned into another kind goes to
    // that kind's server, which must not get the key saved for the old one.
    let key_for_another_server = server_before.as_deref().and_then(|before| {
        let after = provider.effective_base_url()?;
        (!crate::config::same_server(before, after))
            .then(|| (server_name(before), server_name(after)))
    });
    if let Some((before, after)) = key_for_another_server
        && store.credentials.api_keys.remove(&args.name).is_some()
    {
        eprintln!(
            "note: the key saved for '{}' was for {before}, so it was removed and will not be \
             sent to {after}. Save the new key with `alc config key {}`.",
            args.name, args.name
        );
    }

    if !exists {
        for agent in Agent::ALL {
            if store.config.defaults.get(agent).is_empty() && provider.supports(agent) {
                store.config.defaults.set(agent, &args.name);
            }
        }
    }
    Ok(())
}

/// A server's host for a message, without a path, a query or anything else an
/// address can carry.
fn server_name(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "another server".to_owned())
}

fn remove(store: &mut Store, name: &str) -> Result<()> {
    if !store.config.providers.contains_key(name) {
        bail!("provider profile '{name}' does not exist");
    }
    let defaults: Vec<_> = Agent::ALL
        .into_iter()
        .filter(|agent| {
            store.config.defaults.is_explicit(*agent) && store.config.defaults.get(*agent) == name
        })
        .collect();
    if !defaults.is_empty() {
        let list = defaults
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "provider '{name}' is still the default for {list}; change those defaults before removing it"
        );
    }
    store.config.providers.remove(name);
    store.credentials.api_keys.remove(name);
    Ok(())
}

fn set_key(store: &mut Store, args: KeyArgs) -> Result<()> {
    if !store.config.providers.contains_key(&args.provider) {
        bail!("provider profile '{}' does not exist", args.provider);
    }
    if args.clear {
        store.set_key(&args.provider, String::new());
        println!("cleared the saved key for '{}'", args.provider);
        return Ok(());
    }

    let key = if args.stdin {
        let mut value = String::new();
        io::stdin().read_to_string(&mut value)?;
        value.trim_end_matches(['\r', '\n']).to_owned()
    } else {
        rpassword::prompt_password(format!("API key for {}: ", args.provider))?
    };
    if key.is_empty() {
        bail!("API key cannot be empty; pass --clear to remove it");
    }
    store.set_key(&args.provider, key);
    println!("saved the key for '{}'", args.provider);
    Ok(())
}

fn print_config(store: &Store) -> Result<()> {
    print!("{}", toml::to_string_pretty(&store.config)?);
    println!("\n# Credential status (values are never printed)");
    for (name, provider) in &store.config.providers {
        let status = if provider.shell_key().is_some() {
            "environment"
        } else if store.credentials.api_keys.contains_key(name) {
            "saved-local"
        } else if matches!(provider.auth, AuthStyle::Native | AuthStyle::None) {
            "not-required"
        } else {
            "missing"
        };
        println!("# {name}: {status}");
    }

    // Sharing is the one thing people go looking for in `alc config` and do
    // not find, because it lives in remote.toml rather than in the dump
    // above. Printed as comments, and attributed to its own file, so the
    // TOML half of this output still round-trips as config.toml.
    println!("\n# Remote control (remote.toml; `alc config` → Sharing & remote)");
    match remote::Settings::load(&store.dir) {
        Ok(settings) => {
            // The stored values, not the effective ones: this command reports
            // what is in the files it names, and printing `off` for a file
            // that says `auto_share = true` would misdescribe it. The
            // dependency between the two gets its own line instead.
            println!("# sharing: {}", remote::on_off(settings.enabled));
            println!(
                "# share by default: {}",
                remote::on_off(settings.auto_share)
            );
            if settings.auto_share && !settings.enabled {
                println!("# note: sharing is off, so nothing shares by default yet");
            }
        }
        Err(error) => println!("# unreadable: {error}"),
    }
    Ok(())
}

fn non_empty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ContextChoice;

    fn help(words: &[&str]) -> String {
        let args: Vec<OsString> = words
            .iter()
            .chain(&["--help"])
            .map(OsString::from)
            .collect();
        parse(&args)
            .expect_err("help is an error to clap")
            .to_string()
    }

    /// Whether a help text lists `flag`, not just mentions it.
    fn offers(text: &str, flag: &str) -> bool {
        text.lines()
            .map(|line| line.trim_start().trim_start_matches("-p, "))
            .any(|line| line.split([' ', ',']).next() == Some(flag))
    }

    #[test]
    fn help_lists_the_launch_flags_only_where_they_do_something() {
        for name in STARTS_NOTHING {
            let text = help(&["alc", name]);
            for flag in ["--provider", "--ollama", "--share", "--permission"] {
                assert!(!offers(&text, flag), "alc {name} --help shows {flag}");
            }
            assert!(offers(&text, "--runtime"), "alc {name} --help");
        }
        assert!(offers(&help(&["alc", "hub"]), "--bind-lan"));
        assert!(offers(&help(&["alc", "hub", "start"]), "--bind-lan"));
        assert!(!offers(&help(&["alc", "hub", "start"]), "--ollama"));
        for words in [
            &["alc"][..],
            &["alc", "claude"],
            &["alc", "share"],
            &["alc", "usage"],
            &["alc", "models"],
        ] {
            let text = help(words);
            for flag in ["--provider", "--ollama", "--share"] {
                assert!(offers(&text, flag), "{words:?} hides {flag}");
            }
        }
    }

    /// Hidden is all they are: a command line that worked still does, with the
    /// flag on either side of the command.
    #[test]
    fn a_hidden_flag_still_counts() {
        let parsed =
            |words: &[&str]| parse(&words.iter().map(OsString::from).collect::<Vec<_>>()).unwrap();
        for words in [
            ["alc", "--share", "-p", "work", "sessions"],
            ["alc", "sessions", "--share", "-p", "work"],
        ] {
            let cli = parsed(&words);
            assert!(cli.share, "{words:?}");
            assert_eq!(cli.provider.as_deref(), Some("work"), "{words:?}");
        }
        assert!(parsed(&["alc", "hub", "start", "--bind-lan"]).bind_lan);
        assert!(parsed(&["alc", "--bind-lan", "hub", "start"]).bind_lan);
        assert!(matches!(
            parsed(&["alc", "ls"]).command,
            Command::Sessions(_)
        ));
    }

    #[test]
    fn flags_alone_are_answered_with_a_command_that_works() {
        let args: Vec<OsString> = ["alc", "--share", "--name", "demo"]
            .iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            parse(&args).unwrap_err().kind(),
            ErrorKind::MissingSubcommand
        );
        let said = no_command(&args);
        assert!(
            said.contains("\n  alc --share --name demo claude\n"),
            "{said}"
        );
        assert!(!said.contains("__install"));
    }

    #[test]
    fn junie_owns_project_and_needs_the_task_separator_but_mux_stays_global() {
        for (input, provider, mux, expected) in [
            ("alc junie -p here", None, false, "-p here"),
            (
                "alc -p lab -t share junie -pdir",
                Some("lab"),
                true,
                "-pdir",
            ),
            (
                "alc junie --provider lab -p here",
                Some("lab"),
                false,
                "-p here",
            ),
            ("alc junie -t -p here", None, true, "-p here"),
            ("alc junie -- @task", None, false, "-- @task"),
            ("alc share junie -- --model=x", None, false, "-- --model=x"),
            (
                "alc junie --project here -- @task",
                None,
                false,
                "--project here -- @task",
            ),
            (
                "alc junie -p here -- --auth",
                None,
                false,
                "-p here -- --auth",
            ),
            ("alc junie -ha", None, false, "-ha"),
        ] {
            let args = input.split_whitespace().map(OsString::from).collect();
            let cli = Cli::try_parse_from(normalize_short_flags(args)).unwrap();
            assert_eq!(cli.provider.as_deref(), provider, "{input}");
            assert_eq!(cli.mux, mux, "{input}");
            let passed = match cli.command {
                Command::Junie(args) => args.args,
                Command::Share(args) => args.args,
                _ => unreachable!(),
            };
            assert_eq!(
                passed,
                expected.split_whitespace().collect::<Vec<_>>(),
                "{input}"
            );
            reject_swallowed_flags(&passed, Agent::Junie, false).unwrap();
        }
        assert!(reject_swallowed_flags(&["-t".into()], Agent::Junie, false).is_err());
    }

    #[test]
    fn grok_takes_both_shortcuts_but_the_long_provider_stays_global() {
        for (args, provider, mux, expected) in [
            ("alc grok -p hi", None, false, "-p hi"),
            ("alc grok --provider lab", Some("lab"), false, ""),
            ("alc grok --provider lab -p hi", Some("lab"), false, "-p hi"),
            (
                "alc -p lab -t share grok -t -p hi",
                Some("lab"),
                true,
                "-t -p hi",
            ),
        ] {
            let args = args.split_whitespace().map(OsString::from).collect();
            let cli = Cli::try_parse_from(normalize_short_flags(args)).unwrap();
            assert_eq!(cli.provider.as_deref(), provider);
            assert_eq!(cli.mux, mux);
            let passed = match cli.command {
                Command::Grok(args) => args.args,
                Command::Share(args) => args.args,
                _ => unreachable!(),
            };
            assert_eq!(passed, expected.split_whitespace().collect::<Vec<_>>());
            reject_swallowed_flags(&passed, Agent::Grok, false).unwrap();
        }
    }

    #[test]
    fn hermes_owns_profile_and_toolsets_but_only_gets_provider_after_its_arguments_begin() {
        for (args, provider, mux, expected) in [
            (
                "alc -p lab -t share hermes -t tools",
                Some("lab"),
                true,
                "-t tools",
            ),
            (
                "alc --provider lab hermes -p other",
                Some("lab"),
                false,
                "-p other",
            ),
            ("alc share hermes --provider=lab", Some("lab"), false, ""),
            ("alc hermes --provider lab", Some("lab"), false, ""),
            (
                "alc hermes chat --provider other",
                None,
                false,
                "chat --provider other",
            ),
            (
                "alc hermes -z x --provider other",
                None,
                false,
                "-z x --provider other",
            ),
            (
                "alc hermes chat -t tools -q hi",
                None,
                false,
                "chat -t tools -q hi",
            ),
        ] {
            let args = args.split_whitespace().map(OsString::from).collect();
            let cli = Cli::try_parse_from(normalize_short_flags(args)).unwrap();
            assert_eq!(cli.provider.as_deref(), provider);
            assert_eq!(cli.mux, mux);
            let passed = match cli.command {
                Command::Hermes(args) => args.args,
                Command::Share(args) => args.args,
                _ => unreachable!(),
            };
            assert_eq!(passed, expected.split_whitespace().collect::<Vec<_>>());
            reject_swallowed_flags(&passed, Agent::Hermes, false).unwrap();
        }
    }

    #[test]
    fn cline_owns_plan_timeout_and_provider_after_the_agent_name() {
        for (args, provider, mux, expected) in [
            ("alc cline -p -t 30 task", None, false, "-p -t 30 task"),
            (
                "alc -p lab -t share cline -t 10 -p",
                Some("lab"),
                true,
                "-t 10 -p",
            ),
            (
                "alc --provider lab cline -i -p -t 5",
                Some("lab"),
                false,
                "-i -p -t 5",
            ),
            ("alc cline --openai -t 10 -p", None, false, "-t 10 -p"),
            ("alc cline -- -p -t 5", None, false, "-p -t 5"),
            // The long flag is alc's own right after the agent name, as
            // for every other agent, and Cline's once its arguments began.
            ("alc cline --provider lab", Some("lab"), false, ""),
            ("alc share cline --provider=lab", Some("lab"), false, ""),
            (
                "alc cline -i --provider lab",
                None,
                false,
                "-i --provider lab",
            ),
        ] {
            let args = args.split_whitespace().map(OsString::from).collect();
            let cli = Cli::try_parse_from(normalize_short_flags(args)).unwrap();
            assert_eq!(cli.provider.as_deref(), provider);
            assert_eq!(cli.mux, mux);
            let passed = match cli.command {
                Command::Cline(args) => args.args,
                Command::Share(args) => args.args,
                _ => unreachable!(),
            };
            assert_eq!(passed, expected.split_whitespace().collect::<Vec<_>>());
            reject_swallowed_flags(&passed, Agent::Cline, false).unwrap();
        }
    }

    #[test]
    fn vibe_prompt_after_the_agent_is_not_alcs_provider_shortcut() {
        for (args, provider, expected) in [
            ("alc vibe -p", None, "-p"),
            ("alc -p lab vibe -p hello", Some("lab"), "-p hello"),
            ("alc share vibe -p hello", None, "-p hello"),
            ("alc vibe --openai -p hello", None, "-p hello"),
            ("alc vibe --trust -p hello", None, "--trust -p hello"),
            ("alc vibe -- -p hello", None, "-p hello"),
        ] {
            let args = args.split_whitespace().map(OsString::from).collect();
            let cli = Cli::try_parse_from(normalize_short_flags(args)).unwrap();
            assert_eq!(cli.provider.as_deref(), provider);
            let prompt = match cli.command {
                Command::Vibe(args) => args.args,
                Command::Share(args) => args.args,
                _ => unreachable!(),
            };
            assert_eq!(prompt, expected.split_whitespace().collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_prompt_given_to_alcs_own_p_gets_a_hint() {
        let late = |line: &str| {
            let args = line.split_whitespace().map(OsString::from).collect();
            provider_flag_after_agent(&normalize_short_flags(args))
        };
        for line in [
            "alc claude -p hi",
            "alc -p lab claude -p hi",
            "alc share claude -phi",
            "alc claude -p",
        ] {
            assert_eq!(late(line), Some(Agent::Claude), "{line}");
        }
        for line in [
            "alc -p lab claude",
            "alc claude -- -p hi",
            "alc vibe -p hi",
            "alc usage -p lab",
        ] {
            assert_eq!(late(line), None, "{line}");
        }

        let config = Config::default();
        for fine in ["codex", "openrouter", "deepseek"] {
            refuse_prompt_as_provider(&config, Agent::Claude, fine).unwrap();
        }
        let refusal = |requested| {
            refuse_prompt_as_provider(&config, Agent::Claude, requested)
                .unwrap_err()
                .to_string()
        };
        assert!(refusal("opnai").contains("choose one of: anthropic, "));
        for requested in ["opnai", "fix the test", "--output-format"] {
            let error = refusal(requested);
            assert!(error.contains("`alc claude -- -p ...`"), "{error}");
        }
        // A prompt is not repeated.
        assert!(!refusal("fix the test").contains("fix"));
    }

    #[test]
    fn openhands_task_shortcut_belongs_to_the_agent_after_its_name() {
        for (args, mux, expected) in [
            ("alc openhands -t acp", false, "-t acp"),
            ("alc -t openhands -t acp", true, "-t acp"),
            ("alc share openhands -t acp", false, "-t acp"),
            ("alc openhands --openai -t acp", false, "-t acp"),
            (
                "alc openhands --headless -t acp",
                false,
                "--headless -t acp",
            ),
            ("alc openhands -- -t acp", false, "-t acp"),
        ] {
            let args = args.split_whitespace().map(OsString::from).collect();
            let cli = Cli::try_parse_from(normalize_short_flags(args)).unwrap();
            assert_eq!(cli.mux, mux);
            let task = match cli.command {
                Command::Openhands(args) => args.args,
                Command::Share(args) => args.args,
                _ => unreachable!(),
            };
            assert_eq!(task, expected.split_whitespace().collect::<Vec<_>>());
            reject_swallowed_flags(&task, Agent::Openhands, false).unwrap();
            assert!(reject_swallowed_flags(&task, Agent::Crush, false).is_err());
        }
    }

    /// `--with-agy` hands Claude Code alc's canonical path, which on Windows
    /// is verbatim; `cmd` cannot start a program by that name, so the config
    /// spells it the way the apiKeyHelper does.
    #[cfg(windows)]
    #[test]
    fn the_agy_mcp_config_never_carries_a_verbatim_path() {
        let config = agy_mcp_config(
            std::path::Path::new(r"\\?\C:\Users\me\.alc\generations\abc\alc.exe"),
            std::path::Path::new(r"\\?\C:\Users\me\.config\all-code"),
        )
        .unwrap();
        assert!(!config.contains(r"\\?\"), "{config}");
        assert!(!config.contains(r"\\\\?\\"), "{config}");
        let config: serde_json::Value = serde_json::from_str(&config).unwrap();
        let server = &config["mcpServers"]["agy"];
        assert_eq!(
            server["command"],
            r"C:\Users\me\.alc\generations\abc\alc.exe"
        );
        assert_eq!(
            server["args"],
            serde_json::json!([
                "--config-dir",
                r"C:\Users\me\.config\all-code",
                "mcp",
                "agy"
            ])
        );
        // What this process would write for itself, too.
        let own = crate::runtime::self_exe().unwrap();
        let config = agy_mcp_config(&own, &std::env::temp_dir()).unwrap();
        assert!(!config.contains(r"\\\\?\\"), "{config}");
    }

    #[cfg(not(windows))]
    #[test]
    fn the_agy_mcp_config_names_alc_and_its_config_directory() {
        let config = agy_mcp_config(
            std::path::Path::new("/opt/alc/.alc/generations/abc/alc"),
            std::path::Path::new("/home/me/.config/all-code"),
        )
        .unwrap();
        let config: serde_json::Value = serde_json::from_str(&config).unwrap();
        let server = &config["mcpServers"]["agy"];
        assert_eq!(server["command"], "/opt/alc/.alc/generations/abc/alc");
        assert_eq!(
            server["args"],
            serde_json::json!(["--config-dir", "/home/me/.config/all-code", "mcp", "agy"])
        );
    }

    fn codex_provider(model: &str, effort: Option<ReasoningEffort>) -> Provider {
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.model = model.to_owned();
        provider.reasoning_effort = effort;
        provider
    }

    /// A live `agy models` lists ids no family serves (an Ultra-gated model
    /// shows as `-disabled`, Flash has a `-tiered` entry); the bridge cannot
    /// run those, so the list says so instead of offering them.
    #[test]
    fn agy_model_lines_mark_ids_outside_the_families() {
        let line = |id: &str, label: &str| {
            agy_model_line(&antigravity::AgyModel {
                id: id.to_owned(),
                label: label.to_owned(),
            })
        };
        assert_eq!(
            line("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
            "claude-opus-5-5-high: Claude Opus 5.5 (High) (context 256K, max 840K)"
        );
        assert_eq!(
            line("gpt-oss-120b-medium", "GPT-OSS 120B (Medium)"),
            "gpt-oss-120b-medium: GPT-OSS 120B (Medium) (context 131K)"
        );
        assert_eq!(
            line("gemini-4-argon-disabled", "Gemini 4 Argon"),
            "gemini-4-argon-disabled: Gemini 4 Argon"
        );
        assert_eq!(
            line("gemini-3.8-flash-tiered", "Gemini 3.8 Flash"),
            "gemini-3.8-flash-tiered: Gemini 3.8 Flash"
        );
    }

    #[test]
    fn an_unconfigured_codex_session_defaults_to_gpt_6_3_astra_at_medium_effort() {
        let home = tempfile::tempdir().unwrap();
        let mut provider = codex_provider("", None);
        provider.codex_home = Some(home.path().display().to_string());
        let resolved =
            resolve_codex_defaults(&provider, &ModelCatalog::built_in(), None, None).unwrap();
        assert_eq!(
            resolved,
            ("gpt-6.3-astra".to_owned(), ReasoningEffort::Medium)
        );
    }

    #[test]
    fn saved_provider_values_become_the_session_defaults() {
        let provider = codex_provider("gpt-5.6-luna", Some(ReasoningEffort::Low));
        let resolved =
            resolve_codex_defaults(&provider, &ModelCatalog::built_in(), None, None).unwrap();
        assert_eq!(resolved, ("gpt-5.6-luna".to_owned(), ReasoningEffort::Low));
    }

    #[test]
    fn command_line_values_override_the_saved_provider() {
        let provider = codex_provider("gpt-5.6-luna", Some(ReasoningEffort::Low));
        let resolved = resolve_codex_defaults(
            &provider,
            &ModelCatalog::built_in(),
            Some("gpt-5.6"),
            Some(ReasoningEffort::Max),
        )
        .unwrap();
        assert_eq!(resolved, ("gpt-5.6-sol".to_owned(), ReasoningEffort::Max));
    }

    #[test]
    fn an_effort_the_model_rejects_is_reported() {
        let mut catalog = ModelCatalog::built_in();
        let limited = catalog
            .models
            .iter_mut()
            .find(|model| model.id == "gpt-5.6-luna")
            .expect("catalog entry");
        limited.supported_efforts = vec![ReasoningEffort::Low];
        let provider = codex_provider("gpt-5.6-luna", Some(ReasoningEffort::Max));

        let error = resolve_codex_defaults(&provider, &catalog, None, None).unwrap_err();
        assert!(
            error.to_string().contains("does not support"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn gpt_6_3_astra_is_offered_with_its_own_top_tier() {
        let catalog = ModelCatalog::built_in();
        let astra = catalog
            .find("gpt-6.3-astra")
            .expect("gpt-6.3-astra in the catalog");
        assert!(astra.supported_efforts.contains(&ReasoningEffort::Ultra));
        // Most capable first, so a picker's first row is the best model.
        assert_eq!(catalog.models[0].id, "gpt-6.3-astra");
    }

    #[test]
    fn a_codex_session_is_handed_the_window_its_profile_chose() {
        let catalog = ModelCatalog::built_in();
        let mut provider = codex_provider("gpt-6.1-sol", None);
        let standard = codex_session_overrides(
            &provider,
            &catalog,
            "gpt-6.1-sol".to_owned(),
            ReasoningEffort::Low,
        );
        assert_eq!(standard.context_window, Some(500_000));

        provider.context = ContextChoice::Max;
        let max = codex_session_overrides(
            &provider,
            &catalog,
            "gpt-6.1-sol".to_owned(),
            ReasoningEffort::Low,
        );
        assert_eq!(max.context_window, Some(872_000));
    }

    #[test]
    fn every_offered_model_carries_the_window_its_profile_chose() {
        // Pi pins each picker row's window in its own config, so a row left
        // on the standard window would undo the choice on a model switch.
        let catalog = ModelCatalog::built_in();
        let mut provider = codex_provider("gpt-6.1-sol", None);
        provider.context = ContextChoice::Max;
        let overrides = codex_session_overrides(
            &provider,
            &catalog,
            "gpt-6.1-sol".to_owned(),
            ReasoningEffort::Low,
        );
        assert_eq!(overrides.model_options.len(), catalog.models.len());
        for option in &overrides.model_options {
            assert_eq!(option.context_window, option.max_window(), "{}", option.id);
        }

        provider.context = ContextChoice::Standard;
        let overrides = codex_session_overrides(
            &provider,
            &catalog,
            "gpt-6.1-sol".to_owned(),
            ReasoningEffort::Low,
        );
        assert_eq!(overrides.model_options, catalog.models);
    }

    #[test]
    fn a_bridged_session_is_clamped_to_what_the_helper_can_carry() {
        // The bundled helper's effort enum stops at max; a request carrying
        // `ultra` is refused, and a refusal mid-session is a far worse way
        // to learn that than a note at launch.
        let provider = codex_provider("gpt-6-astra", None);
        let (model, effort) = resolve_codex_defaults(
            &provider,
            &ModelCatalog::built_in(),
            None,
            Some(ReasoningEffort::Ultra),
        )
        .unwrap();
        assert_eq!(model, "gpt-6-astra");
        assert_eq!(effort, ReasoningEffort::Max);
    }

    /// `persistent` is a mode of the Codex client (instructions and a
    /// renewed deadline), so a bridged Claude Code session cannot have it;
    /// it starts at max, said out loud like `ultra`.
    #[test]
    fn a_bridged_persistent_session_starts_at_max() {
        let provider = codex_provider("gpt-6.3-astra", None);
        let (_, effort) = resolve_codex_defaults(
            &provider,
            &ModelCatalog::built_in(),
            None,
            Some(ReasoningEffort::Persistent),
        )
        .unwrap();
        assert_eq!(effort, ReasoningEffort::Max);
    }

    #[test]
    fn persistent_on_a_model_without_it_is_refused() {
        let provider = codex_provider("gpt-6.2-sol", None);
        let error = resolve_codex_defaults(
            &provider,
            &ModelCatalog::built_in(),
            None,
            Some(ReasoningEffort::Persistent),
        )
        .unwrap_err();
        assert!(error.to_string().contains("does not support"), "{error}");
    }

    #[test]
    fn every_other_effort_passes_through_untouched() {
        for effort in ReasoningEffort::ALL {
            if matches!(effort, ReasoningEffort::Ultra | ReasoningEffort::Persistent) {
                continue;
            }
            assert_eq!(clamp_for_bridge(effort), effort);
        }
    }

    #[test]
    fn an_effort_the_model_does_not_have_is_still_refused() {
        // gpt-5.6-luna has no ultra tier, so asking for one is an error
        // rather than something to quietly clamp.
        let provider = codex_provider("gpt-5.6-luna", None);
        let error = resolve_codex_defaults(
            &provider,
            &ModelCatalog::built_in(),
            None,
            Some(ReasoningEffort::Ultra),
        )
        .unwrap_err();
        assert!(error.to_string().contains("does not support"), "{error}");
    }

    #[test]
    fn empty_values_become_none() {
        assert_eq!(non_empty("".into()), None);
        assert_eq!(non_empty("  ".into()), None);
        assert_eq!(non_empty("value".into()), Some("value".into()));
    }

    #[test]
    fn an_alc_flag_after_the_agent_is_refused_with_a_way_out() {
        let args = [OsString::from("--name"), OsString::from("nightly")];
        let error = reject_swallowed_flags(&args, Agent::Claude, false)
            .expect_err("--name after the agent belongs to alc");
        let message = error.to_string();
        assert!(message.contains("--name"), "{message}");
        assert!(
            message.contains("alc claude -- <args>"),
            "the way out has to be one that works: {message}"
        );
    }

    #[test]
    fn dash_nt_means_no_tui_only_for_usage_and_tps() {
        let rewrite = |args: &[&str]| -> Vec<String> {
            normalize_short_flags(args.iter().map(OsString::from).collect())
                .into_iter()
                .map(|arg| arg.into_string().unwrap())
                .collect()
        };
        assert_eq!(
            rewrite(&["alc", "usage", "-nt"]),
            ["alc", "usage", "--no-tui"]
        );
        assert_eq!(
            rewrite(&["alc", "--runtime", "legacy", "-p", "codex", "tps", "-nt"]),
            [
                "alc",
                "--runtime",
                "legacy",
                "-p",
                "codex",
                "tps",
                "--no-tui"
            ]
        );
        // An agent's own arguments, and anything after `--`, stay as typed.
        assert_eq!(rewrite(&["alc", "codex", "-nt"]), ["alc", "codex", "-nt"]);
        assert_eq!(
            rewrite(&["alc", "-p", "usage", "claude", "-nt"]),
            ["alc", "-p", "usage", "claude", "-nt"]
        );
        assert_eq!(
            rewrite(&["alc", "usage", "--", "-nt"]),
            ["alc", "usage", "--", "-nt"]
        );

        let cli = Cli::try_parse_from(normalize_short_flags(
            ["alc", "usage", "-nt"].map(OsString::from).to_vec(),
        ))
        .unwrap();
        let Command::Usage(options) = cli.command else {
            panic!("usage parses as usage")
        };
        assert!(options.plain);
        for flag in ["--no-tui", "--plain"] {
            let cli = Cli::try_parse_from(["alc", "tps", flag]).unwrap();
            assert!(matches!(cli.command, Command::Tps(options) if options.plain));
        }
    }

    #[test]
    fn hub_stop_all_has_a_short_flag() {
        for flag in ["-a", "--all"] {
            let cli = Cli::try_parse_from(["alc", "hub", "stop", flag]).unwrap();
            assert!(matches!(
                cli.command,
                Command::Hub(HubArgs {
                    command: Some(HubCommand::Stop { all: true, .. })
                })
            ));
        }
    }

    #[test]
    fn update_modes_parse_without_loading_provider_configuration() {
        let cli = Cli::try_parse_from([
            "alc",
            "--codex",
            "update",
            "--from",
            "release-bundle",
            "--offline",
        ])
        .unwrap();
        let Command::Update(options) = cli.command else {
            panic!("provider selection must not redirect the self-updater")
        };
        assert_eq!(options.from, Some(PathBuf::from("release-bundle")));
        assert!(options.offline);
        for args in [
            vec!["alc", "update", "--download-only", "bundle"],
            vec!["alc", "update", "--rollback", "previous", "--offline"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
        let cli = Cli::try_parse_from(["alc", "--runtime", "legacy", "sessions"]).unwrap();
        assert_eq!(cli.runtime.as_deref(), Some("legacy"));
    }

    #[test]
    fn incompatible_update_modes_are_refused_during_parsing() {
        for args in [
            vec!["alc", "update", "--check", "--offline"],
            vec!["alc", "update", "--check", "--force"],
            vec![
                "alc",
                "update",
                "--from",
                "bundle",
                "--download-only",
                "bundle",
            ],
            vec!["alc", "update", "--download-only", "bundle", "--offline"],
            vec![
                "alc",
                "update",
                "--from",
                "bundle",
                "--rollback",
                "previous",
            ],
            vec!["alc", "update", "--rollback", "previous", "--force"],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "accepted {args:?}");
        }
    }

    #[test]
    fn a_double_dash_hands_every_flag_to_the_agent() {
        let args = [OsString::from("--name"), OsString::from("nightly")];
        reject_swallowed_flags(&args, Agent::Claude, true)
            .expect("`--` is the user saying they meant the agent's flag");
    }
}
